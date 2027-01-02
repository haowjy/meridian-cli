//! What a Markdown page has that can be wrong, and on which line.

use pulldown_cmark::{CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};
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
        let events =
            Parser::new_ext(&text[body..], Options::ENABLE_WIKILINKS).into_offset_iter();
        let mut open: Option<Block> = None;
        for (event, range) in events {
            match event {
                Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                    let language = info.split_whitespace().next().unwrap_or_default();
                    open = Some(Block {
                        lines: line_of(range.start)..line_of(range.end - 1) + 1,
                        is_mermaid: language.eq_ignore_ascii_case("mermaid"),
                        text: String::new(),
                    });
                }
                Event::End(TagEnd::CodeBlock) => {
                    if let Some(block) = open.take() {
                        page.blocks.push(block);
                    }
                }
                Event::Text(text) => {
                    if let Some(block) = &mut open {
                        block.text += &text;
                    }
                }
                // A URL between angle brackets never leads to a file.
                Event::Start(Tag::Link {
                    link_type: LinkType::Autolink | LinkType::Email,
                    ..
                }) => {}
                Event::Start(
                    Tag::Link {
                        link_type,
                        dest_url,
                        ..
                    }
                    | Tag::Image {
                        link_type,
                        dest_url,
                        ..
                    },
                ) => {
                    page.links.push(PageLink {
                        target: dest_url.into_string(),
                        line: line_of(range.start),
                        is_wiki: matches!(link_type, LinkType::WikiLink { .. }),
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
