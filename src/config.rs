use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FileConfig {
    pub vault: VaultConfig,
    pub index: IndexConfig,
    pub embedding: EmbeddingConfig,
    pub rerank: RerankConfig,
    pub search: SearchConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VaultConfig {
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct IndexConfig {
    pub db: PathBuf,
    /// Extra gitignore-style patterns, relative to the vault root.
    pub exclude: Vec<String>,
    pub ignore_file: String,
    pub max_chunk_tokens: usize,
    pub overlap_tokens: usize,
    pub index_inline_tags: bool,
    /// Follow symbolic links, Windows junctions and hard links while walking
    /// the vault. Loops are detected and skipped.
    pub follow_links: bool,
}

impl Default for IndexConfig {
    fn default() -> Self {
        Self {
            db: PathBuf::from(".index/obsvec.db"),
            exclude: vec![
                ".obsidian/".into(),
                ".git/".into(),
                ".trash/".into(),
                ".index/".into(),
                "node_modules/".into(),
                "target/".into(),
                "dist/".into(),
                "build/".into(),
                "*.excalidraw.md".into(),
            ],
            ignore_file: ".obsvecignore".into(),
            max_chunk_tokens: 360,
            overlap_tokens: 50,
            index_inline_tags: true,
            follow_links: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EmbeddingConfig {
    /// "openai" (OpenAI-compatible /embeddings) or "none".
    pub kind: String,
    pub base_url: String,
    pub model: String,
    pub dim: usize,
    /// API key, set directly in the configuration file. Empty means "not set".
    pub api_key: String,
    pub batch_size: usize,
    pub query_prefix: String,
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            kind: "openai".into(),
            base_url: "https://api.siliconflow.cn/v1".into(),
            model: "BAAI/bge-large-zh-v1.5".into(),
            dim: 1024,
            api_key: String::new(),
            batch_size: 16,
            query_prefix: "为这个句子生成表示以用于检索相关文章：".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RerankConfig {
    /// "siliconflow" (standard /rerank JSON) or "none".
    pub kind: String,
    pub base_url: String,
    pub model: String,
    /// API key, set directly in the configuration file. Empty means "not set".
    pub api_key: String,
    pub top_n: usize,
}

impl Default for RerankConfig {
    fn default() -> Self {
        Self {
            kind: "siliconflow".into(),
            base_url: "https://api.siliconflow.cn/v1".into(),
            model: "BAAI/bge-reranker-v2-m3".into(),
            api_key: String::new(),
            top_n: 30,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
    pub top_k: usize,
    pub vector_top: usize,
    pub fts_top: usize,
    pub rrf_k: usize,
    pub meta_weight: f64,
    /// How many file-level metadata hits to consider.
    pub meta_top: usize,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            top_k: 5,
            vector_top: 50,
            fts_top: 50,
            rrf_k: 60,
            meta_weight: 0.5,
            meta_top: 20,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedConfig {
    pub vault: PathBuf,
    pub db: PathBuf,
    pub file: FileConfig,
    pub config_path: Option<PathBuf>,
}

impl ResolvedConfig {
    pub fn load(
        vault_arg: Option<&Path>,
        db_arg: Option<&Path>,
        config_arg: Option<&Path>,
    ) -> Result<Self> {
        let cwd = std::env::current_dir().context("get current directory")?;

        let cli_vault = vault_arg
            .map(PathBuf::from)
            .or_else(|| env_path("OBSVEC_VAULT"));

        let lookup_base = cli_vault
            .clone()
            .map(|p| absolutize(&cwd, p))
            .unwrap_or_else(|| cwd.clone());

        let config_path = config_arg
            .map(PathBuf::from)
            .map(|p| absolutize(&cwd, p))
            .or_else(|| {
                let candidate = lookup_base.join(".obsvec.toml");
                candidate.exists().then_some(candidate)
            });

        let mut file = match &config_path {
            Some(path) => {
                let text = std::fs::read_to_string(path)
                    .with_context(|| format!("read config {}", path.display()))?;
                toml::from_str(&text).with_context(|| format!("parse config {}", path.display()))?
            }
            None => FileConfig::default(),
        };

        apply_env(&mut file)?;

        let vault = if let Some(v) = cli_vault {
            absolutize(&cwd, v)
        } else if let Some(v) = file.vault.path.clone() {
            let base = config_path
                .as_deref()
                .and_then(Path::parent)
                .unwrap_or(&cwd);
            absolutize(base, v)
        } else {
            cwd.clone()
        };

        let db = if let Some(d) = db_arg {
            absolutize(&cwd, d.to_path_buf())
        } else if let Some(d) = env_path("OBSVEC_DB") {
            absolutize(&vault, d)
        } else if file.index.db.is_absolute() {
            file.index.db.clone()
        } else {
            vault.join(&file.index.db)
        };

        Ok(Self {
            vault,
            db,
            file,
            config_path,
        })
    }

    pub fn config_file_path(&self) -> PathBuf {
        self.config_path
            .clone()
            .unwrap_or_else(|| self.vault.join(".obsvec.toml"))
    }

    pub fn ignore_file_path(&self) -> PathBuf {
        self.vault.join(&self.file.index.ignore_file)
    }
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key).map(PathBuf::from)
}

fn absolutize(base: &Path, path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

fn apply_env(file: &mut FileConfig) -> Result<()> {
    if let Ok(v) = std::env::var("OBSVEC_EMBEDDING_KIND") {
        file.embedding.kind = v;
    }
    if let Ok(v) = std::env::var("OBSVEC_EMBEDDING_BASE_URL") {
        file.embedding.base_url = v;
    }
    if let Ok(v) = std::env::var("OBSVEC_EMBEDDING_MODEL") {
        file.embedding.model = v;
    }
    if let Ok(v) = std::env::var("OBSVEC_EMBEDDING_DIM") {
        file.embedding.dim = v
            .parse()
            .with_context(|| format!("parse OBSVEC_EMBEDDING_DIM={v}"))?;
    }
    if let Ok(v) = std::env::var("OBSVEC_RERANK_KIND") {
        file.rerank.kind = v;
    }
    if let Ok(v) = std::env::var("OBSVEC_RERANK_BASE_URL") {
        file.rerank.base_url = v;
    }
    if let Ok(v) = std::env::var("OBSVEC_RERANK_MODEL") {
        file.rerank.model = v;
    }
    Ok(())
}

pub fn default_config_toml() -> String {
    let header = "\
# obsvec configuration
# API keys are set here, directly: fill in `api_key` below.
# Keep this file out of version control once it holds a key.
# CLI flags override environment variables, which override this file.
\n";
    let body = toml::to_string_pretty(&FileConfig::default()).unwrap_or_default();
    format!("{header}{body}")
}

pub fn default_ignore_contents(ignore_file: &str) -> String {
    format!(
        "\
# {ignore_file} — gitignore-style rules for obsvec.
# Built-in defaults already exclude: .obsidian/ .git/ .trash/ .index/
# node_modules/ target/ dist/ build/ *.excalidraw.md
#
# This file also keeps obsvec's own configuration out of the index:
.obsvec.toml
{ignore_file}
#
# Every directory may hold its own ignore file: a `{ignore_file}` wins over
# a `.gitignore` in the same directory, and a `.gitignore` is used when the
# directory has no `{ignore_file}`.
#
# Add your own exclusions below, for example:
# 附件/
# *.pdf
# 日记/2024-*.md
"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard, OnceLock};
    use tempfile::TempDir;

    /// Environment variables are process-global, so every test that touches
    /// them has to hold this lock; otherwise they would observe each other's
    /// values while running in parallel.
    static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    const ENV_KEYS: &[&str] = &[
        "OBSVEC_VAULT",
        "OBSVEC_DB",
        "OBSVEC_EMBEDDING_KIND",
        "OBSVEC_EMBEDDING_BASE_URL",
        "OBSVEC_EMBEDDING_MODEL",
        "OBSVEC_EMBEDDING_DIM",
        "OBSVEC_RERANK_KIND",
        "OBSVEC_RERANK_BASE_URL",
        "OBSVEC_RERANK_MODEL",
    ];

    fn env_guard() -> MutexGuard<'static, ()> {
        ENV_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn clear_env() {
        for key in ENV_KEYS {
            std::env::remove_var(key);
        }
    }

    fn write_config(dir: &TempDir, body: &str) -> PathBuf {
        let path = dir.path().join(".obsvec.toml");
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn default_config_toml_round_trips() {
        let text = default_config_toml();
        let parsed: FileConfig = toml::from_str(&text).expect("generated config must parse");
        let default = FileConfig::default();
        assert_eq!(parsed.index.db, default.index.db);
        assert_eq!(parsed.index.exclude, default.index.exclude);
        assert_eq!(parsed.index.ignore_file, default.index.ignore_file);
        assert_eq!(
            parsed.index.max_chunk_tokens,
            default.index.max_chunk_tokens
        );
        assert_eq!(parsed.index.overlap_tokens, default.index.overlap_tokens);
        assert_eq!(
            parsed.index.index_inline_tags,
            default.index.index_inline_tags
        );
        assert_eq!(parsed.embedding.kind, default.embedding.kind);
        assert_eq!(parsed.embedding.base_url, default.embedding.base_url);
        assert_eq!(parsed.embedding.model, default.embedding.model);
        assert_eq!(parsed.embedding.dim, default.embedding.dim);
        assert_eq!(parsed.embedding.api_key, default.embedding.api_key);
        assert_eq!(parsed.embedding.batch_size, default.embedding.batch_size);
        assert_eq!(
            parsed.embedding.query_prefix,
            default.embedding.query_prefix
        );
        assert_eq!(parsed.rerank.kind, default.rerank.kind);
        assert_eq!(parsed.rerank.api_key, default.rerank.api_key);
        assert_eq!(parsed.rerank.top_n, default.rerank.top_n);
        assert_eq!(parsed.search.top_k, default.search.top_k);
        assert_eq!(parsed.search.rrf_k, default.search.rrf_k);
        assert_eq!(parsed.search.meta_weight, default.search.meta_weight);
        assert_eq!(parsed.index.follow_links, default.index.follow_links);
        // A missing `[vault] path` must not break the round trip.
        assert_eq!(parsed.vault.path, None);
    }

    #[test]
    fn default_config_toml_has_an_empty_api_key() {
        let text = default_config_toml();
        // The key is configurable in the file, so the template must show the
        // field — but it must not ship with a key.
        assert!(text.contains("api_key = \"\""), "template: {text}");
        assert!(!text.contains("api_key_env"));
    }

    #[test]
    fn default_ignore_contents_names_the_ignore_file() {
        let text = default_ignore_contents(".obsvecignore");
        assert!(text.contains(".obsvecignore"));
        assert!(text.contains(".obsidian/"));
        // The configuration file must be kept out of the index.
        assert!(text.contains(".obsvec.toml"));
    }

    #[test]
    fn loads_defaults_without_a_config_file() {
        let _guard = env_guard();
        clear_env();
        let dir = TempDir::new().unwrap();

        let cfg = ResolvedConfig::load(Some(dir.path()), None, None).unwrap();
        assert_eq!(cfg.vault, dir.path());
        assert_eq!(cfg.db, dir.path().join(".index").join("obsvec.db"));
        assert_eq!(cfg.config_path, None);
        assert_eq!(cfg.config_file_path(), dir.path().join(".obsvec.toml"));
        assert_eq!(cfg.ignore_file_path(), dir.path().join(".obsvecignore"));
        assert_eq!(cfg.file.index.max_chunk_tokens, 360);
    }

    #[test]
    fn finds_the_config_file_next_to_the_vault() {
        let _guard = env_guard();
        clear_env();
        let dir = TempDir::new().unwrap();
        write_config(&dir, "[search]\ntop_k = 9\n");

        let cfg = ResolvedConfig::load(Some(dir.path()), None, None).unwrap();
        assert_eq!(cfg.config_path, Some(dir.path().join(".obsvec.toml")));
        assert_eq!(cfg.file.search.top_k, 9);
    }

    #[test]
    fn config_vault_path_is_resolved_against_the_config_directory() {
        let _guard = env_guard();
        clear_env();
        let dir = TempDir::new().unwrap();
        let nested = dir.path().join("vault");
        std::fs::create_dir_all(&nested).unwrap();
        let config = write_config(&dir, "[vault]\npath = \"vault\"\n");

        let cfg = ResolvedConfig::load(None, None, Some(&config)).unwrap();
        assert_eq!(cfg.vault, nested);
        assert_eq!(cfg.db, nested.join(".index").join("obsvec.db"));
    }

    #[test]
    fn cli_vault_overrides_the_config_vault_path() {
        let _guard = env_guard();
        clear_env();
        let dir = TempDir::new().unwrap();
        let other = TempDir::new().unwrap();
        let config = write_config(&dir, "[vault]\npath = \"vault\"\n");

        let cfg = ResolvedConfig::load(Some(other.path()), None, Some(&config)).unwrap();
        assert_eq!(cfg.vault, other.path());
    }

    #[test]
    fn cli_db_overrides_the_config_db() {
        let _guard = env_guard();
        clear_env();
        let dir = TempDir::new().unwrap();
        let config = write_config(&dir, "[index]\ndb = \"custom.db\"\n");

        let cfg = ResolvedConfig::load(Some(dir.path()), None, Some(&config)).unwrap();
        assert_eq!(cfg.db, dir.path().join("custom.db"));

        let explicit = dir.path().join("elsewhere.db");
        let cfg = ResolvedConfig::load(Some(dir.path()), Some(&explicit), Some(&config)).unwrap();
        assert_eq!(cfg.db, explicit);
    }

    #[test]
    fn absolute_config_db_is_not_rebased_onto_the_vault() {
        let _guard = env_guard();
        clear_env();
        let dir = TempDir::new().unwrap();
        let absolute = dir.path().join("absolute.db");
        // Backslashes are escape characters inside a TOML basic string.
        let literal = absolute.display().to_string().replace('\\', "\\\\");
        let config = write_config(&dir, &format!("[index]\ndb = \"{literal}\"\n"));

        let cfg = ResolvedConfig::load(Some(dir.path()), None, Some(&config)).unwrap();
        assert_eq!(cfg.db, absolute);
    }

    #[test]
    fn env_overrides_values_from_the_config_file() {
        let _guard = env_guard();
        clear_env();
        let dir = TempDir::new().unwrap();
        let config = write_config(&dir, "[embedding]\nmodel = \"from-file\"\ndim = 16\n");

        std::env::set_var("OBSVEC_EMBEDDING_MODEL", "from-env");
        std::env::set_var("OBSVEC_EMBEDDING_DIM", "8");
        std::env::set_var("OBSVEC_EMBEDDING_KIND", "none");

        let cfg = ResolvedConfig::load(Some(dir.path()), None, Some(&config)).unwrap();
        assert_eq!(cfg.file.embedding.model, "from-env");
        assert_eq!(cfg.file.embedding.dim, 8);
        assert_eq!(cfg.file.embedding.kind, "none");

        clear_env();
    }

    #[test]
    fn reads_the_api_key_from_the_config_file() {
        let _guard = env_guard();
        clear_env();
        let dir = TempDir::new().unwrap();
        let config = write_config(
            &dir,
            "[embedding]\napi_key = \"sk-embed\"\n\n[rerank]\napi_key = \"sk-rerank\"\n",
        );

        let cfg = ResolvedConfig::load(Some(dir.path()), None, Some(&config)).unwrap();
        assert_eq!(cfg.file.embedding.api_key, "sk-embed");
        assert_eq!(cfg.file.rerank.api_key, "sk-rerank");
    }

    #[test]
    fn env_vault_and_db_are_honoured() {
        let _guard = env_guard();
        clear_env();
        let dir = TempDir::new().unwrap();

        std::env::set_var("OBSVEC_VAULT", dir.path());
        std::env::set_var("OBSVEC_DB", "custom/env.db");

        let cfg = ResolvedConfig::load(None, None, None).unwrap();
        assert_eq!(cfg.vault, dir.path());
        assert_eq!(cfg.db, dir.path().join("custom").join("env.db"));

        clear_env();
    }

    #[test]
    fn cli_arguments_win_over_environment_variables() {
        let _guard = env_guard();
        clear_env();
        let dir = TempDir::new().unwrap();
        let other = TempDir::new().unwrap();

        std::env::set_var("OBSVEC_VAULT", dir.path());
        std::env::set_var("OBSVEC_DB", "from-env.db");

        let cfg = ResolvedConfig::load(Some(other.path()), None, None).unwrap();
        assert_eq!(cfg.vault, other.path());

        clear_env();
    }

    #[test]
    fn an_invalid_embedding_dim_in_the_environment_is_an_error() {
        let _guard = env_guard();
        clear_env();
        let dir = TempDir::new().unwrap();

        std::env::set_var("OBSVEC_EMBEDDING_DIM", "not-a-number");
        let err = ResolvedConfig::load(Some(dir.path()), None, None).unwrap_err();
        assert!(err.to_string().contains("OBSVEC_EMBEDDING_DIM"));

        clear_env();
    }

    #[test]
    fn a_broken_config_file_reports_the_path() {
        let _guard = env_guard();
        clear_env();
        let dir = TempDir::new().unwrap();
        let config = write_config(&dir, "[index\nbroken = true\n");

        let err = ResolvedConfig::load(Some(dir.path()), None, Some(&config)).unwrap_err();
        assert!(
            err.to_string().contains(".obsvec.toml"),
            "error should name the config file: {err}"
        );
    }
}
