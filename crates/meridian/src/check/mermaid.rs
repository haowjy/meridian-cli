//! Looks for the mistakes in a Mermaid diagram that show without its grammar.

use super::Severity;
use Severity::{Error, Warning};

pub struct Problem {
    pub severity: Severity,
    /// From 1, or 0 for all of it.
    pub line: usize,
    pub message: String,
}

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
const FLOWCHARTS: &[&str] = &["flowchart", "flowchart-elk", "graph"];
/// What begins a line of these goes on until an `end`.
const OPENERS: &[&str] = &["alt", "if", "loop", "opt", "par", "rect", "subgraph"];

const BARE_END: &str = "bare-end";
const OX_EDGE: &str = "ox-edge";
const FILL_NO_COLOR: &str = "fill-no-color";

pub fn check(text: &str) -> Vec<Problem> {
    let body = Body::read(text);
    if let Some(message) = mistake(&body) {
        return vec![Problem {
            severity: Error,
            line: 0,
            message,
        }];
    }
    let is_flowchart = FLOWCHARTS.contains(&&*body.kind().to_lowercase());
    let mut found = Vec::new();
    for (line, text) in body.lines {
        let mut warn = |rule: &'static str, message: String| found.push((line, rule, message));
        let bare = without_quotes(text);
        if is_flowchart && text != "end" && words(&bare).any(|it| it == "end") {
            let message =
                "a lowercase `end` in a flowchart may break the parser; use `End` or `[\"end\"]`";
            warn(BARE_END, message.to_owned());
        }
        if is_flowchart {
            for edge in ox_edges(text) {
                let message = format!(
                    "`{edge}` may be read as an edge that ends in a circle or cross; put a space after `---` if a node is meant"
                );
                warn(OX_EDGE, message);
            }
        }
        if let Some(node) = filled_without_color(&bare) {
            let message = format!(
                "`style {node}` has `fill:` without `color:`, so its text may be unreadable in a light or dark theme"
            );
            warn(FILL_NO_COLOR, message);
        }
    }
    found.retain(|(line, rule, _)| !is_allowed(text, *line, rule));
    let found = found.into_iter().map(|(line, rule, message)| Problem {
        severity: Warning,
        line,
        message: format!("{message} ({rule})"),
    });
    found.collect()
}

/// A diagram without its frontmatter, comments, directives and empty lines.
struct Body<'a> {
    lines: Vec<(usize, &'a str)>,
    /// A `%%{` has no `}%%`.
    is_open: bool,
}

impl<'a> Body<'a> {
    fn read(text: &'a str) -> Self {
        let lines = (1..).zip(text.lines().map(str::trim));
        let mut all: Vec<_> = lines.filter(|it| !it.1.is_empty()).collect();
        if all.first().is_some_and(|it| it.1 == "---") {
            let end = all.iter().skip(1).position(|it| it.1 == "---");
            all.drain(..end.map_or(0, |it| it + 2));
        }
        let mut is_open = false;
        all.retain(|(_, line)| {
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

    /// The word that it begins with.
    fn kind(&self) -> &'a str {
        let first = self.lines.first().map_or("", |it| it.1);
        let word = first.split_whitespace().next().unwrap_or_default();
        word.trim_end_matches([':', ';'])
    }
}

fn mistake(body: &Body) -> Option<String> {
    if body.is_open {
        return Some("a `%%{` directive isn't closed with `}%%`".to_owned());
    }
    let kind = body.kind();
    if body.lines.is_empty() {
        return Some("it doesn't say which type of diagram it is".to_owned());
    }
    if !TYPES.contains(&&*kind.to_lowercase()) {
        return Some(format!("unrecognized diagram type: {kind}"));
    }
    let mut open = 0_usize;
    for (_, line) in &body.lines {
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

/// `%% mermaid-check-ignore [<rule>]` is for all of the diagram, and `%% mermaid-check-ignore-next-line [<rule>]` for one line.
fn is_allowed(text: &str, line: usize, rule: &str) -> bool {
    (1..).zip(text.lines()).any(|(at, text)| {
        let comment = text.trim().strip_prefix("%%").unwrap_or_default();
        let mut words = comment.split_whitespace();
        let counts = match words.next() {
            Some("mermaid-check-ignore") => true,
            Some("mermaid-check-ignore-next-line") => at + 1 == line,
            _ => false,
        };
        counts && words.next().is_none_or(|it| it == rule)
    })
}

fn without_quotes(line: &str) -> String {
    let mut out = String::new();
    let mut left = line;
    while let Some(at) = left.find(['"', '\'']) {
        let (before, quoted) = left.split_at(at);
        out += before;
        left = match quoted[1..].find(&quoted[..1]) {
            Some(end) => &quoted[end + 2..],
            None => {
                out += &quoted[..1];
                &quoted[1..]
            }
        };
    }
    out + left
}

fn words(line: &str) -> impl Iterator<Item = &str> {
    line.split(|it: char| !it.is_alphanumeric() && it != '_')
}

/// Each `---oab` or `---xab`, up to the next space.
fn ox_edges(line: &str) -> impl Iterator<Item = &str> {
    let all = line.char_indices().map(|(at, _)| &line[at..]);
    let edges = all.filter(|it| {
        matches!(
            it.as_bytes(),
            [b'-', b'-', b'-', b'o' | b'x', b'a'..=b'z', ..]
        )
    });
    edges.filter_map(|it| it.split_whitespace().next())
}

/// The node of a `style` line that sets the one and not the other.
fn filled_without_color(line: &str) -> Option<&str> {
    let mut words = line.split_whitespace();
    let node = words.next().filter(|it| *it == "style").and(words.next())?;
    let is_set = |name: &str| {
        let settings = words.clone().flat_map(|it| it.split([',', ';']));
        settings.map(str::trim).any(|it| it.starts_with(name))
    };
    (is_set("fill:") && !is_set("color:")).then_some(node)
}
