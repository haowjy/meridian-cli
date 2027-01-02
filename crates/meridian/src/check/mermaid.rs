//! Looks for the mistakes in a Mermaid diagram that show without its grammar.

/// What a diagram may begin with, in lower case.
const TYPES: &[&str] = &[
    "architecture",
    "architecture-beta",
    "block",
    "block-beta",
    "c4component",
    "c4container",
    "c4context",
    "c4deployment",
    "c4dynamic",
    "classdiagram",
    "classdiagram-v2",
    "erdiagram",
    "flowchart",
    "flowchart-elk",
    "gantt",
    "gitgraph",
    "graph",
    "journey",
    "kanban",
    "mindmap",
    "packet",
    "packet-beta",
    "pie",
    "quadrantchart",
    "radar-beta",
    "requirementdiagram",
    "sankey",
    "sankey-beta",
    "sequencediagram",
    "statediagram",
    "statediagram-v2",
    "timeline",
    "treemap",
    "treemap-beta",
    "xychart",
    "xychart-beta",
    "zenuml",
];
/// What begins a line of these goes on until an `end`.
const OPENERS: &[&str] = &["alt", "if", "loop", "opt", "par", "rect", "subgraph"];

pub fn check(text: &str) -> Option<String> {
    let body = Body::read(text);
    if body.is_open {
        return Some("a `%%{` directive isn't closed with `}%%`".to_owned());
    }
    let Some(first) = body.lines.first() else {
        return Some("it doesn't say which type of diagram it is".to_owned());
    };
    let kind = first
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .trim_end_matches([':', ';']);
    if !TYPES.contains(&&*kind.to_lowercase()) {
        return Some(format!("unrecognized diagram type: {kind}"));
    }
    let mut open = 0_usize;
    for line in &body.lines {
        let first = line.split_whitespace().next().unwrap_or_default();
        let first = first.to_lowercase();
        if OPENERS.contains(&&*first) {
            open += 1;
        } else if first == "end" {
            open = open.saturating_sub(1);
        }
    }
    (open > 0).then(|| format!("a block isn't closed: {open} `end` missing"))
}

/// A diagram without its frontmatter, comments, directives and empty lines.
struct Body<'a> {
    lines: Vec<&'a str>,
    /// A `%%{` has no `}%%`.
    is_open: bool,
}

impl<'a> Body<'a> {
    fn read(text: &'a str) -> Self {
        let mut all: Vec<_> = text
            .lines()
            .map(str::trim)
            .filter(|it| !it.is_empty())
            .collect();
        if all.first().is_some_and(|it| *it == "---") {
            let end = all.iter().skip(1).position(|it| *it == "---");
            all.drain(..end.map_or(0, |it| it + 2));
        }
        let mut is_open = false;
        all.retain(|line| {
            let is_directive = is_open || line.starts_with("%%{");
            if is_directive {
                is_open = !line.ends_with("}%%");
            }
            !is_directive && !line.starts_with("%%")
        });
        Self {
            lines: all,
            is_open,
        }
    }
}
