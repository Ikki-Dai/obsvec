use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use ignore::gitignore::{Gitignore, GitignoreBuilder, Glob};
use ignore::Match;

use crate::config::IndexConfig;
use crate::vault::is_markdown;

/// One level of ignore rules: the patterns that apply to everything below
/// `root`.
struct Rules {
    root: PathBuf,
    matcher: Gitignore,
}

impl Rules {
    /// Match a path against this level. The path has to live below the root
    /// of the level; anything else is not covered by these rules.
    fn match_path(&self, path: &Path, is_dir: bool) -> Match<&Glob> {
        match path.strip_prefix(&self.root) {
            Ok(relative) => self.matcher.matched_path_or_any_parents(relative, is_dir),
            Err(_) => Match::None,
        }
    }
}

/// What a directory entry turned out to be once links were resolved.
enum EntryKind {
    Dir,
    File,
}

/// Walks a vault and collects the markdown files that survive the ignore
/// rules.
///
/// The rules are layered:
///
/// 1. the explicit excludes — the built-in defaults, `[index].exclude` and
///    `--exclude` — which win over everything else;
/// 2. one rule set per directory, from the deepest directory upwards, so a
///    rule in a subdirectory overrides a rule further up.
///
/// Every directory may carry its own ignore file: the obsvec ignore file
/// (`.obsvecignore` by default) is used when it exists, and the directory's
/// `.gitignore` is used otherwise.
pub struct Walker {
    excludes: Rules,
    ignore_file: String,
    follow_links: bool,
    /// The rule sets of the directories on the way down to the directory
    /// currently being walked, shallowest first.
    levels: Vec<Rules>,
}

impl Walker {
    pub fn new(vault: &Path, cfg: &IndexConfig, cli_excludes: &[String]) -> Result<Self> {
        Ok(Self {
            excludes: build_excludes(vault, cfg, cli_excludes)?,
            ignore_file: cfg.ignore_file.clone(),
            follow_links: cfg.follow_links,
            levels: Vec::new(),
        })
    }

    /// Collect every markdown file below `vault`.
    pub fn collect(&mut self, vault: &Path) -> Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        // The canonical paths of the directories on the way down. A link that
        // points back at one of them would send the walk in circles.
        let mut ancestors: Vec<PathBuf> = Vec::new();
        if let Ok(canonical) = fs::canonicalize(vault) {
            ancestors.push(canonical);
        }
        if let Some(rules) = self.load_rules(vault) {
            self.levels.push(rules);
        }
        self.walk(vault, &mut ancestors, &mut files)?;
        files.sort();
        Ok(files)
    }

    fn walk(
        &mut self,
        dir: &Path,
        ancestors: &mut Vec<PathBuf>,
        files: &mut Vec<PathBuf>,
    ) -> Result<()> {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) => {
                eprintln!("warning: cannot read {}: {err}", dir.display());
                return Ok(());
            }
        };

        let mut paths = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => paths.push(entry.path()),
                Err(err) => {
                    eprintln!("warning: cannot read an entry in {}: {err}", dir.display());
                }
            }
        }
        // A stable order keeps the index and the output reproducible.
        paths.sort();

        for path in paths {
            let kind = match self.kind_of(&path) {
                Some(kind) => kind,
                None => continue,
            };
            match kind {
                EntryKind::Dir => {
                    if self.is_ignored(&path, true) {
                        continue;
                    }
                    // Canonicalising resolves symbolic links and Windows
                    // junctions, so a link that points at one of the parent
                    // directories is detected as a loop.
                    let canonical = fs::canonicalize(&path).ok();
                    if let Some(canonical) = canonical.as_ref() {
                        if ancestors.iter().any(|ancestor| ancestor == canonical) {
                            eprintln!("warning: skipping link loop at {}", path.display());
                            continue;
                        }
                    }
                    let rules = self.load_rules(&path);
                    let mut pushed_level = false;
                    if let Some(rules) = rules {
                        self.levels.push(rules);
                        pushed_level = true;
                    }
                    let mut pushed_ancestor = false;
                    if let Some(canonical) = canonical {
                        ancestors.push(canonical);
                        pushed_ancestor = true;
                    }
                    self.walk(&path, ancestors, files)?;
                    if pushed_ancestor {
                        ancestors.pop();
                    }
                    if pushed_level {
                        self.levels.pop();
                    }
                }
                EntryKind::File => {
                    if !is_markdown(&path) {
                        continue;
                    }
                    if self.is_ignored(&path, false) {
                        continue;
                    }
                    files.push(path);
                }
            }
        }
        Ok(())
    }

    /// Decide what an entry is, following links when that is enabled.
    fn kind_of(&self, path: &Path) -> Option<EntryKind> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(err) => {
                eprintln!("warning: cannot stat {}: {err}", path.display());
                return None;
            }
        };
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            if !self.follow_links {
                return None;
            }
            // Windows reports junctions as symlinks too; following them
            // resolves the junction to the directory it points at.
            let target = match fs::metadata(path) {
                Ok(target) => target,
                // A broken link points at nothing.
                Err(_) => return None,
            };
            if target.is_dir() {
                Some(EntryKind::Dir)
            } else if target.is_file() {
                Some(EntryKind::File)
            } else {
                None
            }
        } else if file_type.is_dir() {
            Some(EntryKind::Dir)
        } else if file_type.is_file() {
            Some(EntryKind::File)
        } else {
            None
        }
    }

    /// Whether a path is excluded by the rules.
    fn is_ignored(&self, path: &Path, is_dir: bool) -> bool {
        // The explicit excludes win over the per-directory rules.
        match self.excludes.match_path(path, is_dir) {
            Match::Ignore(_) => return true,
            Match::Whitelist(_) => return false,
            Match::None => {}
        }
        // The deepest directory has the last word, like in git.
        for level in self.levels.iter().rev() {
            match level.match_path(path, is_dir) {
                Match::Ignore(_) => return true,
                Match::Whitelist(_) => return false,
                Match::None => {}
            }
        }
        false
    }

    /// The ignore rules of a directory: the obsvec ignore file if the
    /// directory has one, its `.gitignore` otherwise.
    fn load_rules(&self, dir: &Path) -> Option<Rules> {
        let custom = dir.join(&self.ignore_file);
        let gitignore = dir.join(".gitignore");
        let source = if custom.is_file() {
            custom
        } else if gitignore.is_file() {
            gitignore
        } else {
            return None;
        };

        let mut builder = GitignoreBuilder::new(dir);
        if let Some(err) = builder.add(&source) {
            eprintln!("warning: invalid rule in {}: {err}", source.display());
        }
        match builder.build() {
            Ok(matcher) => Some(Rules {
                root: dir.to_path_buf(),
                matcher,
            }),
            Err(err) => {
                eprintln!(
                    "warning: cannot read the ignore rules in {}: {err}",
                    source.display()
                );
                None
            }
        }
    }
}

/// Collect the markdown files of a vault that survive the ignore rules.
pub fn collect_markdown(
    vault: &Path,
    cfg: &IndexConfig,
    cli_excludes: &[String],
) -> Result<Vec<PathBuf>> {
    Walker::new(vault, cfg, cli_excludes)?.collect(vault)
}

/// The rules that exclude paths from the index: the built-in defaults, the
/// `[index].exclude` list and the `--exclude` patterns, in that order, so a
/// later pattern overrides an earlier one.
fn build_excludes(vault: &Path, cfg: &IndexConfig, cli_excludes: &[String]) -> Result<Rules> {
    let mut builder = GitignoreBuilder::new(vault);
    for pattern in cfg.exclude.iter().chain(cli_excludes.iter()) {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            continue;
        }
        builder
            .add_line(None, pattern)
            .with_context(|| format!("invalid exclude pattern: {pattern}"))?;
    }
    let matcher = builder.build().context("build the exclude rules")?;
    Ok(Rules {
        root: vault.to_path_buf(),
        matcher,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    fn setup() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join(".obsidian")).unwrap();
        fs::create_dir_all(dir.path().join("notes")).unwrap();
        fs::create_dir_all(dir.path().join("private")).unwrap();
        fs::write(dir.path().join(".obsidian/app.md"), "x").unwrap();
        fs::write(dir.path().join("notes/a.md"), "x").unwrap();
        fs::write(dir.path().join("private/z.md"), "x").unwrap();
        dir
    }

    fn found(dir: &tempfile::TempDir, cfg: &IndexConfig) -> Vec<String> {
        collect_markdown(dir.path(), cfg, &[])
            .unwrap()
            .iter()
            .map(|path| {
                path.strip_prefix(dir.path())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect()
    }

    #[test]
    fn applies_defaults_and_custom_ignore_file() {
        let dir = setup();
        fs::write(dir.path().join(".obsvecignore"), "private/\n").unwrap();

        let cfg = IndexConfig::default();
        let found = found(&dir, &cfg);

        assert!(found.contains(&"notes/a.md".to_string()));
        assert!(!found.iter().any(|p| p.contains(".obsidian")));
        assert!(!found.iter().any(|p| p.contains("private/")));
    }

    #[test]
    fn falls_back_to_gitignore_when_there_is_no_obsvecignore() {
        let dir = setup();
        fs::write(dir.path().join(".gitignore"), "private/\n").unwrap();

        let cfg = IndexConfig::default();
        let found = found(&dir, &cfg);

        assert!(found.contains(&"notes/a.md".to_string()));
        assert!(!found.iter().any(|p| p.contains("private/")));
    }

    #[test]
    fn the_obsvecignore_wins_over_the_gitignore_of_the_same_directory() {
        let dir = setup();
        // The gitignore excludes the notes, the obsvecignore does not, so the
        // obsvecignore has the last word.
        fs::write(dir.path().join(".gitignore"), "notes/\n").unwrap();
        fs::write(dir.path().join(".obsvecignore"), "private/\n").unwrap();

        let cfg = IndexConfig::default();
        let found = found(&dir, &cfg);

        assert!(found.contains(&"notes/a.md".to_string()));
        assert!(!found.iter().any(|p| p.contains("private/")));
    }

    #[test]
    fn every_directory_can_hold_its_own_ignore_file() {
        let dir = setup();
        fs::create_dir_all(dir.path().join("notes/sub")).unwrap();
        fs::write(dir.path().join("notes/sub/deep.md"), "x").unwrap();
        fs::write(dir.path().join("notes/sub/.obsvecignore"), "deep.md\n").unwrap();

        let cfg = IndexConfig::default();
        let found = found(&dir, &cfg);

        assert!(found.contains(&"notes/a.md".to_string()));
        assert!(!found.contains(&"notes/sub/deep.md".to_string()));
    }

    #[test]
    fn a_subdirectory_rule_overrides_a_rule_from_the_root() {
        let dir = setup();
        // The root excludes every file called a.md, the notes directory brings
        // its own one back.
        fs::write(dir.path().join(".obsvecignore"), "a.md\n").unwrap();
        fs::write(dir.path().join("notes/.obsvecignore"), "!a.md\n").unwrap();

        let cfg = IndexConfig::default();
        let found = found(&dir, &cfg);

        assert!(found.contains(&"notes/a.md".to_string()));
        // The note in the root directory stays excluded.
        assert!(!found.contains(&"a.md".to_string()));
    }

    #[test]
    fn an_excluded_directory_is_not_walked_into() {
        let dir = setup();
        fs::create_dir_all(dir.path().join("notes/sub")).unwrap();
        fs::write(dir.path().join("notes/sub/deep.md"), "x").unwrap();
        fs::write(dir.path().join(".obsvecignore"), "notes/\n").unwrap();

        let cfg = IndexConfig::default();
        let found = found(&dir, &cfg);

        // Like in git: the directory is skipped, so the file inside it is not
        // indexed either.
        assert!(!found.iter().any(|p| p.contains("notes")));
    }

    #[cfg(unix)]
    #[test]
    fn follows_symbolic_links() {
        let dir = setup();
        let outside = tempfile::TempDir::new().unwrap();
        fs::write(outside.path().join("linked.md"), "x").unwrap();
        symlink(outside.path(), dir.path().join("link")).unwrap();

        let cfg = IndexConfig::default();
        let found = found(&dir, &cfg);

        assert!(
            found.contains(&"link/linked.md".to_string()),
            "found: {found:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_back_to_the_vault_does_not_loop() {
        let dir = setup();
        symlink(dir.path(), dir.path().join("notes/loop")).unwrap();

        let cfg = IndexConfig::default();
        let found = found(&dir, &cfg);

        // The walk terminates and the files below the link are not indexed
        // twice.
        assert_eq!(
            found.iter().filter(|p| p.as_str() == "notes/a.md").count(),
            1,
            "found: {found:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_followed_when_they_are_switched_off() {
        let dir = setup();
        let outside = tempfile::TempDir::new().unwrap();
        fs::write(outside.path().join("linked.md"), "x").unwrap();
        symlink(outside.path(), dir.path().join("link")).unwrap();

        let cfg = IndexConfig {
            follow_links: false,
            ..IndexConfig::default()
        };
        let found = found(&dir, &cfg);

        assert!(
            !found.iter().any(|p| p.contains("link")),
            "found: {found:?}"
        );
    }
}
