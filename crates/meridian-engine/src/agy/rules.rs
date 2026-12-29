//! The system prompt as rules, the files that Antigravity sends with every request and never summarizes.

use crate::own_files::OwnFiles;
use std::path::Path;

/// It cuts a file after 24,000 bytes, the heading included.
const FILE: usize = 23_500;
/// How much of what doesn't fit is there all the same: the end, where the host says where the agent works. All rules
/// together may have about 60,000 bytes. After that it only names files, the person's own before ours.
const END: usize = 4_000;

const HEADING: &str = "---\ntrigger: always_on\n---\n";

/// Without a prompt nothing is there. A conversation remembers the directory that it began with, so an old prompt
/// would count again.
pub(super) fn own_files(directory: &Path, prompt: Option<&str>) -> OwnFiles {
    let mut own = OwnFiles {
        directory: directory.to_owned(),
        files: Vec::new(),
    };
    let Some(prompt) = prompt else {
        return own;
    };
    let (first, rest) = cut(prompt, FILE);
    let mut rules = vec![first.to_owned()];
    if rest.len() > END {
        let whole = "whole.md";
        own.files.push((whole.into(), prompt.into()));
        let (left_out, end) = cut(rest, rest.len() - END);
        let from = first.lines().count() + 1;
        let to = from + left_out.lines().count() - 1;
        let path = directory.join(whole);
        rules.push(format!(
            "[Lines {from} to {to} of these instructions are only in {}. Read them there before you begin, and again \
             whenever you no longer have them.]\n\n{end}",
            path.display()
        ));
    } else if !rest.is_empty() {
        rules.push(rest.to_owned());
    }
    for (at, rule) in rules.iter().enumerate() {
        let path = Path::new(".agents/rules").join(format!("{}.md", at + 1));
        own.files.push((path, format!("{HEADING}{rule}")));
    }
    own
}

/// After the last line that ends within `limit` bytes, or in a longer line.
fn cut(text: &str, limit: usize) -> (&str, &str) {
    if text.len() <= limit {
        return (text, "");
    }
    let limit = text.floor_char_boundary(limit);
    let line = text[..limit].rfind('\n').map(|at| at + 1);
    text.split_at(line.unwrap_or(limit))
}
