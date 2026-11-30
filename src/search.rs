use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use anyhow::Result;
use jieba_rs::Jieba;
use rusqlite::{params, Connection};

use crate::config::SearchConfig;
use crate::db::{f32s_to_blob, placeholders};
use crate::frontmatter::normalize_tag_key;
use crate::provider::{Embedder, Reranker};

static JIEBA: LazyLock<Jieba> = LazyLock::new(Jieba::new);

#[derive(Debug, Clone)]
pub struct RetrievalOptions {
    pub top_k: usize,
    pub tags: Vec<String>,
    pub no_vector: bool,
    pub no_rerank: bool,
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub id: i64,
    pub path: String,
    pub heading: String,
    pub start_line: usize,
    pub end_line: usize,
    pub content: String,
    pub snippet: String,
    pub score: f64,
    pub rerank_score: Option<f32>,
    pub tags: Vec<String>,
}

#[derive(Debug, Default)]
pub struct SearchOutcome {
    pub hits: Vec<SearchHit>,
    pub degraded: bool,
    pub warnings: Vec<String>,
}

pub struct SearchParams<'a> {
    pub query: &'a str,
    pub query_prefix: &'a str,
    pub embedder: Option<&'a dyn Embedder>,
    pub reranker: Option<&'a dyn Reranker>,
    pub config: &'a SearchConfig,
    pub options: &'a RetrievalOptions,
    pub rerank_top_n: usize,
}

struct ChunkRow {
    path: String,
    heading: String,
    start_line: usize,
    end_line: usize,
    content: String,
}

#[derive(Default)]
struct Allowed {
    paths: HashSet<String>,
    file_ids: HashSet<i64>,
}

pub fn search(conn: &Connection, params: SearchParams<'_>) -> Result<SearchOutcome> {
    let cfg = params.config;
    let opts = params.options;
    let k = cfg.rrf_k.max(1) as f64;
    let tokens = tokenize(params.query);

    let mut warnings = Vec::new();
    let mut degraded = false;
    let mut scores: HashMap<i64, f64> = HashMap::new();

    let allowed = if opts.tags.is_empty() {
        None
    } else {
        let allowed = load_allowed(conn, &opts.tags)?;
        if allowed.paths.is_empty() {
            return Ok(SearchOutcome {
                hits: Vec::new(),
                degraded: false,
                warnings: vec!["no notes carry all of the requested tags".into()],
            });
        }
        Some(allowed)
    };

    // Full-text chunk retrieval.
    if !tokens.is_empty() {
        let fetch_limit = if allowed.is_some() {
            (cfg.fts_top * 10).max(100)
        } else {
            cfg.fts_top
        };
        match fts_chunk_search(conn, &tokens, fetch_limit) {
            Ok(rows) => {
                let mut accepted = 0usize;
                for (id, path, _) in rows {
                    if allowed.as_ref().is_some_and(|a| !a.paths.contains(&path)) {
                        continue;
                    }
                    *scores.entry(id).or_default() += rrf_contribution(accepted, k, 1.0);
                    accepted += 1;
                    if accepted >= cfg.fts_top {
                        break;
                    }
                }
            }
            Err(err) => warnings.push(format!("full-text search failed: {err:#}")),
        }
    }

    // Vector retrieval.
    if opts.no_vector {
        // explicitly disabled
    } else if let Some(embedder) = params.embedder {
        let query_text = format!("{}{}", params.query_prefix, params.query);
        match embedder.embed(&[query_text]) {
            Ok(mut vectors) => {
                if let Some(vector) = vectors.pop() {
                    let k_fetch = if allowed.is_some() {
                        (cfg.vector_top * 8).min(1000)
                    } else {
                        cfg.vector_top
                    };
                    match knn(conn, &vector, k_fetch) {
                        Ok(rows) => {
                            let ids: Vec<i64> = rows.iter().map(|(id, _)| *id).collect();
                            let paths = load_chunk_paths(conn, &ids)?;
                            let mut accepted = 0usize;
                            for (id, _distance) in rows {
                                if let Some(allowed) = &allowed {
                                    match paths.get(&id) {
                                        Some(path) if allowed.paths.contains(path) => {}
                                        _ => continue,
                                    }
                                }
                                *scores.entry(id).or_default() +=
                                    rrf_contribution(accepted, k, 1.0);
                                accepted += 1;
                                if accepted >= cfg.vector_top {
                                    break;
                                }
                            }
                        }
                        Err(err) => {
                            degraded = true;
                            warnings.push(format!("vector search failed: {err:#}"));
                        }
                    }
                }
            }
            Err(err) => {
                degraded = true;
                warnings.push(format!("query embedding failed: {err:#}"));
            }
        }
    } else {
        degraded = true;
        warnings.push("no embedding provider configured; using full-text search only".into());
    }

    // File-level metadata retrieval (title / aliases / tags / links).
    let mut file_ranks: HashMap<i64, usize> = HashMap::new();
    if !tokens.is_empty() {
        match fts_file_search(conn, &tokens, cfg.meta_top * 2) {
            Ok(rows) => {
                let mut accepted = 0usize;
                for (file_id, _) in rows {
                    if allowed
                        .as_ref()
                        .is_some_and(|a| !a.file_ids.contains(&file_id))
                    {
                        continue;
                    }
                    file_ranks.insert(file_id, accepted);
                    accepted += 1;
                    if accepted >= cfg.meta_top {
                        break;
                    }
                }
            }
            Err(err) => warnings.push(format!("metadata search failed: {err:#}")),
        }
    }

    if scores.is_empty() && file_ranks.is_empty() {
        return Ok(SearchOutcome {
            hits: Vec::new(),
            degraded,
            warnings,
        });
    }

    let file_by_path: HashMap<String, i64> = crate::db::load_files(conn)?
        .into_iter()
        .map(|(path, (id, _))| (path, id))
        .collect();

    let mut rows = load_chunks(conn, &scores.keys().copied().collect::<Vec<_>>())?;
    let candidate_files: HashSet<i64> = rows
        .values()
        .filter_map(|row| file_by_path.get(&row.path).copied())
        .collect();

    // Surface metadata-only matches through their first chunk.
    let mut extra_ids = Vec::new();
    for file_id in file_ranks.keys() {
        if !candidate_files.contains(file_id) {
            if let Some(chunk_id) = first_chunk_for_file(conn, *file_id)? {
                scores.entry(chunk_id).or_insert(0.0);
                extra_ids.push(chunk_id);
            }
        }
    }
    if !extra_ids.is_empty() {
        rows.extend(load_chunks(conn, &extra_ids)?);
    }

    // Metadata boost for every candidate belonging to a matched file.
    for (id, row) in &rows {
        if let Some(file_id) = file_by_path.get(&row.path) {
            if let Some(rank) = file_ranks.get(file_id) {
                if let Some(score) = scores.get_mut(id) {
                    *score += rrf_contribution(*rank, k, cfg.meta_weight);
                }
            }
        }
    }

    let mut ranked: Vec<(i64, f64)> = scores
        .into_iter()
        .filter(|(id, _)| rows.contains_key(id))
        .collect();
    // Break ties on the chunk id so that equally scored chunks keep a stable
    // order across runs instead of following the hash map's iteration order.
    ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });

    let pool_size = params.rerank_top_n.max(opts.top_k).min(ranked.len());
    let pool: Vec<(i64, f64)> = ranked.into_iter().take(pool_size).collect();

    let mut ordered: Vec<(i64, f64, Option<f32>)> =
        pool.iter().map(|(id, score)| (*id, *score, None)).collect();

    if let Some(reranker) = params.reranker {
        if !opts.no_rerank && !pool.is_empty() {
            let docs: Vec<String> = pool
                .iter()
                .map(|(id, _)| {
                    rows.get(id)
                        .map(|row| {
                            truncate_chars(
                                &format!("{} > {}\n{}", row.path, row.heading, row.content),
                                4000,
                            )
                        })
                        .unwrap_or_default()
                })
                .collect();
            match reranker.rerank(params.query, &docs, pool.len()) {
                Ok(hits) => {
                    let mut reranked = Vec::new();
                    for hit in hits {
                        if let Some((id, score)) = pool.get(hit.index) {
                            reranked.push((*id, *score, Some(hit.score)));
                        }
                    }
                    let seen: HashSet<i64> = reranked.iter().map(|(id, _, _)| *id).collect();
                    for (id, score) in &pool {
                        if !seen.contains(id) {
                            reranked.push((*id, *score, None));
                        }
                    }
                    ordered = reranked;
                }
                Err(err) => {
                    degraded = true;
                    warnings.push(format!("rerank failed: {err:#}; using RRF order"));
                }
            }
        }
    }

    let paths: Vec<String> = ordered
        .iter()
        .filter_map(|(id, _, _)| rows.get(id).map(|r| r.path.clone()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let tags_by_path = load_tags(conn, &paths)?;

    let mut hits = Vec::new();
    for (id, score, rerank_score) in ordered.into_iter().take(opts.top_k) {
        let Some(row) = rows.get(&id) else {
            continue;
        };
        hits.push(SearchHit {
            id,
            path: row.path.clone(),
            heading: row.heading.clone(),
            start_line: row.start_line,
            end_line: row.end_line,
            content: row.content.clone(),
            snippet: make_snippet(&row.content, &tokens, 220),
            score,
            rerank_score,
            tags: tags_by_path.get(&row.path).cloned().unwrap_or_default(),
        });
    }

    Ok(SearchOutcome {
        hits,
        degraded,
        warnings,
    })
}

pub fn rrf_contribution(rank: usize, k: f64, weight: f64) -> f64 {
    weight / (k + rank as f64 + 1.0)
}

pub fn tokenize(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for token in JIEBA.cut(query, false) {
        let token = token.word.trim();
        if token.is_empty() || !token.chars().any(|c| c.is_alphanumeric()) {
            continue;
        }
        if seen.insert(token.to_string()) {
            out.push(token.to_string());
        }
    }
    if out.is_empty() {
        // The segmenter produced nothing usable; fall back to whitespace
        // splitting. The same filter applies, so a query made of punctuation
        // only still yields no tokens instead of meaningless search phrases.
        for token in query.split_whitespace() {
            let token = token.trim();
            if token.is_empty() || !token.chars().any(|c| c.is_alphanumeric()) {
                continue;
            }
            if seen.insert(token.to_string()) {
                out.push(token.to_string());
            }
        }
    }
    out
}

fn fts_expression(tokens: &[String]) -> String {
    tokens
        .iter()
        .map(|token| format!("\"{}\"", token.replace('"', "")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn fts_chunk_search(
    conn: &Connection,
    tokens: &[String],
    limit: usize,
) -> Result<Vec<(i64, String, f64)>> {
    let expr = fts_expression(tokens);
    let mut stmt = conn.prepare(
        "SELECT fts_chunks.rowid, chunks.path, bm25(fts_chunks)
         FROM fts_chunks JOIN chunks ON chunks.id = fts_chunks.rowid
         WHERE fts_chunks MATCH ?1
         ORDER BY bm25(fts_chunks)
         LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![expr, limit as i64], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, f64>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn fts_file_search(conn: &Connection, tokens: &[String], limit: usize) -> Result<Vec<(i64, f64)>> {
    let expr = fts_expression(tokens);
    let mut stmt = conn.prepare(
        "SELECT rowid, bm25(fts_files) FROM fts_files
         WHERE fts_files MATCH ?1
         ORDER BY bm25(fts_files)
         LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![expr, limit as i64], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn knn(conn: &Connection, vector: &[f32], k: usize) -> Result<Vec<(i64, f64)>> {
    let sql = format!(
        "SELECT rowid, distance FROM vec_chunks WHERE embedding MATCH ?1 AND k = {}",
        k.max(1)
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![f32s_to_blob(vector)], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn load_allowed(conn: &Connection, tags: &[String]) -> Result<Allowed> {
    // The tag list is an AND filter, so it must be de-duplicated first: the
    // query below compares the number of distinct tags a file carries against
    // the number of requested tags, and a repeated tag would otherwise make
    // the two counts differ and match nothing.
    let mut seen = HashSet::new();
    let keys: Vec<String> = tags
        .iter()
        .map(|t| normalize_tag_key(t))
        .filter(|t| !t.is_empty())
        .filter(|t| seen.insert(t.clone()))
        .collect();
    if keys.is_empty() {
        return Ok(Allowed::default());
    }

    let placeholders = placeholders(keys.len());
    let sql = format!(
        "SELECT f.id, f.path FROM files f
         WHERE f.id IN (
           SELECT file_id FROM file_tags
           WHERE tag IN ({placeholders})
           GROUP BY file_id
           HAVING COUNT(DISTINCT tag) = ?
         )"
    );
    let count = keys.len() as i64;
    let mut values: Vec<&dyn rusqlite::ToSql> =
        keys.iter().map(|k| k as &dyn rusqlite::ToSql).collect();
    values.push(&count);

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(values.as_slice(), |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })?;

    let mut allowed = Allowed::default();
    for row in rows {
        let (id, path) = row?;
        allowed.file_ids.insert(id);
        allowed.paths.insert(path);
    }
    Ok(allowed)
}

fn load_chunk_paths(conn: &Connection, ids: &[i64]) -> Result<HashMap<i64, String>> {
    let mut out = HashMap::new();
    for batch in ids.chunks(400) {
        if batch.is_empty() {
            continue;
        }
        let placeholders = placeholders(batch.len());
        let sql = format!("SELECT id, path FROM chunks WHERE id IN ({placeholders})");
        let mut stmt = conn.prepare(&sql)?;
        let params: Vec<&dyn rusqlite::ToSql> =
            batch.iter().map(|id| id as &dyn rusqlite::ToSql).collect();
        let rows = stmt.query_map(params.as_slice(), |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (id, path) = row?;
            out.insert(id, path);
        }
    }
    Ok(out)
}

fn load_chunks(conn: &Connection, ids: &[i64]) -> Result<HashMap<i64, ChunkRow>> {
    let mut out = HashMap::new();
    for batch in ids.chunks(400) {
        if batch.is_empty() {
            continue;
        }
        let placeholders = placeholders(batch.len());
        let sql = format!(
            "SELECT id, path, heading, start_line, end_line, content
             FROM chunks WHERE id IN ({placeholders})"
        );
        let mut stmt = conn.prepare(&sql)?;
        let params: Vec<&dyn rusqlite::ToSql> =
            batch.iter().map(|id| id as &dyn rusqlite::ToSql).collect();
        let rows = stmt.query_map(params.as_slice(), |r| {
            Ok((
                r.get::<_, i64>(0)?,
                ChunkRow {
                    path: r.get(1)?,
                    heading: r.get(2)?,
                    start_line: r.get::<_, i64>(3)? as usize,
                    end_line: r.get::<_, i64>(4)? as usize,
                    content: r.get(5)?,
                },
            ))
        })?;
        for row in rows {
            let (id, chunk) = row?;
            out.insert(id, chunk);
        }
    }
    Ok(out)
}

fn first_chunk_for_file(conn: &Connection, file_id: i64) -> Result<Option<i64>> {
    let mut stmt = conn.prepare(
        "SELECT c.id FROM chunks c JOIN files f ON f.path = c.path
         WHERE f.id = ?1 ORDER BY c.id LIMIT 1",
    )?;
    let mut rows = stmt.query_map([file_id], |r| r.get::<_, i64>(0))?;
    if let Some(row) = rows.next() {
        return Ok(Some(row?));
    }
    Ok(None)
}

fn load_tags(conn: &Connection, paths: &[String]) -> Result<HashMap<String, Vec<String>>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for batch in paths.chunks(400) {
        if batch.is_empty() {
            continue;
        }
        let placeholders = placeholders(batch.len());
        let sql = format!(
            "SELECT f.path, t.tag FROM files f
             JOIN file_tags t ON t.file_id = f.id
             WHERE f.path IN ({placeholders})
             ORDER BY t.tag"
        );
        let mut stmt = conn.prepare(&sql)?;
        let params: Vec<&dyn rusqlite::ToSql> =
            batch.iter().map(|p| p as &dyn rusqlite::ToSql).collect();
        let rows = stmt.query_map(params.as_slice(), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (path, tag) = row?;
            out.entry(path).or_default().push(tag);
        }
    }
    Ok(out)
}

pub fn make_snippet(content: &str, tokens: &[String], max_chars: usize) -> String {
    let chars: Vec<char> = content.chars().collect();
    if chars.is_empty() {
        return String::new();
    }

    let char_pos = match_char_index(content, tokens).unwrap_or(0);
    let before = max_chars / 3;
    let start = char_pos.saturating_sub(before);
    let end = (start + max_chars).min(chars.len());

    let mut snippet: String = chars[start..end].iter().collect();
    snippet = snippet.trim().to_string();
    if start > 0 {
        snippet = format!("…{snippet}");
    }
    if end < chars.len() {
        snippet.push('…');
    }
    snippet
}

/// Find the character index in `content` of the earliest query token.
///
/// The lookup falls back to a case-insensitive match, but the result always
/// refers to a character of `content`: lowercasing can change the byte length
/// of a string, so an offset found in a lowercased copy cannot be used to
/// slice the original.
fn match_char_index(content: &str, tokens: &[String]) -> Option<usize> {
    // Exact matches are already offsets into `content`.
    if let Some(pos) = tokens.iter().filter_map(|t| content.find(t.as_str())).min() {
        return Some(content[..pos].chars().count());
    }

    let (lowered, map) = lowercase_with_map(content);
    let pos = tokens
        .iter()
        .filter_map(|t| {
            let needle = t.to_lowercase();
            if needle.is_empty() {
                return None;
            }
            lowered.find(&needle)
        })
        .min()?;
    let index = lowered[..pos].chars().count();
    Some(map.get(index).copied().unwrap_or(0))
}

/// Lowercase `content` while recording, for every lowercased character, the
/// index of the character it was produced from.
fn lowercase_with_map(content: &str) -> (String, Vec<usize>) {
    let mut lowered = String::with_capacity(content.len());
    let mut map = Vec::new();
    for (index, ch) in content.chars().enumerate() {
        for lower_ch in ch.to_lowercase() {
            lowered.push(lower_ch);
            map.push(index);
        }
    }
    (lowered, map)
}

fn truncate_chars(content: &str, max_chars: usize) -> String {
    content.chars().take(max_chars).collect()
}

pub fn build_fts_segment(text: &str) -> String {
    JIEBA
        .cut(text, false)
        .iter()
        .map(|token| token.word)
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_chinese_and_english() {
        let tokens = tokenize("sqlite-vec 内存占用");
        assert!(tokens.iter().any(|t| t.contains("sqlite")));
        assert!(tokens.iter().any(|t| t.contains("内存")));
    }

    #[test]
    fn rrf_prefers_higher_rank() {
        let k = 60.0;
        assert!(rrf_contribution(0, k, 1.0) > rrf_contribution(5, k, 1.0));
    }

    #[test]
    fn snippet_windows_around_match() {
        let content = "前面的内容".repeat(50) + "关键术语" + &"后面的内容".repeat(50);
        let snippet = make_snippet(&content, &["关键术语".to_string()], 40);
        assert!(snippet.contains("关键术语"));
        assert!(snippet.len() < content.len());
    }

    #[test]
    fn fts_segment_splits_chinese() {
        let seg = build_fts_segment("向量检索与SQLite");
        assert!(seg.contains(' '));
    }

    struct MockEmbedder;

    impl Embedder for MockEmbedder {
        fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
            Ok(texts
                .iter()
                .map(|text| {
                    if text.contains("nearest") || text.contains("alpha") {
                        vec![1.0, 0.0, 0.0, 0.0]
                    } else {
                        vec![0.0, 1.0, 0.0, 0.0]
                    }
                })
                .collect())
        }

        fn dim(&self) -> usize {
            4
        }

        fn model_id(&self) -> String {
            "mock".into()
        }
    }

    fn vector_fixture() -> Connection {
        use crate::config::{EmbeddingConfig, IndexConfig};
        use crate::db::{self, FileRecord, NewChunk};

        db::register_vec();
        let conn = Connection::open_in_memory().unwrap();
        let embedding = EmbeddingConfig {
            dim: 4,
            ..Default::default()
        };
        db::ensure_schema(&conn, &IndexConfig::default(), &embedding, true).unwrap();

        for (path, content, vector) in [
            ("a.md", "alpha content", [1.0f32, 0.0, 0.0, 0.0]),
            ("b.md", "beta content", [0.0, 1.0, 0.0, 0.0]),
        ] {
            let file_id = db::insert_file(
                &conn,
                &FileRecord {
                    path: path.into(),
                    hash: path.into(),
                    mtime_ns: 0,
                    size: 0,
                    title: path.into(),
                    tags: vec![],
                    aliases: vec![],
                    links: vec![],
                    frontmatter: serde_json::Value::Null,
                },
            )
            .unwrap();
            db::insert_fts_file(&conn, file_id, content).unwrap();
            let chunk_id = db::insert_chunk(
                &conn,
                &NewChunk {
                    path,
                    heading: "",
                    start_line: 1,
                    end_line: 1,
                    content,
                    embed_text: content,
                    input_hash: path,
                    token_count: 2,
                },
            )
            .unwrap();
            db::insert_fts_chunk(&conn, chunk_id, content).unwrap();
            db::insert_vector(&conn, chunk_id, &vector).unwrap();
        }
        conn
    }

    #[test]
    fn vector_only_query_finds_nearest_chunk() {
        let conn = vector_fixture();
        let embedder = MockEmbedder;
        let options = RetrievalOptions {
            top_k: 5,
            tags: vec![],
            no_vector: false,
            no_rerank: true,
        };
        let config = SearchConfig::default();
        let outcome = search(
            &conn,
            SearchParams {
                query: "nearest",
                query_prefix: "",
                embedder: Some(&embedder),
                reranker: None,
                config: &config,
                options: &options,
                rerank_top_n: 10,
            },
        )
        .unwrap();

        assert!(!outcome.hits.is_empty());
        assert_eq!(outcome.hits[0].path, "a.md");
    }

    struct MockReranker;

    impl Reranker for MockReranker {
        fn rerank(
            &self,
            _query: &str,
            docs: &[String],
            top_n: usize,
        ) -> Result<Vec<crate::provider::RerankHit>> {
            let mut hits: Vec<crate::provider::RerankHit> = docs
                .iter()
                .enumerate()
                .map(|(index, doc)| crate::provider::RerankHit {
                    index,
                    score: if doc.contains("beta") { 1.0 } else { 0.1 },
                })
                .collect();
            hits.sort_by(|a, b| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            hits.truncate(top_n);
            Ok(hits)
        }
    }

    #[test]
    fn reranker_can_reorder_candidates() {
        let conn = vector_fixture();
        let embedder = MockEmbedder;
        let reranker = MockReranker;
        let options = RetrievalOptions {
            top_k: 5,
            tags: vec![],
            no_vector: false,
            no_rerank: false,
        };
        let config = SearchConfig::default();
        let outcome = search(
            &conn,
            SearchParams {
                query: "nearest",
                query_prefix: "",
                embedder: Some(&embedder),
                reranker: Some(&reranker),
                config: &config,
                options: &options,
                rerank_top_n: 10,
            },
        )
        .unwrap();

        assert_eq!(outcome.hits[0].path, "b.md");
        assert!(outcome.hits[0].rerank_score.is_some());
    }

    /// A note set with tags, used by the tag-filter tests.
    fn tagged_fixture() -> Connection {
        use crate::config::{EmbeddingConfig, IndexConfig};
        use crate::db::{self, FileRecord, NewChunk};

        db::register_vec();
        let conn = Connection::open_in_memory().unwrap();
        db::ensure_schema(
            &conn,
            &IndexConfig::default(),
            &EmbeddingConfig {
                dim: 4,
                ..Default::default()
            },
            true,
        )
        .unwrap();

        for (path, tags, content) in [
            (
                "a.md",
                vec!["rust".to_string(), "sqlite".to_string()],
                "alpha content",
            ),
            ("b.md", vec!["other".to_string()], "beta content"),
        ] {
            let file_id = db::insert_file(
                &conn,
                &FileRecord {
                    path: path.into(),
                    hash: path.into(),
                    mtime_ns: 0,
                    size: 0,
                    title: path.into(),
                    tags,
                    aliases: vec![],
                    links: vec![],
                    frontmatter: serde_json::Value::Null,
                },
            )
            .unwrap();
            db::insert_fts_file(&conn, file_id, content).unwrap();
            let chunk_id = db::insert_chunk(
                &conn,
                &NewChunk {
                    path,
                    heading: "",
                    start_line: 1,
                    end_line: 1,
                    content,
                    embed_text: content,
                    input_hash: path,
                    token_count: 2,
                },
            )
            .unwrap();
            db::insert_fts_chunk(&conn, chunk_id, content).unwrap();
        }
        conn
    }

    #[test]
    fn load_allowed_requires_every_requested_tag() {
        let conn = tagged_fixture();
        let allowed = load_allowed(&conn, &["rust".into(), "sqlite".into()]).unwrap();
        assert_eq!(allowed.paths.len(), 1);
        assert!(allowed.paths.contains("a.md"));

        // A tag the note does not carry excludes it.
        let allowed = load_allowed(&conn, &["rust".into(), "missing".into()]).unwrap();
        assert!(allowed.paths.is_empty());
    }

    #[test]
    fn load_allowed_ignores_case_and_a_leading_hash() {
        let conn = tagged_fixture();
        let allowed = load_allowed(&conn, &["RUST".into()]).unwrap();
        assert!(allowed.paths.contains("a.md"));
        let allowed = load_allowed(&conn, &["#Rust".into()]).unwrap();
        assert!(allowed.paths.contains("a.md"));
    }

    #[test]
    fn load_allowed_tolerates_a_repeated_tag() {
        // The tag list is an AND filter: a repeated tag must not turn into
        // "the note has to carry this tag twice".
        let conn = tagged_fixture();
        let allowed = load_allowed(&conn, &["rust".into(), "rust".into()]).unwrap();
        assert_eq!(allowed.paths.len(), 1);
        assert!(allowed.paths.contains("a.md"));

        let allowed = load_allowed(&conn, &["rust".into(), "RUST".into()]).unwrap();
        assert_eq!(allowed.paths.len(), 1);
        assert!(allowed.paths.contains("a.md"));
    }

    #[test]
    fn load_allowed_ignores_empty_tags() {
        let conn = tagged_fixture();
        let allowed = load_allowed(&conn, &["".into(), "  ".into()]).unwrap();
        assert!(allowed.paths.is_empty());
    }

    fn search_with_tags(conn: &Connection, tags: &[&str]) -> SearchOutcome {
        let options = RetrievalOptions {
            top_k: 5,
            tags: tags.iter().map(|t| t.to_string()).collect(),
            no_vector: true,
            no_rerank: true,
        };
        let config = SearchConfig::default();
        search(
            conn,
            SearchParams {
                query: "content",
                query_prefix: "",
                embedder: None,
                reranker: None,
                config: &config,
                options: &options,
                rerank_top_n: 10,
            },
        )
        .unwrap()
    }

    #[test]
    fn search_filters_by_tag() {
        let conn = tagged_fixture();
        let outcome = search_with_tags(&conn, &["rust"]);
        assert!(!outcome.hits.is_empty());
        assert!(outcome.hits.iter().all(|hit| hit.path == "a.md"));
        assert!(outcome.hits[0].tags.contains(&"rust".to_string()));
    }

    #[test]
    fn search_with_a_repeated_tag_still_matches() {
        let conn = tagged_fixture();
        let outcome = search_with_tags(&conn, &["rust", "rust"]);
        assert!(!outcome.hits.is_empty());
        assert!(outcome.hits.iter().all(|hit| hit.path == "a.md"));
    }

    #[test]
    fn search_reports_when_no_note_carries_the_tags() {
        let conn = tagged_fixture();
        let outcome = search_with_tags(&conn, &["nope"]);
        assert!(outcome.hits.is_empty());
        assert!(outcome
            .warnings
            .iter()
            .any(|w| w.contains("no notes carry all of the requested tags")));
    }

    #[test]
    fn search_without_an_embedder_degrades_to_full_text() {
        let conn = tagged_fixture();
        let options = RetrievalOptions {
            top_k: 5,
            tags: vec![],
            no_vector: false,
            no_rerank: true,
        };
        let config = SearchConfig::default();
        let outcome = search(
            &conn,
            SearchParams {
                query: "content",
                query_prefix: "",
                embedder: None,
                reranker: None,
                config: &config,
                options: &options,
                rerank_top_n: 10,
            },
        )
        .unwrap();

        assert!(outcome.degraded);
        assert!(outcome
            .warnings
            .iter()
            .any(|w| w.contains("no embedding provider configured")));
        // The full-text leg still produced results.
        assert!(!outcome.hits.is_empty());
    }

    #[test]
    fn search_with_vectors_disabled_is_not_degraded() {
        let conn = tagged_fixture();
        let options = RetrievalOptions {
            top_k: 5,
            tags: vec![],
            no_vector: true,
            no_rerank: true,
        };
        let config = SearchConfig::default();
        let outcome = search(
            &conn,
            SearchParams {
                query: "content",
                query_prefix: "",
                embedder: None,
                reranker: None,
                config: &config,
                options: &options,
                rerank_top_n: 10,
            },
        )
        .unwrap();

        assert!(!outcome.degraded);
        assert!(!outcome.hits.is_empty());
    }

    #[test]
    fn search_returns_nothing_for_an_unknown_term() {
        let conn = tagged_fixture();
        let options = RetrievalOptions {
            top_k: 5,
            tags: vec![],
            no_vector: true,
            no_rerank: true,
        };
        let config = SearchConfig::default();
        let outcome = search(
            &conn,
            SearchParams {
                query: "zzzznotpresent",
                query_prefix: "",
                embedder: None,
                reranker: None,
                config: &config,
                options: &options,
                rerank_top_n: 10,
            },
        )
        .unwrap();

        assert!(outcome.hits.is_empty());
    }

    #[test]
    fn fts_expression_quotes_tokens_and_drops_quotes() {
        assert_eq!(fts_expression(&["a".into()]), "\"a\"");
        assert_eq!(fts_expression(&["a".into(), "b".into()]), "\"a\" OR \"b\"");
        assert_eq!(fts_expression(&["a\"b".into()]), "\"ab\"");
    }

    #[test]
    fn snippet_falls_back_to_the_start_of_the_content() {
        let content = "没有任何匹配的内容".repeat(10);
        let snippet = make_snippet(&content, &["不存在的词".to_string()], 20);
        assert!(snippet.chars().count() <= 21);
        assert!(!snippet.is_empty());
    }

    #[test]
    fn snippet_of_empty_content_is_empty() {
        assert_eq!(make_snippet("", &["x".to_string()], 20), "");
    }

    #[test]
    fn snippet_does_not_panic_on_multi_byte_case_folding() {
        // Lowercasing "ẞ" (U+1E9E, 3 bytes) yields "ß" (2 bytes), so a byte
        // offset found in the lowercased copy does not address the same
        // character in the original text.
        let content = "\u{1E9E}ETA and more text";
        let snippet = make_snippet(content, &["eta".to_string()], 30);
        assert!(snippet.contains("ETA") || snippet.contains('\u{1E9E}'));

        // The Kelvin sign folds to a single-byte "k".
        let content = "\u{212A}ETA and more text";
        let snippet = make_snippet(content, &["eta".to_string()], 30);
        assert!(!snippet.is_empty());

        // A dotted capital I expands to two characters when lowercased.
        let content = "\u{0130}stanbul is a city";
        let snippet = make_snippet(content, &["stanbul".to_string()], 30);
        assert!(!snippet.is_empty());
    }

    #[test]
    fn snippet_finds_a_case_insensitive_match() {
        let content = "The Quick Brown Fox";
        let snippet = make_snippet(content, &["quick".to_string()], 20);
        assert!(snippet.contains("Quick"), "snippet: {snippet}");
    }

    #[test]
    fn tokenize_drops_punctuation_only_tokens() {
        let tokens = tokenize("... ,,, !!!");
        assert!(tokens.is_empty());
    }

    #[test]
    fn tokenize_keeps_alphanumeric_tokens() {
        let tokens = tokenize("rust 2024 a1");
        assert!(tokens.iter().any(|t| t == "rust"));
        assert!(tokens.iter().any(|t| t.contains("2024")));
    }

    #[test]
    fn rrf_contribution_scales_with_the_weight() {
        assert_eq!(rrf_contribution(0, 60.0, 0.0), 0.0);
        assert!(
            (rrf_contribution(0, 60.0, 1.0) - 2.0 * rrf_contribution(0, 60.0, 0.5)).abs() < 1e-9
        );
    }
}
