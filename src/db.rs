use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::Once;

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

use crate::config::{EmbeddingConfig, IndexConfig};

static VEC_INIT: Once = Once::new();

type AutoExtension = unsafe extern "C" fn(
    *mut rusqlite::ffi::sqlite3,
    *mut *mut std::os::raw::c_char,
    *const rusqlite::ffi::sqlite3_api_routines,
) -> std::os::raw::c_int;

pub fn register_vec() {
    VEC_INIT.call_once(|| unsafe {
        let entry: AutoExtension = std::mem::transmute(sqlite_vec::sqlite3_vec_init as *const ());
        rusqlite::ffi::sqlite3_auto_extension(Some(entry));
    });
}

pub fn open(path: &Path) -> Result<Connection> {
    register_vec();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create index directory {}", parent.display()))?;
        }
    }
    let conn = Connection::open(path)
        .with_context(|| format!("open index database {}", path.display()))?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;\n\
         PRAGMA synchronous=NORMAL;\n\
         PRAGMA foreign_keys=ON;\n\
         PRAGMA busy_timeout=5000;",
    )
    .context("configure sqlite")?;
    Ok(conn)
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS files (
  id          INTEGER PRIMARY KEY,
  path        TEXT NOT NULL UNIQUE,
  hash        TEXT NOT NULL,
  mtime_ns    INTEGER,
  size        INTEGER,
  title       TEXT NOT NULL DEFAULT '',
  tags        TEXT NOT NULL DEFAULT '[]',
  aliases     TEXT NOT NULL DEFAULT '[]',
  links       TEXT NOT NULL DEFAULT '[]',
  frontmatter TEXT NOT NULL DEFAULT 'null',
  indexed_at  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS file_tags (
  file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  tag     TEXT NOT NULL,
  PRIMARY KEY (file_id, tag)
);
CREATE INDEX IF NOT EXISTS idx_file_tags_tag ON file_tags(tag);

CREATE TABLE IF NOT EXISTS chunks (
  id          INTEGER PRIMARY KEY,
  path        TEXT NOT NULL,
  heading     TEXT NOT NULL DEFAULT '',
  start_line  INTEGER NOT NULL,
  end_line    INTEGER NOT NULL,
  content     TEXT NOT NULL,
  embed_text  TEXT NOT NULL,
  input_hash  TEXT NOT NULL,
  token_count INTEGER NOT NULL,
  created_at  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_chunks_path ON chunks(path);
CREATE INDEX IF NOT EXISTS idx_chunks_input_hash ON chunks(input_hash);

CREATE VIRTUAL TABLE IF NOT EXISTS fts_chunks USING fts5(seg, tokenize='unicode61');
CREATE VIRTUAL TABLE IF NOT EXISTS fts_files  USING fts5(seg, tokenize='unicode61');

CREATE TABLE IF NOT EXISTS embedding_cache (
  cache_key  TEXT PRIMARY KEY,
  model      TEXT NOT NULL,
  dim        INTEGER NOT NULL,
  vec        BLOB NOT NULL,
  created_at INTEGER NOT NULL
);
"#;

pub fn ensure_schema(
    conn: &Connection,
    index_cfg: &IndexConfig,
    embedding_cfg: &EmbeddingConfig,
    reset: bool,
) -> Result<()> {
    conn.execute_batch(SCHEMA).context("create schema")?;

    let current_dim = meta_get(conn, "embedding_dim")?.and_then(|v| v.parse::<usize>().ok());
    let current_kind = meta_get(conn, "embedding_kind")?;
    let current_model = meta_get(conn, "embedding_model")?;
    let current_chunker = meta_get(conn, "chunker_sig")?;
    let chunker_sig = chunker_signature(index_cfg);
    let mut invalidate_cache = false;

    if let Some(dim) = current_dim {
        if dim != embedding_cfg.dim {
            if !reset {
                bail!(
                    "embedding dimension changed: index has {dim}, config has {}; \
                     run `obsvec index --full` to rebuild",
                    embedding_cfg.dim
                );
            }
            conn.execute_batch("DROP TABLE IF EXISTS vec_chunks;")
                .context("reset vector table")?;
            invalidate_cache = true;
        }
    }

    if let Some(kind) = current_kind {
        if kind != embedding_cfg.kind {
            if !reset {
                bail!(
                    "embedding provider changed from {kind} to {}; \
                     run `obsvec index --full` to rebuild",
                    embedding_cfg.kind
                );
            }
            invalidate_cache = true;
        }
    }

    if let Some(model) = current_model {
        if model != embedding_cfg.model {
            if !reset {
                bail!(
                    "embedding model changed from {model} to {}; \
                     run `obsvec index --full` to rebuild",
                    embedding_cfg.model
                );
            }
            invalidate_cache = true;
        }
    }

    if let Some(sig) = current_chunker.as_deref() {
        if sig != chunker_sig {
            if !reset {
                bail!(
                    "chunker settings changed (chunk size / overlap / inline tags); \
                     run `obsvec index --full` to rebuild"
                );
            }
            invalidate_cache = true;
        }
    }

    if invalidate_cache {
        conn.execute("DELETE FROM embedding_cache", [])
            .context("clear embedding cache")?;
    }

    conn.execute_batch(&format!(
        "CREATE VIRTUAL TABLE IF NOT EXISTS vec_chunks USING vec0(embedding float[{}] distance_metric=cosine);",
        embedding_cfg.dim
    ))
    .context("create vec0 table")?;

    meta_set(conn, "schema_version", "1")?;
    meta_set(conn, "embedding_dim", &embedding_cfg.dim.to_string())?;
    meta_set(conn, "embedding_kind", &embedding_cfg.kind)?;
    meta_set(conn, "embedding_model", &embedding_cfg.model)?;
    meta_set(conn, "chunker_sig", &chunker_sig)?;
    Ok(())
}

pub fn chunker_signature(cfg: &IndexConfig) -> String {
    crate::vault::sha256_text(&format!(
        "v2|max={}|overlap={}|inline_tags={}",
        cfg.max_chunk_tokens, cfg.overlap_tokens, cfg.index_inline_tags
    ))
}

pub fn meta_get(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
        .optional()?)
}

pub fn meta_set(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub struct FileRecord {
    pub path: String,
    pub hash: String,
    pub mtime_ns: i64,
    pub size: i64,
    pub title: String,
    pub tags: Vec<String>,
    pub aliases: Vec<String>,
    pub links: Vec<String>,
    pub frontmatter: serde_json::Value,
}

pub fn insert_file(conn: &Connection, record: &FileRecord) -> Result<i64> {
    let tags = serde_json::to_string(&record.tags)?;
    let aliases = serde_json::to_string(&record.aliases)?;
    let links = serde_json::to_string(&record.links)?;
    let frontmatter = serde_json::to_string(&record.frontmatter)?;

    conn.execute(
        "INSERT INTO files(path, hash, mtime_ns, size, title, tags, aliases, links, frontmatter, indexed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            record.path,
            record.hash,
            record.mtime_ns,
            record.size,
            record.title,
            tags,
            aliases,
            links,
            frontmatter,
            now_secs(),
        ],
    )?;
    let file_id = conn.last_insert_rowid();

    let mut seen = HashSet::new();
    for tag in &record.tags {
        let key = crate::frontmatter::normalize_tag_key(tag);
        if !key.is_empty() && seen.insert(key.clone()) {
            conn.execute(
                "INSERT OR IGNORE INTO file_tags(file_id, tag) VALUES (?1, ?2)",
                params![file_id, key],
            )?;
        }
    }
    Ok(file_id)
}

pub fn insert_fts_file(conn: &Connection, file_id: i64, seg: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO fts_files(rowid, seg) VALUES (?1, ?2)",
        params![file_id, seg],
    )?;
    Ok(())
}

pub struct NewChunk<'a> {
    pub path: &'a str,
    pub heading: &'a str,
    pub start_line: usize,
    pub end_line: usize,
    pub content: &'a str,
    pub embed_text: &'a str,
    pub input_hash: &'a str,
    pub token_count: usize,
}

pub fn insert_chunk(conn: &Connection, chunk: &NewChunk<'_>) -> Result<i64> {
    conn.execute(
        "INSERT INTO chunks(path, heading, start_line, end_line, content, embed_text, input_hash, token_count, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            chunk.path,
            chunk.heading,
            chunk.start_line as i64,
            chunk.end_line as i64,
            chunk.content,
            chunk.embed_text,
            chunk.input_hash,
            chunk.token_count as i64,
            now_secs(),
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn insert_fts_chunk(conn: &Connection, chunk_id: i64, seg: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO fts_chunks(rowid, seg) VALUES (?1, ?2)",
        params![chunk_id, seg],
    )?;
    Ok(())
}

pub fn delete_file_by_path(conn: &Connection, path: &str) -> Result<()> {
    let chunk_ids: Vec<i64> = {
        let mut stmt = conn.prepare("SELECT id FROM chunks WHERE path=?1")?;
        let rows = stmt.query_map([path], |r| r.get::<_, i64>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };

    for id in chunk_ids {
        conn.execute("DELETE FROM fts_chunks WHERE rowid=?1", [id])?;
        conn.execute("DELETE FROM vec_chunks WHERE rowid=?1", [id])?;
    }
    conn.execute("DELETE FROM chunks WHERE path=?1", [path])?;

    if let Some(file_id) = file_id(conn, path)? {
        conn.execute("DELETE FROM fts_files WHERE rowid=?1", [file_id])?;
        conn.execute("DELETE FROM files WHERE id=?1", [file_id])?;
    }
    Ok(())
}

pub fn file_id(conn: &Connection, path: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row("SELECT id FROM files WHERE path=?1", [path], |r| r.get(0))
        .optional()?)
}

/// Map every requested path to the path actually stored in the database,
/// tolerating differences in case.
///
/// The database keeps the casing of the file as it was found on disk, while a
/// delete hook may report the same file with different casing (Windows and
/// macOS vaults are case-insensitive). Paths with no stored counterpart are
/// left out of the result.
pub fn match_paths_ignore_case(
    conn: &Connection,
    paths: &[String],
) -> Result<HashMap<String, String>> {
    let mut out = HashMap::new();
    if paths.is_empty() {
        return Ok(out);
    }
    let wanted: HashSet<String> = paths.iter().map(|p| p.to_lowercase()).collect();

    let mut stmt = conn.prepare("SELECT path FROM files")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut stored: Vec<String> = Vec::new();
    for row in rows {
        let path = row?;
        if wanted.contains(&path.to_lowercase()) {
            stored.push(path);
        }
    }

    for path in paths {
        // An exact match always wins over a case-insensitive one.
        let hit = stored.iter().find(|s| *s == path).or_else(|| {
            stored
                .iter()
                .find(|s| s.to_lowercase() == path.to_lowercase())
        });
        if let Some(hit) = hit {
            out.insert(path.clone(), hit.clone());
        }
    }
    Ok(out)
}

/// path -> (file id, content hash)
pub fn load_files(conn: &Connection) -> Result<HashMap<String, (i64, String)>> {
    let mut stmt = conn.prepare("SELECT id, path, hash FROM files")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(1)?,
            (r.get::<_, i64>(0)?, r.get::<_, String>(2)?),
        ))
    })?;
    let mut out = HashMap::new();
    for row in rows {
        let (path, value) = row?;
        out.insert(path, value);
    }
    Ok(out)
}

pub fn load_files_for_paths(
    conn: &Connection,
    paths: &[String],
) -> Result<HashMap<String, (i64, String)>> {
    let mut out = HashMap::new();
    for batch in paths.chunks(400) {
        if batch.is_empty() {
            continue;
        }
        let placeholders = placeholders(batch.len());
        let sql = format!("SELECT id, path, hash FROM files WHERE path IN ({placeholders})");
        let mut stmt = conn.prepare(&sql)?;
        let params: Vec<&dyn rusqlite::ToSql> =
            batch.iter().map(|p| p as &dyn rusqlite::ToSql).collect();
        let rows = stmt.query_map(params.as_slice(), |r| {
            Ok((
                r.get::<_, String>(1)?,
                (r.get::<_, i64>(0)?, r.get::<_, String>(2)?),
            ))
        })?;
        for row in rows {
            let (path, value) = row?;
            out.insert(path, value);
        }
    }
    Ok(out)
}

pub fn f32s_to_blob(values: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(values.len() * 4);
    for value in values {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

pub fn blob_to_f32s(bytes: &[u8]) -> Vec<f32> {
    let (chunks, _) = bytes.as_chunks::<4>();
    chunks.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

pub fn put_cache(
    conn: &Connection,
    key: &str,
    model: &str,
    dim: usize,
    vector: &[f32],
) -> Result<()> {
    conn.execute(
        "INSERT INTO embedding_cache(cache_key, model, dim, vec, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(cache_key) DO UPDATE SET vec=excluded.vec, created_at=excluded.created_at",
        params![key, model, dim as i64, f32s_to_blob(vector), now_secs()],
    )?;
    Ok(())
}

pub fn get_cached_vectors(conn: &Connection, keys: &[String]) -> Result<HashMap<String, Vec<f32>>> {
    let mut out = HashMap::new();
    for batch in keys.chunks(500) {
        let placeholders = placeholders(batch.len());
        let sql = format!(
            "SELECT cache_key, vec FROM embedding_cache WHERE cache_key IN ({placeholders})"
        );
        let mut stmt = conn.prepare(&sql)?;
        let params: Vec<&dyn rusqlite::ToSql> =
            batch.iter().map(|k| k as &dyn rusqlite::ToSql).collect();
        let rows = stmt.query_map(params.as_slice(), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
        })?;
        for row in rows {
            let (key, blob) = row?;
            out.insert(key, blob_to_f32s(&blob));
        }
    }
    Ok(out)
}

pub fn insert_vector(conn: &Connection, chunk_id: i64, vector: &[f32]) -> Result<()> {
    conn.execute(
        "INSERT INTO vec_chunks(rowid, embedding) VALUES (?1, ?2)",
        params![chunk_id, f32s_to_blob(vector)],
    )?;
    Ok(())
}

pub fn all_vector_ids(conn: &Connection) -> Result<HashSet<i64>> {
    let mut stmt = conn.prepare("SELECT rowid FROM vec_chunks")?;
    let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
    let mut out = HashSet::new();
    for row in rows {
        out.insert(row?);
    }
    Ok(out)
}

pub fn chunks_missing_vectors(
    conn: &Connection,
    paths: Option<&[String]>,
) -> Result<Vec<(i64, String, String)>> {
    let existing = all_vector_ids(conn)?;
    let mut out = Vec::new();

    match paths {
        None => {
            let mut stmt = conn.prepare("SELECT id, input_hash, embed_text FROM chunks")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let row = row?;
                if !existing.contains(&row.0) {
                    out.push(row);
                }
            }
        }
        Some(paths) => {
            for batch in paths.chunks(400) {
                if batch.is_empty() {
                    continue;
                }
                let placeholders = placeholders(batch.len());
                let sql = format!(
                    "SELECT id, input_hash, embed_text FROM chunks WHERE path IN ({placeholders})"
                );
                let mut stmt = conn.prepare(&sql)?;
                let params: Vec<&dyn rusqlite::ToSql> =
                    batch.iter().map(|p| p as &dyn rusqlite::ToSql).collect();
                let rows = stmt.query_map(params.as_slice(), |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?;
                for row in rows {
                    let row = row?;
                    if !existing.contains(&row.0) {
                        out.push(row);
                    }
                }
            }
        }
    }

    Ok(out)
}

#[derive(Debug, Default)]
pub struct DbStats {
    pub files: i64,
    pub chunks: i64,
    pub vectors: i64,
    pub tags: i64,
    pub links: i64,
    pub db_bytes: u64,
}

pub fn stats(conn: &Connection, db_path: &Path) -> Result<DbStats> {
    let files = count(conn, "files")?;
    let chunks = count(conn, "chunks")?;
    let vectors = count(conn, "vec_chunks").unwrap_or(0);
    let tags = conn
        .query_row("SELECT COUNT(DISTINCT tag) FROM file_tags", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap_or(0);
    let links = conn
        .query_row(
            "SELECT COALESCE(SUM(json_array_length(links)), 0) FROM files",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0);
    let db_bytes = ["", "-wal", "-shm"]
        .iter()
        .filter_map(|suffix| {
            fs::metadata(format!("{}{suffix}", db_path.display()))
                .ok()
                .map(|m| m.len())
        })
        .sum();
    Ok(DbStats {
        files,
        chunks,
        vectors,
        tags,
        links,
        db_bytes,
    })
}

fn count(conn: &Connection, table: &str) -> Result<i64> {
    Ok(conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?)
}

pub fn tag_counts(conn: &Connection, limit: usize) -> Result<Vec<(String, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT tag, COUNT(*) AS c FROM file_tags GROUP BY tag ORDER BY c DESC, tag ASC LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit as i64], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn placeholders(n: usize) -> String {
    vec!["?"; n].join(",")
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{EmbeddingConfig, IndexConfig};

    fn test_conn() -> Connection {
        register_vec();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        ensure_schema(
            &conn,
            &IndexConfig::default(),
            &EmbeddingConfig::default(),
            true,
        )
        .unwrap();
        conn
    }

    #[test]
    fn stores_files_chunks_fts_and_vectors() {
        let conn = test_conn();
        let file_id = insert_file(
            &conn,
            &FileRecord {
                path: "a.md".into(),
                hash: "h".into(),
                mtime_ns: 0,
                size: 0,
                title: "标题".into(),
                tags: vec!["Rust".into()],
                aliases: vec![],
                links: vec!["b".into()],
                frontmatter: serde_json::Value::Null,
            },
        )
        .unwrap();
        insert_fts_file(&conn, file_id, "标题 Rust b").unwrap();

        let chunk_id = insert_chunk(
            &conn,
            &NewChunk {
                path: "a.md",
                heading: "",
                start_line: 1,
                end_line: 1,
                content: "hello world",
                embed_text: "hello world",
                input_hash: "key",
                token_count: 2,
            },
        )
        .unwrap();
        insert_fts_chunk(&conn, chunk_id, "hello world").unwrap();

        let mut vector = vec![0.0f32; 1024];
        vector[0] = 1.0;
        insert_vector(&conn, chunk_id, &vector).unwrap();

        let hits: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM fts_files WHERE fts_files MATCH 'Rust'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1);

        let hits: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM fts_chunks WHERE fts_chunks MATCH 'hello'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1);

        let matches: i64 = conn
            .query_row("SELECT COUNT(*) FROM vec_chunks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(matches, 1);

        let mut stmt = conn
            .prepare("SELECT rowid, distance FROM vec_chunks WHERE embedding MATCH ?1 AND k = 5")
            .unwrap();
        let rows: Vec<(i64, f64)> = stmt
            .query_map(params![f32s_to_blob(&vector)], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(rows[0].0, chunk_id);

        delete_file_by_path(&conn, "a.md").unwrap();
        assert_eq!(count_rows(&conn, "chunks"), 0);
        assert_eq!(count_rows(&conn, "files"), 0);
        assert_eq!(count_rows(&conn, "vec_chunks"), 0);
        assert_eq!(count_rows(&conn, "fts_chunks"), 0);
    }

    #[test]
    fn detects_embedding_dim_change() {
        let conn = test_conn();
        let cfg = EmbeddingConfig {
            dim: 8,
            ..Default::default()
        };
        let err = ensure_schema(&conn, &IndexConfig::default(), &cfg, false).unwrap_err();
        assert!(err.to_string().contains("dimension changed"));
    }

    fn count_rows(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn detects_embedding_model_and_provider_changes() {
        let conn = test_conn();
        let model = EmbeddingConfig {
            model: "other-model".into(),
            ..Default::default()
        };
        let err = ensure_schema(&conn, &IndexConfig::default(), &model, false).unwrap_err();
        assert!(err.to_string().contains("embedding model changed"));

        let kind = EmbeddingConfig {
            kind: "none".into(),
            ..Default::default()
        };
        let err = ensure_schema(&conn, &IndexConfig::default(), &kind, false).unwrap_err();
        assert!(err.to_string().contains("embedding provider changed"));
    }

    #[test]
    fn detects_chunker_setting_changes() {
        let conn = test_conn();
        let cfg = IndexConfig {
            max_chunk_tokens: 120,
            ..Default::default()
        };
        let err = ensure_schema(&conn, &cfg, &EmbeddingConfig::default(), false).unwrap_err();
        assert!(err.to_string().contains("chunker settings changed"));
    }

    #[test]
    fn a_reset_accepts_changed_settings() {
        let conn = test_conn();
        let cfg = IndexConfig {
            max_chunk_tokens: 120,
            ..Default::default()
        };
        let embedding = EmbeddingConfig {
            dim: 8,
            model: "other-model".into(),
            ..Default::default()
        };
        ensure_schema(&conn, &cfg, &embedding, true).unwrap();

        assert_eq!(meta_get(&conn, "embedding_dim").unwrap().unwrap(), "8");
        assert_eq!(
            meta_get(&conn, "embedding_model").unwrap().unwrap(),
            "other-model"
        );
        // The vector table was recreated with the new dimension.
        let chunk_id = insert_chunk(
            &conn,
            &NewChunk {
                path: "a.md",
                heading: "",
                start_line: 1,
                end_line: 1,
                content: "hello",
                embed_text: "hello",
                input_hash: "key",
                token_count: 1,
            },
        )
        .unwrap();
        insert_vector(&conn, chunk_id, &[0.25; 8]).unwrap();

        let mut stmt = conn
            .prepare("SELECT rowid, distance FROM vec_chunks WHERE embedding MATCH ?1 AND k = 1")
            .unwrap();
        let rows: Vec<(i64, f64)> = stmt
            .query_map(params![f32s_to_blob(&[0.25; 8])], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, chunk_id);
    }

    #[test]
    fn meta_values_round_trip_and_can_be_overwritten() {
        let conn = test_conn();
        assert_eq!(meta_get(&conn, "missing").unwrap(), None);
        let before = count_rows(&conn, "meta");

        meta_set(&conn, "key", "one").unwrap();
        assert_eq!(meta_get(&conn, "key").unwrap().unwrap(), "one");
        assert_eq!(count_rows(&conn, "meta"), before + 1);

        meta_set(&conn, "key", "two").unwrap();
        assert_eq!(meta_get(&conn, "key").unwrap().unwrap(), "two");
        assert_eq!(count_rows(&conn, "meta"), before + 1);
    }

    #[test]
    fn vector_blobs_round_trip() {
        let values = vec![0.5f32, -1.25, 3.0, 0.0];
        let blob = f32s_to_blob(&values);
        assert_eq!(blob.len(), values.len() * 4);
        assert_eq!(blob_to_f32s(&blob), values);
        assert!(blob_to_f32s(&[]).is_empty());
    }

    #[test]
    fn placeholders_are_comma_separated() {
        assert_eq!(placeholders(0), "");
        assert_eq!(placeholders(1), "?");
        assert_eq!(placeholders(3), "?,?,?");
    }

    fn insert_sample_file(conn: &Connection, path: &str, tags: &[&str]) -> i64 {
        insert_file(
            conn,
            &FileRecord {
                path: path.into(),
                hash: "h".into(),
                mtime_ns: 0,
                size: 0,
                title: path.into(),
                tags: tags.iter().map(|t| t.to_string()).collect(),
                aliases: vec![],
                links: vec![],
                frontmatter: serde_json::Value::Null,
            },
        )
        .unwrap()
    }

    #[test]
    fn file_tags_are_normalised_and_deduplicated() {
        let conn = test_conn();
        insert_sample_file(&conn, "a.md", &["Rust", "rust", "#SQLite", "  ", "rust"]);

        let mut stmt = conn
            .prepare("SELECT tag FROM file_tags ORDER BY tag")
            .unwrap();
        let tags: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(tags, vec!["rust".to_string(), "sqlite".to_string()]);
    }

    #[test]
    fn deleting_a_file_cascades_to_its_tags() {
        let conn = test_conn();
        insert_sample_file(&conn, "a.md", &["rust"]);
        insert_sample_file(&conn, "b.md", &["rust"]);
        assert_eq!(count_rows(&conn, "file_tags"), 2);

        delete_file_by_path(&conn, "a.md").unwrap();
        assert_eq!(count_rows(&conn, "file_tags"), 1);
        assert_eq!(count_rows(&conn, "files"), 1);
    }

    #[test]
    fn deleting_an_unknown_path_is_a_no_op() {
        let conn = test_conn();
        insert_sample_file(&conn, "a.md", &["rust"]);
        delete_file_by_path(&conn, "missing.md").unwrap();
        assert_eq!(count_rows(&conn, "files"), 1);
    }

    #[test]
    fn loads_only_the_requested_paths() {
        let conn = test_conn();
        insert_sample_file(&conn, "a.md", &[]);
        insert_sample_file(&conn, "b.md", &[]);
        insert_sample_file(&conn, "c.md", &[]);

        let loaded = load_files_for_paths(&conn, &["a.md".into(), "c.md".into()]).unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(loaded.contains_key("a.md"));
        assert!(loaded.contains_key("c.md"));

        let all = load_files(&conn).unwrap();
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn load_files_for_paths_handles_an_empty_list() {
        let conn = test_conn();
        assert!(load_files_for_paths(&conn, &[]).unwrap().is_empty());
    }

    #[test]
    fn finds_chunks_that_still_need_vectors() {
        let conn = test_conn();
        let chunk_id = insert_chunk(
            &conn,
            &NewChunk {
                path: "a.md",
                heading: "",
                start_line: 1,
                end_line: 1,
                content: "hello",
                embed_text: "hello",
                input_hash: "key",
                token_count: 1,
            },
        )
        .unwrap();

        let missing = chunks_missing_vectors(&conn, None).unwrap();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].0, chunk_id);
        assert_eq!(missing[0].2, "hello");

        insert_vector(&conn, chunk_id, &vec![0.0; 1024]).unwrap();
        assert!(chunks_missing_vectors(&conn, None).unwrap().is_empty());
    }

    #[test]
    fn filters_missing_vectors_by_path() {
        let conn = test_conn();
        for path in ["a.md", "b.md"] {
            insert_chunk(
                &conn,
                &NewChunk {
                    path,
                    heading: "",
                    start_line: 1,
                    end_line: 1,
                    content: "x",
                    embed_text: "x",
                    input_hash: path,
                    token_count: 1,
                },
            )
            .unwrap();
        }

        let missing = chunks_missing_vectors(&conn, Some(&["a.md".to_string()])).unwrap();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].2, "x");
        assert_eq!(missing[0].1, "a.md");
    }

    #[test]
    fn tag_counts_are_ordered_by_count_then_name() {
        let conn = test_conn();
        insert_sample_file(&conn, "a.md", &["rust", "sqlite"]);
        insert_sample_file(&conn, "b.md", &["rust"]);
        insert_sample_file(&conn, "c.md", &["rust"]);

        let counts = tag_counts(&conn, 10).unwrap();
        assert_eq!(counts[0], ("rust".to_string(), 3));
        assert_eq!(counts[1], ("sqlite".to_string(), 1));

        let limited = tag_counts(&conn, 1).unwrap();
        assert_eq!(limited.len(), 1);
    }

    #[test]
    fn stats_report_the_indexed_content() {
        let conn = test_conn();
        let file_id = insert_sample_file(&conn, "a.md", &["rust", "sqlite"]);
        insert_fts_file(&conn, file_id, "segment").unwrap();
        let chunk_id = insert_chunk(
            &conn,
            &NewChunk {
                path: "a.md",
                heading: "",
                start_line: 1,
                end_line: 1,
                content: "hello",
                embed_text: "hello",
                input_hash: "key",
                token_count: 1,
            },
        )
        .unwrap();
        insert_fts_chunk(&conn, chunk_id, "hello").unwrap();
        insert_vector(&conn, chunk_id, &vec![0.0; 1024]).unwrap();

        let stats = stats(&conn, Path::new("nonexistent.db")).unwrap();
        assert_eq!(stats.files, 1);
        assert_eq!(stats.chunks, 1);
        assert_eq!(stats.vectors, 1);
        assert_eq!(stats.tags, 2);
        assert_eq!(stats.db_bytes, 0);
    }

    #[test]
    fn matches_paths_ignoring_case() {
        let conn = test_conn();
        insert_sample_file(&conn, "notes/A.md", &[]);
        insert_sample_file(&conn, "other/b.md", &[]);

        let matched = match_paths_ignore_case(&conn, &["notes/a.md".into()]).unwrap();
        assert_eq!(
            matched.get("notes/a.md").map(String::as_str),
            Some("notes/A.md")
        );

        let matched = match_paths_ignore_case(&conn, &["other/b.md".into()]).unwrap();
        assert_eq!(
            matched.get("other/b.md").map(String::as_str),
            Some("other/b.md")
        );

        let matched = match_paths_ignore_case(&conn, &["missing.md".into()]).unwrap();
        assert!(matched.is_empty());

        assert!(match_paths_ignore_case(&conn, &[]).unwrap().is_empty());
    }
}
