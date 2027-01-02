//! What a search across conversations finds: **words, and from three letters on beginnings of words**. Several have to stand side by side,
//! and whatever is between them counts for nothing, so `a-b` finds `a_b`.
//!
//! The index is only asked which blocks may have it. What is a hit is decided here, in the text of one item. So what the index is given
//! has to find every text that [`Query::find`] finds, and may find more.

use std::collections::VecDeque;
use std::ops::Range;

/// A last word of fewer letters is a whole word.
const BEGINNING: usize = 3;

pub struct Query {
    words: Vec<String>,
    may_go_on: bool,
}

impl Query {
    /// `None` of signs alone.
    pub fn read(text: &str) -> Option<Self> {
        let words: Vec<_> = words(text).map(|it| text[it].to_lowercase()).collect();
        let may_go_on = words.last()?.chars().count() >= BEGINNING;
        Some(Self { words, may_go_on })
    }

    /// As SQLite's FTS5 is asked for it.
    pub fn for_index(&self) -> String {
        let star = if self.may_go_on { " *" } else { "" };
        format!("\"{}\"{star}", self.words.join(" "))
    }

    /// The first place in this text, of an item alone: a phrase never goes on in the next one.
    pub fn find(&self, text: &str) -> Option<Range<usize>> {
        let (last, before) = self.words.split_last()?;
        let mut seen: VecDeque<Range<usize>> = VecDeque::with_capacity(before.len() + 1);
        for it in words(text) {
            let word = &text[it.clone()];
            let length = match self.may_go_on {
                true => beginning(word, last),
                false => is_same(word, last).then_some(word.len()),
            };
            if let Some(length) = length
                && seen.len() == before.len()
                && seen
                    .iter()
                    .zip(before)
                    .all(|(at, wanted)| is_same(&text[at.clone()], wanted))
            {
                let start = seen.front().map_or(it.start, |it| it.start);
                return Some(start..it.start + length);
            }
            seen.push_back(it);
            if seen.len() > before.len() {
                seen.pop_front();
            }
        }
        None
    }
}

/// The words of a text as the index is given them.
pub fn for_index(text: &str, into: &mut String) {
    for it in words(text) {
        let word = &text[it];
        match word.is_ascii() {
            true => into.extend(word.bytes().map(|it| it.to_ascii_lowercase() as char)),
            false => *into += &word.to_lowercase(),
        }
        into.push(' ');
    }
}

fn words(text: &str) -> impl Iterator<Item = Range<usize>> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let rest = &text[at..];
        let start = at + rest.find(char::is_alphanumeric)?;
        let rest = &text[start..];
        let length = rest.find(|it: char| !it.is_alphanumeric());
        at = start + length.unwrap_or(rest.len());
        Some(start..at)
    })
}

fn is_same(word: &str, lower: &str) -> bool {
    match word.is_ascii() {
        true => word.eq_ignore_ascii_case(lower),
        false => word.to_lowercase() == lower,
    }
}

/// Byte range in `text` whose `to_lowercase()` spans `lower`.
pub fn lowercase_span(text: &str, lower: Range<usize>) -> Option<Range<usize>> {
    if text.is_ascii() {
        return Some(lower);
    }
    // Lower case may be longer or shorter.
    let mut length = 0;
    let mut first = None;
    for (at, it) in text.char_indices() {
        if length >= lower.end {
            return Some(first?..at);
        }
        let next = length + it.to_lowercase().map(char::len_utf8).sum::<usize>();
        if first.is_none() && next > lower.start {
            first = Some(at);
        }
        length = next;
    }
    Some(first?..text.len())
}

/// How much of the word it is, if the word begins so.
fn beginning(word: &str, lower: &str) -> Option<usize> {
    if word.is_ascii() {
        let start = word.as_bytes().get(..lower.len())?;
        return start
            .eq_ignore_ascii_case(lower.as_bytes())
            .then_some(lower.len());
    }
    if !word.to_lowercase().starts_with(lower) {
        return None;
    }
    Some(lowercase_span(word, 0..lower.len())?.end)
}
