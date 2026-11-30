#[derive(Debug, Clone)]
pub struct Chunk {
    pub heading: String,
    /// 1-based line number in the original file.
    pub start_line: usize,
    /// 1-based line number in the original file.
    pub end_line: usize,
    pub content: String,
    pub token_count: usize,
}

#[derive(Debug, Clone)]
struct Line {
    idx: usize,
    text: String,
}

/// Split markdown into heading-aware chunks. `max_tokens` is the budget for the
/// chunk content only; the caller subtracts any embedding-context overhead.
pub fn chunk(
    body: &str,
    line_offset: usize,
    max_tokens: usize,
    overlap_tokens: usize,
) -> Vec<Chunk> {
    let max = max_tokens.max(50);
    let overlap = overlap_tokens.min(max / 2);

    let lines: Vec<&str> = body.lines().collect();
    let mut out = Vec::new();
    let mut cur: Vec<Line> = Vec::new();
    let mut cur_tokens = 0usize;
    let mut cur_is_overlap = false;
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let raw = lines[i];
        let trimmed = raw.trim_start();

        if let Some((level, text)) = heading(trimmed) {
            if !cur_is_overlap {
                flush_chunk(
                    &mut cur,
                    &mut out,
                    &heading_path(&stack),
                    line_offset,
                    overlap,
                );
            }
            cur.clear();
            cur_tokens = 0;
            cur_is_overlap = false;
            while stack.last().is_some_and(|(l, _)| *l >= level) {
                stack.pop();
            }
            stack.push((level, text.to_string()));
            i += 1;
            continue;
        }

        if let Some(marker) = fence_marker(trimmed) {
            let start = i;
            i += 1;
            while i < lines.len() {
                let t = lines[i].trim_start();
                i += 1;
                if t.starts_with(&marker) {
                    break;
                }
            }
            let unit = (start..i)
                .map(|idx| Line {
                    idx,
                    text: lines[idx].to_string(),
                })
                .collect();
            add_unit(
                unit,
                true,
                &mut cur,
                &mut cur_tokens,
                &mut cur_is_overlap,
                &mut out,
                &heading_path(&stack),
                line_offset,
                max,
                overlap,
            );
            continue;
        }

        let unit = vec![Line {
            idx: i,
            text: raw.to_string(),
        }];
        i += 1;
        add_unit(
            unit,
            false,
            &mut cur,
            &mut cur_tokens,
            &mut cur_is_overlap,
            &mut out,
            &heading_path(&stack),
            line_offset,
            max,
            overlap,
        );
    }

    if !cur_is_overlap {
        flush_chunk(
            &mut cur,
            &mut out,
            &heading_path(&stack),
            line_offset,
            overlap,
        );
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn add_unit(
    mut unit: Vec<Line>,
    protect_code: bool,
    cur: &mut Vec<Line>,
    cur_tokens: &mut usize,
    cur_is_overlap: &mut bool,
    out: &mut Vec<Chunk>,
    heading: &str,
    line_offset: usize,
    max: usize,
    overlap: usize,
) {
    let unit_tokens = tokens_of(&unit);
    let mut pieces: Vec<Vec<Line>> = Vec::new();

    // Code blocks stay intact while they fit the budget; otherwise they must be
    // split, because the embedding model has a hard token limit.
    if protect_code && unit_tokens <= max {
        pieces.push(unit);
    } else if unit_tokens > max {
        let mut piece = Vec::new();
        let mut piece_tokens = 0usize;
        for line in unit.drain(..) {
            let line_tokens = estimate_tokens(&line.text) + 1;
            if line_tokens > max {
                if !piece.is_empty() {
                    pieces.push(std::mem::take(&mut piece));
                    piece_tokens = 0;
                }
                for sub in split_long_line(&line, max) {
                    pieces.push(vec![sub]);
                }
                continue;
            }
            if piece_tokens + line_tokens > max && !piece.is_empty() {
                pieces.push(std::mem::take(&mut piece));
                piece_tokens = 0;
            }
            piece.push(line);
            piece_tokens += line_tokens;
        }
        if !piece.is_empty() {
            pieces.push(piece);
        }
    } else {
        pieces.push(unit);
    }

    for piece in pieces {
        let piece_tokens = tokens_of(&piece);
        if *cur_tokens + piece_tokens > max {
            if *cur_is_overlap {
                // The overlap is already present in the previous chunk; drop it
                // rather than emitting a duplicate or overflowing the budget.
                cur.clear();
                *cur_tokens = 0;
                *cur_is_overlap = false;
            } else if !cur.is_empty() {
                let tail = flush_chunk(cur, out, heading, line_offset, overlap);
                *cur_tokens = tokens_of(&tail);
                *cur = tail;
                *cur_is_overlap = !cur.is_empty();
                if *cur_tokens + piece_tokens > max {
                    cur.clear();
                    *cur_tokens = 0;
                    *cur_is_overlap = false;
                }
            }
        }
        *cur_tokens += piece_tokens;
        cur.extend(piece);
        *cur_is_overlap = false;
    }
}

fn flush_chunk(
    cur: &mut Vec<Line>,
    out: &mut Vec<Chunk>,
    heading: &str,
    line_offset: usize,
    overlap: usize,
) -> Vec<Line> {
    if cur.is_empty() {
        return Vec::new();
    }

    // Drop blank lines at the edges so line numbers point at real content.
    let Some(first) = cur.iter().position(|l| !l.text.trim().is_empty()) else {
        cur.clear();
        return Vec::new();
    };
    let last = cur.iter().rposition(|l| !l.text.trim().is_empty()).unwrap();
    let slice = &cur[first..=last];

    let content = slice
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let content = content.trim().to_string();

    if !content.is_empty() {
        out.push(Chunk {
            heading: heading.to_string(),
            start_line: slice[0].idx + line_offset + 1,
            end_line: slice[slice.len() - 1].idx + line_offset + 1,
            token_count: estimate_tokens(&content),
            content,
        });
    }

    let mut tail = Vec::new();
    let mut tokens = 0usize;
    for line in slice.iter().rev() {
        let line_tokens = estimate_tokens(&line.text) + 1;
        if tokens + line_tokens > overlap {
            break;
        }
        tail.push(line.clone());
        tokens += line_tokens;
    }
    tail.reverse();
    cur.clear();
    tail
}

fn split_long_line(line: &Line, max: usize) -> Vec<Line> {
    let limit = max.max(1) as f64;
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut weight = 0.0f64;

    for ch in line.text.chars() {
        let char_weight = char_weight(ch);
        if weight + char_weight > limit && !buf.is_empty() {
            out.push(Line {
                idx: line.idx,
                text: std::mem::take(&mut buf),
            });
            weight = 0.0;
        }
        buf.push(ch);
        weight += char_weight;
    }
    if !buf.is_empty() {
        out.push(Line {
            idx: line.idx,
            text: buf,
        });
    }
    if out.is_empty() {
        out.push(line.clone());
    }
    out
}

fn tokens_of(lines: &[Line]) -> usize {
    lines
        .iter()
        .map(|l| estimate_tokens(&l.text) + 1)
        .sum::<usize>()
}

pub fn estimate_tokens(text: &str) -> usize {
    // CJK: ~1 token/char. ASCII words: ~0.7 token/char to stay conservative for
    // URLs, JSON and code. Punctuation behaves like a token of its own.
    text.chars().map(char_weight).sum::<f64>().ceil() as usize
}

/// Hard safety net: keep the final embedding input inside the model limit.
pub fn truncate_to_tokens(text: &str, max_tokens: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut weight = 0.0f64;
    let limit = max_tokens.max(1) as f64;
    for ch in text.chars() {
        let w = char_weight(ch);
        if weight + w > limit {
            break;
        }
        out.push(ch);
        weight += w;
    }
    out
}

fn char_weight(ch: char) -> f64 {
    if is_cjk(ch) {
        1.0
    } else if ch.is_ascii_alphanumeric() {
        0.7
    } else if ch.is_whitespace() {
        0.25
    } else {
        1.0
    }
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2FA1F
    )
}

fn heading(line: &str) -> Option<(usize, &str)> {
    if !line.starts_with('#') {
        return None;
    }
    let level = line.chars().take_while(|c| *c == '#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let rest = &line[level..];
    if !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let text = rest.trim();
    if text.is_empty() {
        return None;
    }
    Some((level, text))
}

fn heading_path(stack: &[(usize, String)]) -> String {
    stack
        .iter()
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join(" > ")
}

fn fence_marker(trimmed_start: &str) -> Option<String> {
    let ch = trimmed_start.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let count = trimmed_start.chars().take_while(|c| *c == ch).count();
    (count >= 3).then(|| ch.to_string().repeat(count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_cjk_and_ascii() {
        assert_eq!(estimate_tokens("中文"), 2);
        assert_eq!(estimate_tokens("abcd"), 3);
        assert_eq!(estimate_tokens("abcdefgh"), 6);
    }

    #[test]
    fn splits_by_heading_with_paths_and_line_numbers() {
        let body = "# A\n\nfirst\n\n## B\n\nsecond\n\n### C\n\nthird\n";
        let chunks = chunk(body, 10, 450, 60);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].heading, "A");
        assert_eq!(chunks[0].content, "first");
        assert_eq!(chunks[0].start_line, 13); // body line 2 + offset 10 + 1
        assert_eq!(chunks[1].heading, "A > B");
        assert_eq!(chunks[1].content, "second");
        assert_eq!(chunks[2].heading, "A > B > C");
        assert_eq!(chunks[2].content, "third");
    }

    #[test]
    fn keeps_small_code_fences_intact() {
        let body = "# T\n\n```rust\nlet a = 1;\nlet b = 2;\nlet c = 3;\n```\n";
        let chunks = chunk(body, 0, 80, 10);
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].content.starts_with("```rust"));
        assert!(chunks[0].content.ends_with("```"));
    }

    #[test]
    fn splits_oversized_code_fences() {
        let code = (0..30)
            .map(|i| format!("let x{i} = {i};"))
            .collect::<Vec<_>>()
            .join("\n");
        let body = format!("# T\n\n```rust\n{code}\n```\n");
        let chunks = chunk(&body, 0, 50, 10);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|c| c.token_count <= 50));
    }

    #[test]
    fn splits_long_section_with_overlap() {
        let para = "这是一段用于测试切块的中文内容".repeat(20);
        let body = format!("# T\n\n{para}\n\n{para}\n\n{para}\n");
        let chunks = chunk(&body, 0, 100, 20);
        assert!(chunks.len() >= 2);
        assert!(chunks.iter().all(|c| !c.content.is_empty()));
        assert!(chunks[0].content.contains("用于测试"));
    }

    #[test]
    fn never_exceeds_budget() {
        let para = "中文内容 abcdefghijklmnopqrstuvwxyz ".repeat(200);
        let chunks = chunk(&para, 0, 120, 30);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|c| c.token_count <= 120));
    }

    #[test]
    fn splits_single_long_line() {
        let line = "字".repeat(500);
        let chunks = chunk(&line, 0, 100, 10);
        assert!(chunks.len() >= 4);
        assert!(chunks.iter().all(|c| c.start_line == 1 && c.end_line == 1));
    }

    #[test]
    fn hash_heading_without_space_is_not_a_heading() {
        let chunks = chunk("#hashtag\ncontent\n", 0, 450, 60);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].heading, "");
        assert!(chunks[0].content.contains("#hashtag"));
    }

    #[test]
    fn heading_path_pops_on_a_sibling_level() {
        let body = "# A\n\nfirst\n\n## B\n\nsecond\n\n# C\n\nthird\n";
        let chunks = chunk(body, 0, 450, 60);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].heading, "A");
        assert_eq!(chunks[1].heading, "A > B");
        // The second level-one heading closes the first one.
        assert_eq!(chunks[2].heading, "C");
    }

    #[test]
    fn heading_path_nests_deeper_levels() {
        let body = "# A\n\n## B\n\n### C\n\n#### D\n\ntext\n";
        let chunks = chunk(body, 0, 450, 60);
        assert_eq!(chunks[0].heading, "A > B > C > D");
    }

    #[test]
    fn tilde_fences_are_protected() {
        let body = "# T\n\n~~~rust\nlet a = 1;\n~~~\n";
        let chunks = chunk(body, 0, 80, 10);
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].content.starts_with("~~~rust"));
        assert!(chunks[0].content.ends_with("~~~"));
    }

    #[test]
    fn a_hash_inside_a_code_fence_is_not_a_heading() {
        let body = "# T\n\n```\n# not a heading\n```\n\n## Real\n\ntext\n";
        let chunks = chunk(body, 0, 450, 60);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[1].heading, "T > Real");
    }

    #[test]
    fn an_unterminated_fence_swallows_the_rest() {
        let body = "# T\n\n```rust\nlet a = 1;\n";
        let chunks = chunk(body, 0, 450, 60);
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].content.contains("let a = 1;"));
    }

    #[test]
    fn truncates_to_a_token_budget() {
        let text = "中".repeat(100);
        let truncated = truncate_to_tokens(&text, 10);
        assert_eq!(truncated.chars().count(), 10);
        assert_eq!(truncate_to_tokens("abc", 0).chars().count(), 1);
        assert_eq!(truncate_to_tokens("", 10), "");
    }

    #[test]
    fn estimates_zero_tokens_for_an_empty_string() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens(" "), 1);
    }

    #[test]
    fn the_token_budget_has_a_floor() {
        // A budget below the floor is raised, so tiny budgets still produce
        // chunks instead of an infinite loop.
        let body = "内容".repeat(200);
        let chunks = chunk(&body, 0, 1, 0);
        assert!(!chunks.is_empty());
        assert!(chunks.iter().all(|c| !c.content.is_empty()));
    }

    #[test]
    fn empty_input_produces_no_chunks() {
        assert!(chunk("", 0, 450, 60).is_empty());
        assert!(chunk("\n\n\n", 0, 450, 60).is_empty());
    }

    #[test]
    fn line_numbers_account_for_the_body_offset() {
        let body = "first\n\nsecond\n";
        let chunks = chunk(body, 100, 450, 60);
        assert_eq!(chunks.len(), 1);
        // Body line 1 (1-based) plus the offset of 100.
        assert_eq!(chunks[0].start_line, 101);
        assert_eq!(chunks[0].end_line, 103);
    }

    #[test]
    fn overlapping_chunks_share_their_boundary_content() {
        let para = "这是一段用于测试重叠的中文内容".repeat(10);
        let body = format!("# T\n\n{para}\n\n{para}\n\n{para}\n");
        let chunks = chunk(&body, 0, 120, 40);
        assert!(chunks.len() >= 2);
        // The overlap means consecutive chunks are not disjoint.
        let first_end = chunks[0].end_line;
        assert!(chunks[1].start_line <= first_end);
    }

    #[test]
    fn a_chunk_never_exceeds_the_token_budget() {
        let body = "中文内容 abcdefghijklmnopqrstuvwxyz\n".repeat(100);
        let chunks = chunk(&body, 0, 100, 20);
        assert!(!chunks.is_empty());
        assert!(chunks.iter().all(|c| c.token_count <= 100));
        assert!(chunks.iter().all(|c| c.start_line <= c.end_line));
    }
}
