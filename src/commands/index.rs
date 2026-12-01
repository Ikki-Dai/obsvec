use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};

use crate::chunk;
use crate::config::ResolvedConfig;
use crate::db::{self, FileRecord, NewChunk};
use crate::frontmatter;
use crate::provider::{self, Embedder};
use crate::search::build_fts_segment;
use crate::vault;

#[derive(Debug, Clone, Default)]
pub struct IndexOptions {
    pub full: bool,
    pub fts_only: bool,
    pub dry_run: bool,
    pub excludes: Vec<String>,
    pub files: Vec<PathBuf>,
    pub verbose: bool,
}

#[derive(Debug, Default)]
pub struct IndexSummary {
    pub files_scanned: usize,
    pub files_indexed: usize,
    pub files_skipped: usize,
    pub files_deleted: usize,
    pub chunks_written: usize,
    pub chunks_deleted: usize,
    pub vectors_written: usize,
    pub cache_hits: usize,
    pub embed_requests: usize,
    pub embedded_texts: usize,
    pub embedding_failures: usize,
    pub failures: Vec<String>,
    pub dry_run: bool,
}

impl IndexSummary {
    pub fn print(&self) {
        if self.dry_run {
            println!(
                "dry run: scanned {} files, {} chunks (no writes, no API calls)",
                self.files_scanned, self.chunks_written
            );
        } else {
            println!(
                "files: {} scanned, {} indexed, {} skipped, {} deleted",
                self.files_scanned, self.files_indexed, self.files_skipped, self.files_deleted
            );
            println!(
                "chunks: {} written, {} deleted; vectors: {} written",
                self.chunks_written, self.chunks_deleted, self.vectors_written
            );
            println!(
                "embedding: {} cache hits, {} requests, {} texts, {} failed",
                self.cache_hits, self.embed_requests, self.embedded_texts, self.embedding_failures
            );
        }
        for failure in &self.failures {
            eprintln!("failure: {failure}");
        }
    }
}

struct PreparedChunk {
    heading: String,
    start_line: usize,
    end_line: usize,
    content: String,
    embed_text: String,
    input_hash: String,
    token_count: usize,
}

struct PreparedFile {
    path: String,
    hash: String,
    mtime_ns: i64,
    size: i64,
    title: String,
    tags: Vec<String>,
    aliases: Vec<String>,
    links: Vec<String>,
    frontmatter: serde_json::Value,
    chunks: Vec<PreparedChunk>,
}

pub fn execute(cfg: &ResolvedConfig, opts: &IndexOptions) -> Result<IndexSummary> {
    if !cfg.vault.is_dir() {
        bail!("vault directory does not exist: {}", cfg.vault.display());
    }

    let explicit = !opts.files.is_empty();
    let included = vault::collect_markdown(&cfg.vault, &cfg.file.index, &opts.excludes)?;
    let included_map: HashMap<String, String> = included
        .iter()
        .map(|path| {
            let rel = vault::relative_path(&cfg.vault, path);
            (rel.to_lowercase(), rel)
        })
        .collect();

    let mut summary = IndexSummary::default();
    let mut targets: Vec<(PathBuf, String)> = Vec::new();
    let mut deletions: Vec<String> = Vec::new();
    let mut requested = HashSet::new();

    if explicit {
        for requested_path in &opts.files {
            match resolve_target(cfg, requested_path) {
                Ok((abs, rel)) => {
                    if !abs.exists() {
                        if requested.insert(rel.to_lowercase()) {
                            deletions.push(rel);
                        }
                        continue;
                    }
                    if !abs.is_file() || !vault::is_markdown(&abs) {
                        summary.files_skipped += 1;
                        if opts.verbose {
                            eprintln!("[skip] {rel}: not a markdown file");
                        }
                        continue;
                    }
                    let canonical_rel = match included_map.get(&rel.to_lowercase()) {
                        Some(rel) => rel.clone(),
                        None => {
                            summary.files_skipped += 1;
                            eprintln!("warning: {rel}: excluded by ignore rules; skipped");
                            continue;
                        }
                    };
                    if !requested.insert(canonical_rel.clone()) {
                        continue;
                    }
                    targets.push((abs, canonical_rel));
                }
                Err(err) => summary
                    .failures
                    .push(format!("{}: {err:#}", requested_path.display())),
            }
        }
        summary.files_scanned = requested.len();
    } else {
        for path in &included {
            targets.push((path.clone(), vault::relative_path(&cfg.vault, path)));
        }
        summary.files_scanned = targets.len();
    }

    if opts.dry_run {
        summary.dry_run = true;
        for (abs, rel) in &targets {
            match prepare_file(cfg, abs, rel) {
                Ok(prepared) => {
                    summary.files_indexed += 1;
                    summary.chunks_written += prepared.chunks.len();
                    if opts.verbose {
                        println!("[dry-run] {rel} ({} chunks)", prepared.chunks.len());
                    }
                }
                Err(err) => summary.failures.push(format!("{rel}: {err:#}")),
            }
        }
        for rel in &deletions {
            if opts.verbose {
                println!("[dry-run] would delete {rel}");
            }
        }
        return Ok(summary);
    }

    let mut conn = db::open(&cfg.db)?;
    let schema_reset = opts.full && !explicit;
    db::ensure_schema(&conn, &cfg.file.index, &cfg.file.embedding, schema_reset)?;

    let embedder: Option<Box<dyn Embedder>> = if opts.fts_only {
        None
    } else {
        provider::build_embedder(&cfg.file.embedding)?
    };
    if embedder.is_none() && !opts.fts_only {
        eprintln!("warning: embedding provider is disabled; writing full-text index only");
    }
    let embedder = embedder.as_deref();

    let existing = if explicit {
        let mut paths: Vec<String> = targets.iter().map(|(_, rel)| rel.clone()).collect();
        paths.extend(deletions.iter().cloned());
        db::load_files_for_paths(&conn, &paths)?
    } else {
        db::load_files(&conn)?
    };

    let mut prepared = Vec::new();
    // The per-file output of the verbose mode would fight with the bar.
    let mut progress = progress_bar("read", targets.len(), opts.verbose);
    for (abs, rel) in &targets {
        match prepare_file(cfg, abs, rel) {
            Ok(file) => {
                if !opts.full {
                    if let Some((_, hash)) = existing.get(rel) {
                        if hash == &file.hash {
                            summary.files_skipped += 1;
                            progress.advance(1);
                            continue;
                        }
                    }
                }
                if opts.verbose {
                    println!("[index] {rel} ({} chunks)", file.chunks.len());
                }
                prepared.push(file);
            }
            Err(err) => summary.failures.push(format!("{rel}: {err:#}")),
        }
        progress.advance(1);
    }
    progress.finish();

    if explicit {
        // The path a delete hook reports may differ in case from the path
        // stored in the index, so resolve it before removing the entry.
        let stored_deletions = db::match_paths_ignore_case(&conn, &deletions)?;
        for rel in &deletions {
            match stored_deletions.get(rel) {
                Some(stored) => {
                    let deleted_chunks = chunk_count(&conn, stored);
                    db::delete_file_by_path(&conn, stored)?;
                    summary.files_deleted += 1;
                    summary.chunks_deleted += deleted_chunks;
                }
                None => summary.files_skipped += 1,
            }
        }
    } else {
        let seen: HashSet<&String> = targets.iter().map(|(_, rel)| rel).collect();
        for path in existing.keys() {
            if !seen.contains(path) {
                let deleted_chunks = chunk_count(&conn, path);
                db::delete_file_by_path(&conn, path)?;
                summary.files_deleted += 1;
                summary.chunks_deleted += deleted_chunks;
            }
        }
    }

    let missing_paths: Option<Vec<String>> = if explicit {
        Some(targets.iter().map(|(_, rel)| rel.clone()).collect())
    } else {
        None
    };

    let mut vectors: HashMap<String, Vec<f32>> = HashMap::new();
    let mut attempted_keys: HashSet<String> = HashSet::new();
    if let Some(embedder) = embedder {
        let mut keys: Vec<String> = prepared
            .iter()
            .flat_map(|file| file.chunks.iter().map(|chunk| chunk.input_hash.clone()))
            .collect();
        keys.sort();
        keys.dedup();
        vectors = db::get_cached_vectors(&conn, &keys)?;
        summary.cache_hits = vectors.len();

        let mut missing: Vec<(String, String)> = Vec::new();
        let mut seen_keys = HashSet::new();
        for file in &prepared {
            for chunk in &file.chunks {
                if !vectors.contains_key(&chunk.input_hash)
                    && seen_keys.insert(chunk.input_hash.clone())
                {
                    missing.push((chunk.input_hash.clone(), chunk.embed_text.clone()));
                }
            }
        }
        attempted_keys.extend(missing.iter().map(|(key, _)| key.clone()));

        let batch_size = cfg.file.embedding.batch_size.max(1);
        let mut progress = progress_bar("embed", missing.len(), opts.verbose);
        for batch in missing.chunks(batch_size) {
            let results = embed_items(embedder, batch, &mut summary);
            for ((key, _), result) in batch.iter().zip(results) {
                if let Some(vector) = result {
                    db::put_cache(
                        &conn,
                        key,
                        &cfg.file.embedding.model,
                        cfg.file.embedding.dim,
                        &vector,
                    )?;
                    vectors.insert(key.clone(), vector);
                    summary.embedded_texts += 1;
                }
            }
            progress.advance(batch.len());
        }
        progress.finish();
    }

    let mut progress = progress_bar("write", prepared.len(), opts.verbose);
    for file in &prepared {
        let tx = conn.transaction()?;
        db::delete_file_by_path(&tx, &file.path)?;

        let file_id = db::insert_file(
            &tx,
            &FileRecord {
                path: file.path.clone(),
                hash: file.hash.clone(),
                mtime_ns: file.mtime_ns,
                size: file.size,
                title: file.title.clone(),
                tags: file.tags.clone(),
                aliases: file.aliases.clone(),
                links: file.links.clone(),
                frontmatter: file.frontmatter.clone(),
            },
        )?;

        let file_segment = build_fts_segment(&format!(
            "{} {} {} {}",
            file.title,
            file.aliases.join(" "),
            file.tags.join(" "),
            file.links.join(" ")
        ));
        db::insert_fts_file(&tx, file_id, &file_segment)?;

        for chunk in &file.chunks {
            let chunk_id = db::insert_chunk(
                &tx,
                &NewChunk {
                    path: &file.path,
                    heading: &chunk.heading,
                    start_line: chunk.start_line,
                    end_line: chunk.end_line,
                    content: &chunk.content,
                    embed_text: &chunk.embed_text,
                    input_hash: &chunk.input_hash,
                    token_count: chunk.token_count,
                },
            )?;
            db::insert_fts_chunk(&tx, chunk_id, &build_fts_segment(&chunk.embed_text))?;
            if let Some(vector) = vectors.get(&chunk.input_hash) {
                db::insert_vector(&tx, chunk_id, vector)?;
                summary.vectors_written += 1;
            }
            summary.chunks_written += 1;
        }

        tx.commit()?;
        summary.files_indexed += 1;
        progress.advance(1);
    }
    progress.finish();

    if let Some(embedder) = embedder {
        fill_missing_vectors(
            &conn,
            embedder,
            cfg,
            &mut summary,
            &attempted_keys,
            missing_paths.as_deref(),
            opts.verbose,
        )?;
    }

    Ok(summary)
}

fn fill_missing_vectors(
    conn: &rusqlite::Connection,
    embedder: &dyn Embedder,
    cfg: &ResolvedConfig,
    summary: &mut IndexSummary,
    skip_keys: &HashSet<String>,
    path_filter: Option<&[String]>,
    verbose: bool,
) -> Result<()> {
    let missing = db::chunks_missing_vectors(conn, path_filter)?;
    if missing.is_empty() {
        return Ok(());
    }

    let mut grouped: HashMap<String, (String, Vec<i64>)> = HashMap::new();
    for (id, key, text) in missing {
        if skip_keys.contains(&key) {
            continue;
        }
        grouped
            .entry(key)
            .or_insert_with(|| (text, Vec::new()))
            .1
            .push(id);
    }
    if grouped.is_empty() {
        return Ok(());
    }

    let keys: Vec<String> = grouped.keys().cloned().collect();
    let mut cached = db::get_cached_vectors(conn, &keys)?;

    let to_embed: Vec<(String, String)> = grouped
        .iter()
        .filter(|(key, _)| !cached.contains_key(*key))
        .map(|(key, (text, _))| (key.clone(), text.clone()))
        .collect();

    let batch_size = cfg.file.embedding.batch_size.max(1);
    let mut progress = progress_bar("embed", to_embed.len(), verbose);
    for batch in to_embed.chunks(batch_size) {
        let results = embed_items(embedder, batch, summary);
        for ((key, _), result) in batch.iter().zip(results) {
            if let Some(vector) = result {
                db::put_cache(
                    conn,
                    key,
                    &cfg.file.embedding.model,
                    cfg.file.embedding.dim,
                    &vector,
                )?;
                cached.insert(key.clone(), vector);
                summary.embedded_texts += 1;
            }
        }
        progress.advance(batch.len());
    }
    progress.finish();

    for (key, (_, ids)) in &grouped {
        if let Some(vector) = cached.get(key) {
            for id in ids {
                db::insert_vector(conn, *id, vector)?;
                summary.vectors_written += 1;
            }
        }
    }
    Ok(())
}

const MAX_EMBED_FAILURES: usize = 50;

/// Embed a batch; if the provider rejects the batch, split it in half and retry
/// so one oversized input cannot poison the other inputs.
fn embed_items(
    embedder: &dyn Embedder,
    items: &[(String, String)],
    summary: &mut IndexSummary,
) -> Vec<Option<Vec<f32>>> {
    let mut out = Vec::with_capacity(items.len());
    embed_recursive(embedder, items, &mut out, summary);
    out
}

fn embed_recursive(
    embedder: &dyn Embedder,
    items: &[(String, String)],
    out: &mut Vec<Option<Vec<f32>>>,
    summary: &mut IndexSummary,
) {
    if items.is_empty() {
        return;
    }
    if summary.embedding_failures >= MAX_EMBED_FAILURES {
        out.resize(out.len() + items.len(), None);
        return;
    }

    summary.embed_requests += 1;
    let texts: Vec<String> = items.iter().map(|(_, text)| text.clone()).collect();
    match embedder.embed(&texts) {
        Ok(returned) if returned.len() == items.len() => {
            out.extend(returned.into_iter().map(Some));
        }
        Ok(returned) => {
            if items.len() == 1 {
                record_embedding_failure(
                    summary,
                    &items[0].0,
                    format!("returned {} vectors for 1 input", returned.len()),
                );
                out.push(None);
            } else {
                split_and_retry(embedder, items, out, summary);
            }
        }
        Err(err) => {
            if items.len() == 1 {
                record_embedding_failure(summary, &items[0].0, format!("{err:#}"));
                out.push(None);
            } else {
                split_and_retry(embedder, items, out, summary);
            }
        }
    }
}

fn split_and_retry(
    embedder: &dyn Embedder,
    items: &[(String, String)],
    out: &mut Vec<Option<Vec<f32>>>,
    summary: &mut IndexSummary,
) {
    let mid = items.len() / 2;
    embed_recursive(embedder, &items[..mid], out, summary);
    embed_recursive(embedder, &items[mid..], out, summary);
}

fn record_embedding_failure(summary: &mut IndexSummary, key: &str, message: String) {
    summary.embedding_failures += 1;
    if summary.embedding_failures <= 10 {
        let short: String = key.chars().take(12).collect();
        summary
            .failures
            .push(format!("embedding failed for input {short}: {message}"));
    }
}

fn prepare_file(cfg: &ResolvedConfig, abs: &Path, rel: &str) -> Result<PreparedFile> {
    let content = vault::read_text(abs)?;
    let hash = vault::sha256_text(&content);
    // The file name makes a broken frontmatter easy to find.
    let note = frontmatter::parse_named(&content, Some(rel));

    let tags = if cfg.file.index.index_inline_tags {
        note.tags.clone()
    } else {
        note.frontmatter_tags.clone()
    };
    let title = note.title.clone().unwrap_or_else(|| file_stem(abs));

    // Reserve room for the metadata context and heading paths so the final
    // embedding input stays inside the model's token limit.
    let base_context = build_context(&title, &tags, rel, "");
    let context_overhead = chunk::estimate_tokens(&base_context) + 80;
    // The floor keeps a chunk usable even when the metadata context eats the
    // whole budget, and the ceiling keeps the content budget within the
    // requested chunk size so the text is never cut short afterwards.
    let budget = cfg
        .file
        .index
        .max_chunk_tokens
        .saturating_sub(context_overhead)
        .max(80)
        .min(cfg.file.index.max_chunk_tokens);
    let chunks = chunk::chunk(
        &note.body,
        note.body_start_line,
        budget,
        cfg.file.index.overlap_tokens,
    );

    let model_id = format!("{}:{}", cfg.file.embedding.kind, cfg.file.embedding.model);
    let chunker_sig = db::chunker_signature(&cfg.file.index);

    let prepared_chunks = chunks
        .into_iter()
        .map(|chunk| {
            let context = build_context(&title, &tags, rel, &chunk.heading);
            let embed_text = chunk::truncate_to_tokens(
                &format!("{context}\n{}", chunk.content),
                cfg.file.index.max_chunk_tokens,
            );
            let input_hash = vault::sha256_text(&format!(
                "{model_id}|{}|{chunker_sig}|{embed_text}",
                cfg.file.embedding.dim
            ));
            PreparedChunk {
                heading: chunk.heading,
                start_line: chunk.start_line,
                end_line: chunk.end_line,
                content: chunk.content,
                embed_text,
                input_hash,
                token_count: chunk.token_count,
            }
        })
        .collect();

    Ok(PreparedFile {
        path: rel.to_string(),
        hash,
        mtime_ns: vault::mtime_ns(abs),
        size: vault::file_size(abs),
        title,
        tags,
        aliases: note.aliases,
        links: note.links,
        frontmatter: note.frontmatter,
        chunks: prepared_chunks,
    })
}

/// A progress bar for a step of the index run. The verbose mode prints one
/// line per file, which would end up mixed up with the bar.
fn progress_bar(label: &str, total: usize, verbose: bool) -> crate::progress::Progress {
    if verbose {
        crate::progress::Progress::disabled(label, total)
    } else {
        crate::progress::Progress::new(label, total)
    }
}

fn build_context(title: &str, tags: &[String], rel: &str, heading: &str) -> String {
    let mut parts = Vec::new();
    if !title.trim().is_empty() {
        parts.push(title.trim().to_string());
    }
    if !tags.is_empty() {
        let tags = tags
            .iter()
            .take(8)
            .map(|tag| format!("#{}", tag.trim_start_matches('#')))
            .collect::<Vec<_>>()
            .join(" ");
        parts.push(tags);
    }
    parts.push(if heading.is_empty() {
        rel.to_string()
    } else {
        format!("{rel} > {heading}")
    });
    let context = parts.join(" | ");
    // A note with dozens of tags/paths must not crowd out the actual content.
    context.chars().take(220).collect()
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("note")
        .to_string()
}

fn chunk_count(conn: &rusqlite::Connection, path: &str) -> usize {
    conn.query_row("SELECT COUNT(*) FROM chunks WHERE path=?1", [path], |r| {
        r.get::<_, i64>(0)
    })
    .unwrap_or(0) as usize
}

fn resolve_target(cfg: &ResolvedConfig, requested: &Path) -> Result<(PathBuf, String)> {
    let abs = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        let rel = normalize_relative(requested).ok_or_else(|| anyhow!("path escapes the vault"))?;
        cfg.vault.join(rel)
    };
    let rel = relative_to_vault(&cfg.vault, &abs)?;
    if rel.as_os_str().is_empty() {
        bail!("path is the vault root, not a file");
    }
    Ok((abs, rel.to_string_lossy().replace('\\', "/")))
}

fn normalize_relative(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

fn relative_to_vault(vault: &Path, abs: &Path) -> Result<PathBuf> {
    if let Ok(rest) = abs.strip_prefix(vault) {
        return Ok(rest.to_path_buf());
    }

    // Case / symlink differences: canonicalize both sides. If the file is
    // already gone, canonicalize its parent so deletions still resolve.
    let canonical_vault = std::fs::canonicalize(vault)
        .with_context(|| format!("canonicalize vault {}", vault.display()))?;
    let candidate = match std::fs::canonicalize(abs) {
        Ok(path) => path,
        Err(_) => {
            let parent = abs.parent().ok_or_else(|| anyhow!("invalid path"))?;
            let canonical_parent = std::fs::canonicalize(parent)
                .with_context(|| format!("canonicalize {}", parent.display()))?;
            let name = abs.file_name().ok_or_else(|| anyhow!("invalid path"))?;
            canonical_parent.join(name)
        }
    };
    candidate
        .strip_prefix(&canonical_vault)
        .map(Path::to_path_buf)
        .map_err(|_| anyhow!("path is outside the vault"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FlakyEmbedder;

    impl Embedder for FlakyEmbedder {
        fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
            if texts.iter().any(|text| text.contains("bad")) {
                return Err(anyhow::anyhow!("bad input"));
            }
            Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect())
        }

        fn dim(&self) -> usize {
            2
        }

        fn model_id(&self) -> String {
            "mock".into()
        }
    }

    #[test]
    fn splits_batch_to_isolate_bad_input() {
        let embedder = FlakyEmbedder;
        let items: Vec<(String, String)> = vec![
            ("k1".into(), "good one".into()),
            ("k2".into(), "bad input".into()),
            ("k3".into(), "good two".into()),
        ];
        let mut summary = IndexSummary::default();
        let results = embed_items(&embedder, &items, &mut summary);

        assert_eq!(results.len(), 3);
        assert!(results[0].is_some());
        assert!(results[1].is_none());
        assert!(results[2].is_some());
        assert_eq!(summary.embedding_failures, 1);
    }

    #[test]
    fn an_empty_batch_produces_no_requests() {
        let embedder = FlakyEmbedder;
        let mut summary = IndexSummary::default();
        let results = embed_items(&embedder, &[], &mut summary);

        assert!(results.is_empty());
        assert_eq!(summary.embed_requests, 0);
    }

    #[test]
    fn a_provider_returning_the_wrong_count_is_reported() {
        struct WrongCount;
        impl Embedder for WrongCount {
            fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>> {
                // Always answers with two vectors, whatever it was asked for.
                Ok(vec![vec![1.0, 0.0], vec![0.0, 1.0]])
            }
            fn dim(&self) -> usize {
                2
            }
            fn model_id(&self) -> String {
                "mock".into()
            }
        }

        let mut summary = IndexSummary::default();
        let results = embed_items(&WrongCount, &[("k".into(), "text".into())], &mut summary);
        assert_eq!(results.len(), 1);
        assert!(results[0].is_none());
        assert_eq!(summary.embedding_failures, 1);
        assert!(summary.failures.iter().any(|f| f.contains("2 vectors")));
    }

    #[test]
    fn normalises_relative_paths() {
        assert_eq!(
            normalize_relative(Path::new("notes/a.md")),
            Some(PathBuf::from("notes").join("a.md"))
        );
        assert_eq!(
            normalize_relative(Path::new("./notes/a.md")),
            Some(PathBuf::from("notes").join("a.md"))
        );
        assert_eq!(
            normalize_relative(Path::new("notes/../a.md")),
            Some(PathBuf::from("a.md"))
        );
        // Escaping the vault is rejected.
        assert_eq!(normalize_relative(Path::new("../outside.md")), None);
        assert_eq!(
            normalize_relative(Path::new("notes/../../outside.md")),
            None
        );
        // Absolute paths are rejected as well.
        assert_eq!(normalize_relative(Path::new("/etc/passwd")), None);
    }

    #[test]
    fn derives_the_title_from_the_file_stem() {
        assert_eq!(file_stem(Path::new("notes/a.md")), "a");
        assert_eq!(file_stem(Path::new("notes/笔记.md")), "笔记");
        assert_eq!(file_stem(Path::new("noext")), "noext");
    }

    #[test]
    fn builds_a_bounded_context_prefix() {
        let context = build_context(
            "标题",
            &["标签一".into(), "标签二".into()],
            "notes/a.md",
            "小节",
        );
        assert!(context.contains("标题"));
        assert!(context.contains("#标签一"));
        assert!(context.contains("notes/a.md"));
        assert!(context.contains("小节"));

        // The context is capped so it cannot crowd out the content.
        let long: Vec<String> = (0..50).map(|i| format!("标签{i}")).collect();
        let context = build_context("标题", &long, "notes/a.md", "");
        assert!(context.chars().count() <= 220);
    }

    #[test]
    fn context_without_a_heading_falls_back_to_the_path() {
        let context = build_context("", &[], "notes/a.md", "");
        assert_eq!(context, "notes/a.md");
    }
}
