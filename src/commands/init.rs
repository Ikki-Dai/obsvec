use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::config::{self, ResolvedConfig};
use crate::db;

pub fn run(cfg: &ResolvedConfig, force: bool) -> Result<()> {
    if !cfg.vault.is_dir() {
        bail!("vault directory does not exist: {}", cfg.vault.display());
    }

    if force {
        remove_db_files(&cfg.db)?;
    }

    let conn = db::open(&cfg.db)?;
    db::ensure_schema(&conn, &cfg.file.index, &cfg.file.embedding, force)?;

    let config_path = cfg.config_file_path();
    if !config_path.exists() {
        fs::write(&config_path, config::default_config_toml())
            .with_context(|| format!("write config template {}", config_path.display()))?;
    }

    let ignore_path = cfg.ignore_file_path();
    let gitignore_path = cfg.vault.join(".gitignore");
    // A directory uses its `.obsvecignore` when it has one and its
    // `.gitignore` otherwise. Writing an empty `.obsvecignore` next to an
    // existing `.gitignore` would quietly disable the latter.
    let ignore_source = if ignore_path.exists() {
        ignore_path.clone()
    } else if gitignore_path.is_file() {
        gitignore_path.clone()
    } else {
        fs::write(
            &ignore_path,
            config::default_ignore_contents(&cfg.file.index.ignore_file),
        )
        .with_context(|| format!("write ignore template {}", ignore_path.display()))?;
        ignore_path.clone()
    };

    println!("vault:  {}", cfg.vault.display());
    println!("index:  {}", cfg.db.display());
    println!("config: {}", config_path.display());
    println!("ignore: {}", ignore_source.display());
    if ignore_source == gitignore_path {
        println!(
            "hint: create {} to use obsvec-specific rules instead",
            ignore_path.display()
        );
    }

    maybe_hint_gitignore(&cfg.vault);
    Ok(())
}

fn remove_db_files(db: &Path) -> Result<()> {
    for suffix in ["", "-wal", "-shm"] {
        let mut name = db.as_os_str().to_os_string();
        name.push(suffix);
        let path = PathBuf::from(name);
        if path.exists() {
            fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
        }
    }
    Ok(())
}

fn maybe_hint_gitignore(vault: &Path) {
    let gitignore = vault.join(".gitignore");
    let Ok(text) = fs::read_to_string(&gitignore) else {
        return;
    };
    if !text.lines().any(|line| line.trim() == ".index/") {
        println!(
            "hint: add `.index/` to {} so the index is not committed",
            gitignore.display()
        );
    }
}
