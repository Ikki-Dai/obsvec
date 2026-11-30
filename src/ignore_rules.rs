use std::path::Path;

use anyhow::{Context, Result};
use ignore::{Walk, WalkBuilder};

use crate::config::IndexConfig;

pub fn walker(vault: &Path, cfg: &IndexConfig, cli_excludes: &[String]) -> Result<Walk> {
    let mut builder = WalkBuilder::new(vault);
    builder
        .require_git(false)
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .follow_links(false)
        .add_custom_ignore_filename(&cfg.ignore_file);

    let mut overrides = ignore::overrides::OverrideBuilder::new(vault);
    for pattern in cfg.exclude.iter().chain(cli_excludes.iter()) {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            continue;
        }
        overrides
            .add(&format!("!{pattern}"))
            .with_context(|| format!("invalid exclude pattern: {pattern}"))?;
    }
    builder.overrides(overrides.build().context("build ignore overrides")?);

    Ok(builder.build())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn applies_defaults_and_custom_ignore_file() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join(".obsidian")).unwrap();
        fs::create_dir_all(dir.path().join("notes")).unwrap();
        fs::create_dir_all(dir.path().join("private")).unwrap();
        fs::write(dir.path().join(".obsidian/app.md"), "x").unwrap();
        fs::write(dir.path().join("notes/a.md"), "x").unwrap();
        fs::write(dir.path().join("private/z.md"), "x").unwrap();
        fs::write(dir.path().join(".obsvecignore"), "private/\n").unwrap();

        let cfg = IndexConfig::default();
        let walk = walker(dir.path(), &cfg, &[]).unwrap();
        let found: Vec<String> = walk
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            .map(|e| {
                e.path()
                    .strip_prefix(dir.path())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();

        assert!(found.contains(&"notes/a.md".to_string()));
        assert!(!found.iter().any(|p| p.contains(".obsidian")));
        assert!(!found.iter().any(|p| p.contains("private/")));
    }
}
