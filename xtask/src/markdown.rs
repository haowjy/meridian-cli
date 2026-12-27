//! The prose of a Markdown page, apart from its code and comments.

/// Blanks a range, leaving every line, and every byte after it, where it was.
pub fn blank(text: &str, ranges: impl IntoIterator<Item = (usize, usize)>) -> String {
    let mut out = String::with_capacity(text.len());
    for (start, end) in ranges {
        out.push_str(&text[out.len()..start]);
        out.extend(
            text[start..end]
                .bytes()
                .map(|it| if it == b'\n' { '\n' } else { ' ' }),
        );
    }
    out.push_str(&text[out.len()..]);
    out
}

/// Each `` `code` `` on one line, as where it starts, where it ends and what it holds.
pub fn code_spans(text: &str) -> Vec<(usize, usize, &str)> {
    let mut spans = Vec::new();
    let mut at = 0;
    let run_at = |at: usize| text[at..].bytes().take_while(|it| *it == b'`').count();
    while let Some(start) = text[at..].find('`').map(|it| at + it) {
        let ticks = run_at(start);
        let inside = start + ticks;
        at = inside;
        if text[..start].ends_with('\\') {
            continue;
        }
        let line_end = text[inside..]
            .find('\n')
            .map_or(text.len(), |it| inside + it);
        let mut close = inside;
        while let Some(found) = text[close..line_end].find('`').map(|it| close + it) {
            let length = run_at(found);
            close = found + length;
            if length == ticks {
                spans.push((start, close, &text[inside..found]));
                at = close;
                break;
            }
        }
    }
    spans
}

/// A line's fence, and what follows it.
fn fence_in(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start_matches(|it: char| it.is_whitespace() || it == '>');
    let mark = line.chars().next().filter(|it| matches!(it, '`' | '~'))?;
    let rest = line.trim_start_matches(mark);
    let fence = &line[..line.len() - rest.len()];
    (fence.len() >= 3).then_some((fence, rest))
}

/// The page without fenced code and comments, each line where it was.
pub fn prose(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut open: Option<&str> = None;
    let mut lines = Vec::new();
    for line in text.split('\n') {
        let fence = fence_in(line);
        match (open, fence) {
            (None, Some((fence, info))) if !(fence.starts_with('`') && info.contains('`')) => {
                open = Some(fence);
            }
            (None, _) => {
                lines.push(line);
                continue;
            }
            (Some(opened), Some((fence, rest)))
                if fence.starts_with(opened) && rest.trim().is_empty() =>
            {
                open = None;
            }
            _ => {}
        }
        lines.push("");
    }
    let text = lines.join("\n");
    // Inline code spans can mention `<!--` without opening an HTML comment.
    let masked = blank(
        &text,
        code_spans(&text)
            .iter()
            .map(|(start, end, _)| (*start, *end)),
    );

    let mut comments = Vec::new();
    let mut at = 0;
    while let Some(start) = masked[at..].find("<!--").map(|it| at + it) {
        let Some(length) = text[start + 4..].find("-->") else {
            break;
        };
        at = start + 4 + length + 3;
        comments.push((start, at));
    }
    blank(&text, comments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_code_comment_opener_does_not_swallow_following_sections() {
        let page =
            "## Why\nIgnores `<!--` in inline code.\n\n## Examples\n<!-- `note` -->\nNone.\n";
        let out = prose(page);
        assert!(out.contains("Ignores `<!--` in inline code."), "{out:?}");
        assert!(out.contains("## Examples"), "{out:?}");
        assert!(!out.contains("note"), "{out:?}");
        assert!(out.contains("None."), "{out:?}");
    }
}
