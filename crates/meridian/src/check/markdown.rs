//! What a Markdown page has that can be wrong, and on which line.

use pulldown_cmark::{CodeBlockKind, Event, LinkType, Options, Parser, Tag, TextMergeWithOffset};
use std::ops::Range;

pub struct Page {
    pub links: Vec<PageLink>,
    pub blocks: Vec<Block>,
}

pub struct PageLink {
    /// As it is written.
    pub target: String,
    pub line: usize,
    /// `[[target]]`, which Markdown itself doesn't know.
    pub is_wiki: bool,
}

/// Of code, between fences.
pub struct Block {
    /// With those of its fences.
    pub lines: Range<usize>,
    pub is_mermaid: bool,
    /// Without what it is indented or quoted by.
    pub text: String,
}

impl Page {
    pub fn read(text: &str) -> Self {
        let mut page = Self {
            links: Vec::new(),
            blocks: Vec::new(),
        };
        let starts: Vec<_> = text.match_indices('\n').map(|it| it.0 + 1).collect();
        let body = after_frontmatter(text);
        let line_of = |at: usize| starts.partition_point(|it| *it <= body + at) + 1;
        let events = Parser::new_ext(&text[body..], Options::empty()).into_offset_iter();
        let mut in_code = false;
        for (event, range) in TextMergeWithOffset::new(events) {
            match event {
                Event::Start(Tag::CodeBlock(kind)) => {
                    in_code = true;
                    if let CodeBlockKind::Fenced(info) = kind {
                        let language = info.split_whitespace().next().unwrap_or_default();
                        page.blocks.push(Block {
                            lines: line_of(range.start)..line_of(range.end - 1) + 1,
                            is_mermaid: language.eq_ignore_ascii_case("mermaid"),
                            text: String::new(),
                        });
                    }
                }
                Event::End(pulldown_cmark::TagEnd::CodeBlock) => in_code = false,
                Event::Text(text) if in_code => {
                    if let Some(block) = page.blocks.last_mut() {
                        block.text += &text;
                    }
                }
                Event::Text(text) => {
                    let line = line_of(range.start);
                    page.links.extend(wikilinks(&text).map(|target| PageLink {
                        target: target.to_owned(),
                        line,
                        is_wiki: true,
                    }));
                }
                // A URL between angle brackets never leads to a file.
                Event::Start(Tag::Link {
                    link_type: LinkType::Autolink | LinkType::Email,
                    ..
                }) => {}
                Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                    page.links.push(PageLink {
                        target: dest_url.into_string(),
                        line: line_of(range.start),
                        is_wiki: false,
                    });
                }
                _ => {}
            }
        }
        page
    }
}

/// Where the page itself begins, behind settings between two lines of `---`.
fn after_frontmatter(text: &str) -> usize {
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next().filter(|it| it.trim() == "---") else {
        return 0;
    };
    let mut at = first.len();
    for line in lines {
        at += line.len();
        if line.trim() == "---" {
            return at;
        }
    }
    0
}

/// The targets of `[[target]]`, `[[target#heading]]` and `[[target|text]]`.
fn wikilinks(text: &str) -> impl Iterator<Item = &str> {
    let after = text.split("[[").skip(1);
    after.filter_map(|it| {
        let (link, _) = it.split_once("]]")?;
        let target = link.split(['#', '|']).next()?.trim();
        (!target.is_empty() && !link.contains(']')).then_some(target)
    })
}
