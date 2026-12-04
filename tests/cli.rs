use std::fs;
use std::path::Path;

use assert_cmd::Command;
use tempfile::TempDir;

fn bin() -> Command {
    Command::cargo_bin("obsvec").unwrap()
}

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn setup() -> TempDir {
    let dir = TempDir::new().unwrap();
    write(
        &dir.path().join("a.md"),
        "---\n\
         title: 向量检索\n\
         tags: [rust, sqlite]\n\
         aliases: [语义搜索]\n\
         ---\n\
         # 向量检索\n\n\
         sqlite-vec 使用 mmap 管理向量页，内存占用低。\n\n\
         ```rust\n\
         let x = 1;\n\
         ```\n",
    );
    write(
        &dir.path().join("b.md"),
        "---\n\
         tags: [other]\n\
         ---\n\
         # 其他\n\n\
         这里也提到 mmap，但没有 rust 标签。\n",
    );
    write(
        &dir.path().join("notes/c.md"),
        "# 嵌套\n\n[[a]] 双链指向 a。\n",
    );
    dir
}

fn index(dir: &TempDir) {
    bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--fts-only",
        ])
        .assert()
        .success();
}

fn search_json(dir: &TempDir, args: &[&str]) -> serde_json::Value {
    let output = bin()
        .args([
            "search",
            "--vault",
            dir.path().to_str().unwrap(),
            "--no-vector",
            "--no-rerank",
            "--json",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "search failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn indexes_and_searches_full_text() {
    let dir = setup();
    index(&dir);

    let json = search_json(&dir, &["mmap"]);
    let hits = json["hits"].as_array().unwrap();
    assert!(!hits.is_empty());
    assert!(hits.iter().any(|hit| hit["path"] == "a.md"));
}

#[test]
fn tag_filter_restricts_results() {
    let dir = setup();
    index(&dir);

    let json = search_json(&dir, &["--tag", "rust", "mmap"]);
    let hits = json["hits"].as_array().unwrap();
    assert!(!hits.is_empty());
    assert!(hits.iter().all(|hit| hit["path"] == "a.md"));
    assert!(hits[0]["tags"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tag| tag == "rust"));
}

#[test]
fn finds_note_by_alias() {
    let dir = setup();
    index(&dir);

    let json = search_json(&dir, &["语义搜索"]);
    let hits = json["hits"].as_array().unwrap();
    assert!(!hits.is_empty());
    assert_eq!(hits[0]["path"], "a.md");
}

#[test]
fn incremental_skips_unchanged_and_removes_deleted() {
    let dir = setup();
    index(&dir);

    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--fts-only",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("3 skipped"), "stdout: {stdout}");

    let stats = bin()
        .args(["stats", "--vault", dir.path().to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert_eq!(value["files"], 3);

    fs::remove_file(dir.path().join("b.md")).unwrap();
    index(&dir);

    let stats = bin()
        .args(["stats", "--vault", dir.path().to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert_eq!(value["files"], 2);
}

#[test]
fn obsvecignore_excludes_directories() {
    let dir = setup();
    write(&dir.path().join("private/secret.md"), "# secret\n\nmmap\n");
    write(&dir.path().join(".obsvecignore"), "private/\n");

    index(&dir);

    let stats = bin()
        .args(["stats", "--vault", dir.path().to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert_eq!(value["files"], 3);

    let json = search_json(&dir, &["secret"]);
    assert!(json["hits"].as_array().unwrap().is_empty());
}

#[test]
fn gitignore_is_used_when_there_is_no_obsvecignore() {
    let dir = setup();
    write(
        &dir.path().join("private/secret.md"),
        "# secret\n\nGITIGNORED\n",
    );
    write(&dir.path().join(".gitignore"), "private/\n");

    index(&dir);

    assert_eq!(stats_json(&dir)["files"], 3);
    assert!(search_json(&dir, &["GITIGNORED"])["hits"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn the_obsvecignore_wins_over_the_gitignore_of_the_same_directory() {
    let dir = setup();
    // The gitignore would exclude the notes, the obsvecignore does not, so
    // the obsvecignore has the last word.
    write(&dir.path().join(".gitignore"), "notes/\n");
    write(&dir.path().join(".obsvecignore"), "private/\n");
    write(
        &dir.path().join("private/secret.md"),
        "# secret\n\nPRIVATE\n",
    );

    index(&dir);

    // The notes are in, the private directory is out.
    assert_eq!(stats_json(&dir)["files"], 3);
    assert!(search_json(&dir, &["嵌套"])["hits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|hit| hit["path"] == "notes/c.md"));
    assert!(search_json(&dir, &["PRIVATE"])["hits"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn every_directory_can_hold_its_own_ignore_file() {
    let dir = setup();
    write(
        &dir.path().join("notes/sub/deep.md"),
        "# deep\n\n目录级别关键词DEEP\n",
    );
    write(&dir.path().join("notes/sub/.obsvecignore"), "deep.md\n");

    index(&dir);

    assert_eq!(stats_json(&dir)["files"], 3);
    assert!(search_json(&dir, &["目录级别关键词DEEP"])["hits"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[cfg(unix)]
#[test]
fn linked_notes_are_indexed() {
    let dir = setup();
    let outside = TempDir::new().unwrap();
    write(
        &outside.path().join("linked.md"),
        "# linked\n\n链接关键词LINKED\n",
    );
    std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();

    index(&dir);

    assert_eq!(stats_json(&dir)["files"], 4);
    assert!(search_json(&dir, &["链接关键词LINKED"])["hits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|hit| hit["path"] == "link/linked.md"));
}

#[cfg(unix)]
#[test]
fn a_link_back_to_the_vault_does_not_loop() {
    let dir = setup();
    std::os::unix::fs::symlink(dir.path(), dir.path().join("notes/loop")).unwrap();

    index(&dir);

    // The walk finishes and every note is indexed exactly once.
    assert_eq!(stats_json(&dir)["files"], 3);
}

#[test]
fn a_broken_frontmatter_names_the_file() {
    let dir = setup();
    write(
        &dir.path().join("broken.md"),
        "---\ntags: [unclosed\n---\n# 标题\n",
    );

    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--fts-only",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("broken.md"),
        "the warning must name the file: {stderr}"
    );
}

#[test]
fn the_config_command_hides_the_api_key() {
    let dir = setup();
    write(
        &dir.path().join(".obsvec.toml"),
        "[embedding]\napi_key = \"sk-super-secret\"\n",
    );

    let output = bin()
        .args(["config", "--vault", dir.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("sk-super-secret"), "stdout: {stdout}");
    assert!(stdout.contains("api_key = \"***\""), "stdout: {stdout}");
}

#[test]
fn init_keeps_an_existing_gitignore_in_charge() {
    let dir = TempDir::new().unwrap();
    write(&dir.path().join(".gitignore"), "private/\n");

    let output = bin()
        .args(["init", "--vault", dir.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(output.status.success());

    // The .gitignore stays in charge, so no .obsvecignore is written.
    assert!(!dir.path().join(".obsvecignore").exists());
    assert!(dir.path().join(".obsvec.toml").exists());
}

#[test]
fn the_generated_ignore_file_excludes_the_config_file() {
    let dir = TempDir::new().unwrap();

    let output = bin()
        .args(["init", "--vault", dir.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(output.status.success());

    let ignore = fs::read_to_string(dir.path().join(".obsvecignore")).unwrap();
    assert!(
        ignore.contains(".obsvec.toml"),
        "the ignore file must exclude the config: {ignore}"
    );
}

#[test]
fn dry_run_does_not_create_index() {
    let dir = setup();
    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("dry run"));
    assert!(!dir.path().join(".index").exists());
}

fn stats_json(dir: &TempDir) -> serde_json::Value {
    let output = bin()
        .args(["stats", "--vault", dir.path().to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn single_file_index_updates_only_that_file() {
    let dir = setup();
    index(&dir);
    assert_eq!(stats_json(&dir)["files"], 3);

    write(
        &dir.path().join("notes/c.md"),
        "# 嵌套\n\n单文件增量关键词XYZ\n",
    );
    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--fts-only",
            "--file",
            "notes/c.md",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("1 indexed"), "stdout: {stdout}");
    assert_eq!(stats_json(&dir)["files"], 3);

    let json = search_json(&dir, &["单文件增量关键词XYZ"]);
    assert!(json["hits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|hit| hit["path"] == "notes/c.md"));
}

#[test]
fn single_file_index_deletes_missing_path() {
    let dir = setup();
    write(
        &dir.path().join("notes/unique.md"),
        "# 唯一\n\n删除测试关键词UNIQUE\n",
    );
    index(&dir);
    assert_eq!(stats_json(&dir)["files"], 4);

    fs::remove_file(dir.path().join("notes/unique.md")).unwrap();
    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--fts-only",
            "--file",
            "notes/unique.md",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 deleted"));
    assert_eq!(stats_json(&dir)["files"], 3);

    let json = search_json(&dir, &["删除测试关键词UNIQUE"]);
    assert!(json["hits"].as_array().unwrap().is_empty());
}

#[test]
fn single_file_index_skips_excluded_path() {
    let dir = setup();
    write(&dir.path().join(".obsvecignore"), "private/\n");
    write(
        &dir.path().join("private/secret.md"),
        "# secret\n\n排除测试关键词PRIVATE\n",
    );
    index(&dir);
    assert_eq!(stats_json(&dir)["files"], 3);

    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--fts-only",
            "--file",
            "private/secret.md",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("excluded"));
    assert_eq!(stats_json(&dir)["files"], 3);
    assert!(search_json(&dir, &["排除测试关键词PRIVATE"])["hits"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn single_file_index_accepts_absolute_path() {
    let dir = setup();
    index(&dir);

    let absolute = dir.path().join("a.md");
    write(&absolute, "# 更新\n\n绝对路径关键词ABS\n");
    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--fts-only",
            "--file",
            absolute.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json = search_json(&dir, &["绝对路径关键词ABS"]);
    assert!(json["hits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|hit| hit["path"] == "a.md"));
}

#[test]
fn init_creates_the_config_the_ignore_file_and_the_index() {
    let dir = TempDir::new().unwrap();

    let output = bin()
        .args(["init", "--vault", dir.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(dir.path().join(".obsvec.toml").exists());
    assert!(dir.path().join(".obsvecignore").exists());
    assert!(dir.path().join(".index").join("obsvec.db").exists());

    // The generated configuration must be valid and loadable.
    let output = bin()
        .args(["config", "--vault", dir.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("config:"), "stdout: {stdout}");
    assert!(stdout.contains("[embedding]"), "stdout: {stdout}");
    assert!(stdout.contains("[search]"), "stdout: {stdout}");
}

#[test]
fn init_is_idempotent_and_force_recreates_the_index() {
    let dir = setup();
    index(&dir);
    assert_eq!(stats_json(&dir)["files"], 3);

    let output = bin()
        .args(["init", "--vault", dir.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(output.status.success());
    // A plain init keeps the existing index.
    assert_eq!(stats_json(&dir)["files"], 3);

    let output = bin()
        .args(["init", "--vault", dir.path().to_str().unwrap(), "--force"])
        .output()
        .unwrap();
    assert!(output.status.success());
    // --force starts from an empty index.
    assert_eq!(stats_json(&dir)["files"], 0);
}

#[test]
fn tags_lists_the_indexed_tags() {
    let dir = setup();
    index(&dir);

    let output = bin()
        .args(["tags", "--vault", dir.path().to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let tags: Vec<String> = value
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["tag"].as_str().unwrap().to_string())
        .collect();
    assert!(tags.contains(&"rust".to_string()), "tags: {tags:?}");
    assert!(tags.contains(&"sqlite".to_string()), "tags: {tags:?}");
}

#[test]
fn exclude_flag_skips_matching_files() {
    let dir = setup();
    write(
        &dir.path().join("private/secret.md"),
        "# secret\n\n排除关键词EXCLUDED\n",
    );

    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--fts-only",
            "--exclude",
            "private/",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());

    assert_eq!(stats_json(&dir)["files"], 3);
    assert!(search_json(&dir, &["排除关键词EXCLUDED"])["hits"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn a_repeated_tag_still_matches() {
    // The tag filter is an AND filter; repeating a tag must not exclude
    // every note.
    let dir = setup();
    index(&dir);

    let json = search_json(&dir, &["--tag", "rust", "--tag", "rust", "mmap"]);
    let hits = json["hits"].as_array().unwrap();
    assert!(!hits.is_empty());
    assert!(hits.iter().all(|hit| hit["path"] == "a.md"));
}

#[test]
fn deleting_a_file_with_a_different_case_removes_the_entry() {
    let dir = setup();
    write(
        &dir.path().join("notes/Unique.md"),
        "# 唯一\n\n大小写关键词CASE\n",
    );
    index(&dir);
    assert_eq!(stats_json(&dir)["files"], 4);

    fs::remove_file(dir.path().join("notes/Unique.md")).unwrap();
    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--fts-only",
            "--file",
            "notes/unique.md",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());

    assert_eq!(stats_json(&dir)["files"], 3);
    assert!(search_json(&dir, &["大小写关键词CASE"])["hits"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn a_missing_vault_is_reported() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("nope");

    let output = bin()
        .args(["index", "--vault", missing.to_str().unwrap(), "--fts-only"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("vault directory does not exist"));
}

#[test]
fn searching_without_an_index_is_reported() {
    let dir = TempDir::new().unwrap();

    let output = bin()
        .args([
            "search",
            "--vault",
            dir.path().to_str().unwrap(),
            "--no-vector",
            "query",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("index not found"), "stderr: {stderr}");
}

#[test]
fn a_full_rebuild_reindexes_everything() {
    let dir = setup();
    index(&dir);

    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--fts-only",
            "--full",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("3 indexed"), "stdout: {stdout}");
    assert_eq!(stats_json(&dir)["files"], 3);
}

#[test]
fn a_changed_chunker_setting_requires_a_full_rebuild() {
    let dir = setup();
    index(&dir);

    write(
        &dir.path().join(".obsvec.toml"),
        "[index]\nmax_chunk_tokens = 200\n",
    );

    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--fts-only",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("chunker settings changed"),
        "stderr: {stderr}"
    );

    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--fts-only",
            "--full",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(stats_json(&dir)["files"], 3);
}

#[test]
fn a_dry_run_of_a_single_file_writes_nothing() {
    let dir = setup();

    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--dry-run",
            "--file",
            "a.md",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("dry run"), "stdout: {stdout}");
    assert!(!dir.path().join(".index").exists());
}

#[test]
fn search_reports_no_results_for_an_unknown_term() {
    let dir = setup();
    index(&dir);

    let json = search_json(&dir, &["绝对不存在的词zzzz"]);
    assert!(json["hits"].as_array().unwrap().is_empty());
}

/// A note long enough that the chunk count depends on the chunk size.
fn write_long_note(dir: &TempDir) {
    let body = "这是一段比较长的中文内容，用来观察不同分块大小带来的差异。".repeat(40);
    write(&dir.path().join("big.md"), &format!("# 大文件\n\n{body}\n"));
}

/// Run a dry-run index and return the reported chunk count for `big.md`.
fn chunk_count_of(dir: &TempDir, extra: &[&str]) -> usize {
    let mut args = vec![
        "index",
        "--vault",
        dir.path().to_str().unwrap(),
        "--dry-run",
        "--verbose",
    ];
    args.extend_from_slice(extra);
    let output = bin().args(&args).output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let marker = "big.md (";
    let start = stdout.find(marker).expect("chunk count in output") + marker.len();
    let end = stdout[start..].find(' ').unwrap() + start;
    stdout[start..end].parse().unwrap()
}

#[test]
fn chunk_size_changes_the_chunk_count() {
    let dir = TempDir::new().unwrap();
    write_long_note(&dir);

    let default = chunk_count_of(&dir, &[]);
    let small = chunk_count_of(&dir, &["--chunk-size", "64"]);
    let medium = chunk_count_of(&dir, &["--chunk-size", "200"]);

    // Smaller chunks mean more chunks.
    assert!(small > medium, "small={small} medium={medium}");
    assert!(medium > default, "medium={medium} default={default}");
}

#[test]
fn the_old_max_chunk_tokens_name_still_works() {
    let dir = TempDir::new().unwrap();
    write_long_note(&dir);

    // `--max-chunk-tokens` shipped in v0.2.1; it stays as a hidden alias.
    let old = chunk_count_of(&dir, &["--max-chunk-tokens", "64"]);
    let new = chunk_count_of(&dir, &["--chunk-size", "64"]);
    assert_eq!(old, new);
}

#[test]
fn chunk_size_out_of_range_is_rejected() {
    let dir = setup();

    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--fts-only",
            "--chunk-size",
            "10",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("64..=4096"), "stderr: {stderr}");
}

#[test]
fn chunk_size_overrides_the_config_file() {
    let dir = TempDir::new().unwrap();
    write_long_note(&dir);
    write(
        &dir.path().join(".obsvec.toml"),
        "[index]\nmax_chunk_tokens = 300\n",
    );

    let from_config = chunk_count_of(&dir, &[]);
    let from_flag = chunk_count_of(&dir, &["--chunk-size", "64"]);
    assert_ne!(from_config, from_flag);
    assert!(from_flag > from_config);
}

#[test]
fn changing_the_chunk_size_requires_a_full_rebuild() {
    let dir = setup();
    index(&dir);

    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--fts-only",
            "--chunk-size",
            "128",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("chunker settings changed"),
        "stderr: {stderr}"
    );

    // An explicit full rebuild adopts the new size ...
    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--fts-only",
            "--chunk-size",
            "128",
            "--full",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());

    // ... and the same size is accepted afterwards.
    let output = bin()
        .args([
            "index",
            "--vault",
            dir.path().to_str().unwrap(),
            "--fts-only",
            "--chunk-size",
            "128",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
}
