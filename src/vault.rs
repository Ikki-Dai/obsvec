use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

use crate::config::IndexConfig;

pub fn collect_markdown(
    vault: &Path,
    cfg: &IndexConfig,
    cli_excludes: &[String],
) -> Result<Vec<PathBuf>> {
    if !vault.is_dir() {
        bail!("vault directory does not exist: {}", vault.display());
    }

    let walk = crate::ignore_rules::walker(vault, cfg, cli_excludes)?;
    let mut files = Vec::new();
    for entry in walk {
        let entry = entry.context("walk vault")?;
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        if !is_markdown(path) {
            continue;
        }
        files.push(path.to_path_buf());
    }
    files.sort();
    Ok(files)
}

pub fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
}

pub fn relative_path(vault: &Path, path: &Path) -> String {
    path.strip_prefix(vault)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn sha256_text(text: &str) -> String {
    sha256_hex(text.as_bytes())
}

pub fn read_text(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn mtime_ns(path: &Path) -> i64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

pub fn file_size(path: &Path) -> i64 {
    fs::metadata(path).map(|m| m.len() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn recognises_markdown_extensions() {
        assert!(is_markdown(Path::new("note.md")));
        assert!(is_markdown(Path::new("note.MD")));
        assert!(is_markdown(Path::new("note.Md")));
        assert!(!is_markdown(Path::new("note.txt")));
        assert!(!is_markdown(Path::new("note.markdown")));
        assert!(!is_markdown(Path::new("note")));
        assert!(!is_markdown(Path::new(".md")));
    }

    #[test]
    fn relative_path_strips_the_vault_and_uses_forward_slashes() {
        let vault = Path::new("/vault");
        let rel = relative_path(vault, Path::new("/vault/notes/sub/a.md"));
        assert_eq!(rel, "notes/sub/a.md");
    }

    #[test]
    fn relative_path_keeps_paths_outside_the_vault() {
        let vault = Path::new("/vault");
        let rel = relative_path(vault, Path::new("/elsewhere/a.md"));
        assert!(rel.ends_with("a.md"));
        assert!(rel.contains("elsewhere"));
    }

    #[test]
    fn relative_path_normalises_windows_separators() {
        // Build the paths with the platform separator so the test asserts the
        // same thing on Unix and Windows: on Unix a backslash is an ordinary
        // character in a file name, not a separator.
        let vault = Path::new("vault");
        let file = vault.join("notes").join("a.md");
        let rel = relative_path(vault, &file);
        assert_eq!(rel, "notes/a.md");
    }

    #[test]
    fn hashes_match_the_known_sha256_digest() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(sha256_text("abc"), sha256_hex(b"abc"));
        assert_eq!(sha256_text(""), sha256_hex(b""));
        assert_ne!(sha256_text("a"), sha256_text("b"));
    }

    #[test]
    fn reads_text_from_disk() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("a.md");
        fs::write(&path, "# 标题\n").unwrap();

        assert_eq!(read_text(&path).unwrap(), "# 标题\n");
    }

    #[test]
    fn reading_a_missing_file_is_an_error() {
        let dir = TempDir::new().unwrap();
        let err = read_text(&dir.path().join("missing.md")).unwrap_err();
        assert!(err.to_string().contains("missing.md"));
    }

    #[test]
    fn invalid_utf8_is_replaced_rather_than_failing() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("bad.md");
        fs::write(&path, [0x41, 0xff, 0x42]).unwrap();

        let text = read_text(&path).unwrap();
        assert!(text.starts_with('A'));
        assert!(text.ends_with('B'));
        assert!(text.contains('\u{fffd}'));
    }

    #[test]
    fn reports_size_and_mtime_for_real_files() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("a.md");
        fs::write(&path, "12345").unwrap();

        assert_eq!(file_size(&path), 5);
        assert!(mtime_ns(&path) > 0);
    }

    #[test]
    fn missing_files_report_zero_size_and_mtime() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("missing.md");

        assert_eq!(file_size(&path), 0);
        assert_eq!(mtime_ns(&path), 0);
    }
}
