use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

static TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[\s(（\[{,，;；:：>])#([\p{L}\p{N}_/\-]+)").expect("tag regex")
});
static WIKI_LINK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(!?)\[\[([^\[\]]+?)\]\]").expect("wiki link regex"));
static MD_LINK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[[^\]]*\]\(([^)\s]+)\)").expect("markdown link regex"));
static INLINE_CODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`[^`]*`").expect("inline code regex"));

#[derive(Debug, Clone, Default)]
pub struct ParsedNote {
    /// Parsed frontmatter as JSON (`Value::Null` when absent or invalid).
    pub frontmatter: Value,
    pub title: Option<String>,
    pub tags: Vec<String>,
    /// Tags that came only from the YAML frontmatter (before inline tags were merged).
    pub frontmatter_tags: Vec<String>,
    pub aliases: Vec<String>,
    pub links: Vec<String>,
    pub body: String,
    /// 0-based line index in the original file where the body starts.
    pub body_start_line: usize,
}

pub fn parse(content: &str) -> ParsedNote {
    parse_named(content, None)
}

/// Parse a note. `name` is the path of the file the content came from; it is
/// used to tell the user which file a broken frontmatter belongs to.
pub fn parse_named(content: &str, name: Option<&str>) -> ParsedNote {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let lines: Vec<&str> = content.lines().collect();

    if let Some(frontmatter) = split_frontmatter(&lines) {
        let (yaml, end_line) = frontmatter;
        match serde_yaml_ng::from_str::<Value>(&yaml) {
            Ok(value) => {
                let body = lines[end_line + 1..].join("\n");
                let (tags, aliases, links) = extract_fields(&value);
                let frontmatter_tags = tags.clone();
                let title = title_field(&value);
                let mut note = ParsedNote {
                    frontmatter: value,
                    title,
                    tags,
                    frontmatter_tags,
                    aliases,
                    links,
                    body,
                    body_start_line: end_line + 1,
                };
                note.finish();
                return note;
            }
            Err(err) => match name {
                Some(name) => eprintln!(
                    "warning: {name}: invalid YAML frontmatter ({err}); indexing as plain text"
                ),
                None => {
                    eprintln!("warning: invalid YAML frontmatter ({err}); indexing as plain text")
                }
            },
        }
    }

    let mut note = ParsedNote {
        frontmatter: Value::Null,
        title: None,
        tags: Vec::new(),
        frontmatter_tags: Vec::new(),
        aliases: Vec::new(),
        links: Vec::new(),
        body: content.to_string(),
        body_start_line: 0,
    };
    note.finish();
    note
}

impl ParsedNote {
    fn finish(&mut self) {
        if self.title.is_none() {
            self.title = first_h1(&self.body);
        }
        if !self.body.is_empty() {
            for tag in inline_tags(&self.body) {
                push_unique_ci(&mut self.tags, tag);
            }
            for link in inline_links(&self.body) {
                push_unique(&mut self.links, link);
            }
        }
        self.tags.retain(|t| !t.is_empty());
        self.aliases.retain(|a| !a.trim().is_empty());
        self.links.retain(|l| !l.trim().is_empty());
    }
}

/// Returns the YAML slice and the 0-based line index of the closing marker.
fn split_frontmatter<'a>(lines: &'a [&'a str]) -> Option<(String, usize)> {
    if lines.first()?.trim_end() != "---" {
        return None;
    }
    let end = (1..lines.len()).find(|&i| {
        let t = lines[i].trim_end();
        t == "---" || t == "..."
    })?;
    Some((lines[1..end].join("\n"), end))
}

fn extract_fields(value: &Value) -> (Vec<String>, Vec<String>, Vec<String>) {
    let tags = tags_from_value(value.get("tags"));
    let aliases = text_list(value.get("aliases"), false);
    let links = {
        let mut links = text_list(value.get("links"), true);
        for l in text_list(value.get("link"), true) {
            push_unique(&mut links, l);
        }
        links
    };
    (tags, aliases, links)
}

fn title_field(value: &Value) -> Option<String> {
    value
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn tags_from_value(value: Option<&Value>) -> Vec<String> {
    let mut tags = Vec::new();
    match value {
        Some(Value::String(s)) => {
            for part in s.split([',', ';']).flat_map(str::split_whitespace) {
                push_unique_ci(&mut tags, normalize_tag(part));
            }
        }
        Some(Value::Array(items)) => {
            for item in items {
                match item {
                    Value::String(s) => {
                        for part in s.split([',', ';']).flat_map(str::split_whitespace) {
                            push_unique_ci(&mut tags, normalize_tag(part));
                        }
                    }
                    Value::Number(n) => push_unique_ci(&mut tags, n.to_string()),
                    _ => {}
                }
            }
        }
        Some(Value::Number(n)) => push_unique_ci(&mut tags, n.to_string()),
        _ => {}
    }
    tags
}

fn text_list(value: Option<&Value>, split_lines: bool) -> Vec<String> {
    let mut out = Vec::new();
    match value {
        Some(Value::String(s)) => {
            let parts: Vec<&str> = if split_lines {
                s.split('\n').collect()
            } else {
                vec![s.as_str()]
            };
            for part in parts {
                let part = part.trim();
                if !part.is_empty() {
                    push_unique(&mut out, part.to_string());
                }
            }
        }
        Some(Value::Array(items)) => {
            for item in items {
                if let Value::String(s) = item {
                    let s = s.trim();
                    if !s.is_empty() {
                        push_unique(&mut out, s.to_string());
                    }
                }
            }
        }
        _ => {}
    }
    out
}

fn normalize_tag(raw: &str) -> String {
    raw.trim().trim_start_matches('#').trim().to_string()
}

fn push_unique_ci(out: &mut Vec<String>, value: String) {
    if value.is_empty() {
        return;
    }
    if !out.iter().any(|v| v.eq_ignore_ascii_case(&value)) {
        out.push(value);
    }
}

fn push_unique(out: &mut Vec<String>, value: String) {
    if value.is_empty() {
        return;
    }
    if !out.iter().any(|v| v == &value) {
        out.push(value);
    }
}

fn first_h1(body: &str) -> Option<String> {
    let mut fence: Option<String> = None;
    for line in body.lines() {
        let t = line.trim_start();
        if let Some(marker) = &fence {
            if t.starts_with(marker) {
                fence = None;
            }
            continue;
        }
        if let Some(marker) = fence_marker(t) {
            fence = Some(marker);
            continue;
        }
        if let Some(title) = t.strip_prefix("# ") {
            let title = title.trim();
            if !title.is_empty() {
                return Some(title.to_string());
            }
        }
    }
    None
}

fn inline_tags(body: &str) -> Vec<String> {
    let stripped = strip_code(body);
    TAG_RE
        .captures_iter(&stripped)
        .filter_map(|cap| cap.get(1).map(|m| normalize_tag(m.as_str())))
        .filter(|t| !t.is_empty())
        .collect()
}

fn inline_links(body: &str) -> Vec<String> {
    let stripped = strip_code(body);
    let mut out = Vec::new();

    for cap in WIKI_LINK_RE.captures_iter(&stripped) {
        if cap.get(1).is_some_and(|m| m.as_str() == "!") {
            continue;
        }
        let inner = &cap[2];
        let target = inner.split('|').next().unwrap_or("").trim();
        if !target.is_empty() {
            push_unique(&mut out, target.to_string());
        }
    }

    for cap in MD_LINK_RE.captures_iter(&stripped) {
        let target = cap[1].trim();
        if target.starts_with("http://")
            || target.starts_with("https://")
            || target.starts_with("mailto:")
            || target.starts_with('#')
        {
            continue;
        }
        let target = target.split('#').next().unwrap_or("").trim();
        if !target.is_empty() {
            push_unique(&mut out, target.to_string());
        }
    }

    out
}

fn strip_code(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut fence: Option<String> = None;
    for line in body.lines() {
        let t = line.trim_start();
        if let Some(marker) = &fence {
            if t.starts_with(marker) {
                fence = None;
            }
            out.push('\n');
            continue;
        }
        if let Some(marker) = fence_marker(t) {
            fence = Some(marker);
            out.push('\n');
            continue;
        }
        out.push_str(&INLINE_CODE_RE.replace_all(line, " "));
        out.push('\n');
    }
    out
}

fn fence_marker(trimmed_start: &str) -> Option<String> {
    for ch in ['`', '~'] {
        let count = trimmed_start.chars().take_while(|c| *c == ch).count();
        if count >= 3 {
            return Some(ch.to_string().repeat(count));
        }
    }
    None
}

/// Lowercase and strip a leading '#' for exact tag filtering.
pub fn normalize_tag_key(raw: &str) -> String {
    raw.trim().trim_start_matches('#').trim().to_lowercase()
}

pub fn dedup_tags(tags: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tag in tags {
        let key = normalize_tag_key(tag);
        if !key.is_empty() && seen.insert(key) {
            out.push(tag.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tags_list_aliases_and_links() {
        let note = parse(
            "---\n\
             title: 向量库\n\
             tags: [Rust, \"#sqlite\", 数据库]\n\
             aliases:\n  - 检索\n  - vector db\n\
             links: [其他笔记]\n\
             ---\n\
             # 正文标题\n\n\
             正文 #内联标签 和 [[双链目标|别名]] 还有 [本地](notes/a.md)，\
             忽略 [[!图片.png]] 与 https://example.com\n",
        );
        assert_eq!(note.title.as_deref(), Some("向量库"));
        assert_eq!(note.tags, vec!["Rust", "sqlite", "数据库", "内联标签"]);
        assert_eq!(note.aliases, vec!["检索", "vector db"]);
        assert!(note.links.contains(&"其他笔记".to_string()));
        assert!(note.links.contains(&"双链目标".to_string()));
        assert!(note.links.contains(&"notes/a.md".to_string()));
        assert!(!note.links.iter().any(|l| l.contains("example.com")));
        assert_eq!(note.body_start_line, 8);
        assert!(!note.body.contains("tags:"));
    }

    #[test]
    fn tags_as_comma_string() {
        let note = parse("---\ntags: a, b c\n---\nbody\n");
        assert_eq!(note.tags, vec!["a", "b", "c"]);
    }

    #[test]
    fn invalid_frontmatter_falls_back_to_plain_text() {
        let note = parse("---\ntags: [unclosed\n---\n# 标题\n内容\n");
        assert_eq!(note.frontmatter, Value::Null);
        assert!(note.body.contains("tags: [unclosed"));
        assert_eq!(note.title.as_deref(), Some("标题"));
    }

    #[test]
    fn ignores_tags_and_links_inside_code() {
        let note =
            parse("# t\n\n```rust\n# not-a-tag\n[[not-a-link]]\n```\n\n`#也被忽略` #real #real\n");
        assert_eq!(note.tags, vec!["real"]);
        assert!(!note.links.iter().any(|l| l == "not-a-link"));
    }

    #[test]
    fn no_frontmatter() {
        let note = parse("# Title\n\nhello [[x]]\n");
        assert_eq!(note.frontmatter, Value::Null);
        assert_eq!(note.title.as_deref(), Some("Title"));
        assert_eq!(note.links, vec!["x"]);
    }

    #[test]
    fn normalises_tag_keys() {
        assert_eq!(normalize_tag_key("#Rust"), "rust");
        assert_eq!(normalize_tag_key("  RUST  "), "rust");
        assert_eq!(normalize_tag_key("##rust"), "rust");
        assert_eq!(normalize_tag_key(""), "");
        assert_eq!(normalize_tag_key("#"), "");
        assert_eq!(normalize_tag_key("数据"), "数据");
    }

    #[test]
    fn deduplicates_tags_case_insensitively_keeping_the_first() {
        let tags = dedup_tags(&[
            "Rust".to_string(),
            "rust".to_string(),
            "#SQLite".to_string(),
            "sqlite".to_string(),
            "  ".to_string(),
            "数据库".to_string(),
        ]);
        // The first spelling of each tag is kept; only the comparison key is
        // normalised.
        assert_eq!(tags, vec!["Rust", "#SQLite", "数据库"]);
    }

    #[test]
    fn falls_back_to_the_first_h1_for_the_title() {
        let note = parse("intro text\n\n# The Title\n\nmore\n");
        assert_eq!(note.title.as_deref(), Some("The Title"));
    }

    #[test]
    fn ignores_an_h1_inside_a_code_fence() {
        let note = parse("```\n# Not A Title\n```\n\n# Real Title\n");
        assert_eq!(note.title.as_deref(), Some("Real Title"));
    }

    #[test]
    fn strips_a_byte_order_mark() {
        let note = parse("\u{feff}---\ntitle: 带 BOM\n---\n正文\n");
        assert_eq!(note.title.as_deref(), Some("带 BOM"));
        assert_eq!(note.frontmatter["title"], Value::from("带 BOM"));
        assert!(note.body.contains("正文"));
    }

    #[test]
    fn accepts_a_dotted_frontmatter_terminator() {
        let note = parse("---\ntitle: 点号结尾\n...\n正文\n");
        assert_eq!(note.title.as_deref(), Some("点号结尾"));
        assert!(!note.body.contains("title:"));
    }

    #[test]
    fn reads_the_singular_link_field() {
        let note = parse("---\nlink: 单数链接\n---\n正文\n");
        assert!(note.links.contains(&"单数链接".to_string()));
    }

    #[test]
    fn reads_links_from_a_multiline_string() {
        let note = parse("---\nlinks: |\n  第一条\n  第二条\n---\n正文\n");
        assert!(note.links.contains(&"第一条".to_string()));
        assert!(note.links.contains(&"第二条".to_string()));
    }

    #[test]
    fn reads_aliases_from_a_plain_string() {
        let note = parse("---\naliases: 只有一个别名\n---\n正文\n");
        assert_eq!(note.aliases, vec!["只有一个别名"]);
    }

    #[test]
    fn accepts_numeric_tags() {
        let note = parse("---\ntags: [2024, 42]\n---\n正文\n");
        assert!(note.tags.contains(&"2024".to_string()));
        assert!(note.tags.contains(&"42".to_string()));
    }

    #[test]
    fn inline_tags_need_a_word_boundary() {
        let note = parse("word#notag and (#yes) and #start\n");
        assert_eq!(note.tags, vec!["yes", "start"]);
    }

    #[test]
    fn body_starts_after_the_frontmatter_block() {
        let note = parse("---\ntitle: t\n---\n# H\n\nbody\n");
        // The closing "---" is on line 2, so the body starts on line 3.
        assert_eq!(note.body_start_line, 3);
        assert_eq!(note.body.lines().next(), Some("# H"));
    }

    #[test]
    fn body_starts_at_the_first_line_without_frontmatter() {
        let note = parse("# H\n\nbody\n");
        assert_eq!(note.body_start_line, 0);
        assert_eq!(note.body, "# H\n\nbody\n");
    }

    #[test]
    fn keeps_frontmatter_tags_separate_from_inline_tags() {
        let note = parse("---\ntags: [from-frontmatter]\n---\n正文 #inline\n");
        assert_eq!(note.frontmatter_tags, vec!["from-frontmatter"]);
        assert!(note.tags.contains(&"from-frontmatter".to_string()));
        assert!(note.tags.contains(&"inline".to_string()));
    }

    #[test]
    fn ignores_external_markdown_links() {
        let note = parse("[外链](https://example.com) [锚点](#section) [本地](a.md)\n");
        assert_eq!(note.links, vec!["a.md"]);
    }

    #[test]
    fn keeps_the_wiki_link_target_without_the_alias() {
        let note = parse("[[目标|显示别名]]\n");
        assert_eq!(note.links, vec!["目标"]);
    }

    #[test]
    fn ignores_embedded_images() {
        let note = parse("![[图片.png]]\n");
        assert!(note.links.is_empty());
    }
}
