//! The system prompt as rules, the files that Antigravity sends with every request and never summarizes.

use std::path::{Path, PathBuf};

/// It cuts a file after 24,000 bytes, the heading included.
const FILE: usize = 23_500;
/// How much of what doesn't fit is there all the same: the end, where the host says where the agent works. All rules
/// together may have about 60,000 bytes. After that it only names files, the person's own before ours.
const END: usize = 4_000;

const HEADING: &str = "---\ntrigger: always_on\n---\n";

/// What the agent reads beyond the rules.
const WHOLE: &str = "whole.md";

/// How the agent gets what doesn't fit.
pub(super) enum Rest<'a> {
    /// In a file of this directory, by its whole path.
    In(&'a Path),
    /// It can read no file that we could lay.
    Lost,
}

pub(super) struct Rules {
    /// Each by its path in the conversation's own directory, or by a whole one.
    pub files: Vec<(PathBuf, String)>,
    /// How many lines the agent never gets.
    pub lost: usize,
}

pub(super) fn rules(prompt: &str, rest: &Rest) -> Rules {
    let mut files = Vec::new();
    let mut lost = 0;
    let (first, after) = cut(prompt, FILE);
    let mut rules = vec![first.to_owned()];
    let (left_out, end) = cut(after, after.len().saturating_sub(END));
    if !left_out.is_empty() {
        let from = first.lines().count() + 1;
        let to = from + left_out.lines().count() - 1;
        let where_to = match rest {
            Rest::In(directory) => {
                let path = directory.join(WHOLE);
                let text = format!(
                    "are only in {}. Read them there before you begin, and again whenever you no longer have them.",
                    path.display()
                );
                files.push((path, prompt.into()));
                text
            }
            Rest::Lost => {
                lost = to + 1 - from;
                "didn't fit and are left out. You can't read them anywhere. If your task seems to need them, say so.".into()
            }
        };
        rules.push(format!(
            "[Lines {from} to {to} of these instructions {where_to}]\n\n{end}"
        ));
    } else if !after.is_empty() {
        rules.push(after.to_owned());
    }
    for (at, rule) in rules.iter().enumerate() {
        let path = Path::new(".agents/rules").join(format!("{}.md", at + 1));
        files.push((path, format!("{HEADING}{rule}")));
    }
    Rules { files, lost }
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
