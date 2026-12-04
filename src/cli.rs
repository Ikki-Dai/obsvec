use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};

use crate::config::ResolvedConfig;

#[derive(Debug, Parser)]
#[command(
    name = "obsvec",
    version,
    about = "Local hybrid (vector + full-text) search index for Obsidian vaults"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create the index and configuration templates.
    Init(InitArgs),
    /// Scan the vault and incrementally update the index.
    Index(IndexArgs),
    /// Hybrid full-text + vector search.
    Search(SearchArgs),
    /// List tags and note counts.
    Tags(TagsArgs),
    /// Show index statistics.
    Stats(StatsArgs),
    /// Print the resolved configuration.
    Config(ConfigArgs),
}

#[derive(Debug, Clone, Args)]
pub struct CommonArgs {
    /// Vault directory (defaults to the current directory).
    #[arg(long)]
    pub vault: Option<PathBuf>,
    /// Index database path (defaults to <vault>/.index/obsvec.db).
    #[arg(long)]
    pub db: Option<PathBuf>,
    /// Configuration file (defaults to <vault>/.obsvec.toml).
    #[arg(long)]
    pub config: Option<PathBuf>,
}

impl CommonArgs {
    pub fn resolve(&self) -> Result<ResolvedConfig> {
        ResolvedConfig::load(
            self.vault.as_deref(),
            self.db.as_deref(),
            self.config.as_deref(),
        )
    }
}

#[derive(Debug, Args)]
pub struct InitArgs {
    #[command(flatten)]
    pub common: CommonArgs,
    /// Recreate the database from scratch.
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Args)]
pub struct IndexArgs {
    #[command(flatten)]
    pub common: CommonArgs,
    /// Rebuild every file, ignoring the incremental file hash.
    #[arg(long)]
    pub full: bool,
    /// Only build the full-text index; skip embeddings.
    #[arg(long)]
    pub fts_only: bool,
    /// Chunk size in tokens, overriding [index].max_chunk_tokens.
    /// Changing it invalidates the existing index; rebuild with --full.
    #[arg(
        long,
        alias = "max-chunk-tokens",
        value_name = "TOKENS",
        value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(64..=4096)
    )]
    pub chunk_size: Option<usize>,
    /// Index only these files (repeatable, relative to the vault or absolute).
    /// A missing path removes its existing index entry.
    #[arg(long = "file", value_name = "PATH")]
    pub files: Vec<PathBuf>,
    /// Scan and chunk without writing to the database or calling the API.
    #[arg(long)]
    pub dry_run: bool,
    /// Extra gitignore-style exclusion patterns.
    #[arg(long = "exclude", value_name = "PATTERN")]
    pub excludes: Vec<String>,
    /// Print per-file progress.
    #[arg(short, long)]
    pub verbose: bool,
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Search query.
    pub query: String,
    #[command(flatten)]
    pub common: CommonArgs,
    /// Number of results to print.
    #[arg(long)]
    pub top_k: Option<usize>,
    /// Only return notes carrying every given tag (repeatable).
    #[arg(long = "tag", value_name = "TAG")]
    pub tags: Vec<String>,
    /// Skip vector retrieval and embeddings.
    #[arg(long)]
    pub no_vector: bool,
    /// Skip reranking.
    #[arg(long)]
    pub no_rerank: bool,
    /// Print machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct TagsArgs {
    #[command(flatten)]
    pub common: CommonArgs,
    /// Maximum number of tags to print.
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
    /// Print machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct StatsArgs {
    #[command(flatten)]
    pub common: CommonArgs,
    /// Print machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ConfigArgs {
    #[command(flatten)]
    pub common: CommonArgs,
}

pub fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Init(args) => {
            let cfg = args.common.resolve()?;
            crate::commands::init::run(&cfg, args.force)
        }
        Command::Index(args) => {
            let mut cfg = args.common.resolve()?;
            // The flag wins over the configuration file. The chunker signature
            // is derived from the effective settings, so a different chunk
            // size is detected as a settings change and needs a full rebuild.
            if let Some(chunk_size) = args.chunk_size {
                cfg.file.index.max_chunk_tokens = chunk_size;
            }
            let opts = crate::commands::index::IndexOptions {
                full: args.full,
                fts_only: args.fts_only,
                dry_run: args.dry_run,
                excludes: args.excludes,
                files: args.files,
                verbose: args.verbose,
            };
            let summary = crate::commands::index::execute(&cfg, &opts)?;
            summary.print();
            if !summary.failures.is_empty() {
                anyhow::bail!(
                    "{} failure(s) reported; see messages above",
                    summary.failures.len()
                );
            }
            Ok(())
        }
        Command::Search(args) => {
            let cfg = args.common.resolve()?;
            let opts = crate::commands::search::SearchOptions {
                top_k: args.top_k.unwrap_or(cfg.file.search.top_k),
                tags: args.tags,
                no_vector: args.no_vector,
                no_rerank: args.no_rerank,
                json: args.json,
            };
            crate::commands::search::run(&cfg, &args.query, &opts)
        }
        Command::Tags(args) => {
            let cfg = args.common.resolve()?;
            crate::commands::tags::run(&cfg, args.limit, args.json)
        }
        Command::Stats(args) => {
            let cfg = args.common.resolve()?;
            crate::commands::stats::run(&cfg, args.json)
        }
        Command::Config(args) => {
            let cfg = args.common.resolve()?;
            crate::commands::config_cmd::run(&cfg)
        }
    }
}
