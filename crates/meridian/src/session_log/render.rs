//! What a turn and an item look like to a reader.

use super::{Item, Turn};
use meridian_engine::transcript::{
    Content, Role, Speaker, ToolCall, is_space, preview, squeezed, strip,
};

/// The most of a call that is on one line.
pub const LINE: usize = 200;
const RESULT: usize = 240;
/// Of a turn in which nothing was said, so many calls are named, each by so much.
const NAMED: usize = 5;
const NAME: usize = 60;

/// Of the text of a message, by its CLI, and then without needless space.
pub struct Readable(pub fn(&str) -> String);

impl Readable {
    pub fn of(&self, text: &str) -> String {
        let text = (self.0)(&text.replace("\r\n", "\n"));
        let mut short = String::with_capacity(text.len());
        let mut breaks = 0;
        for it in strip(&text).chars() {
            breaks = if it == '\n' { breaks + 1 } else { 0 };
            if breaks <= 2 {
                short.push(it);
            }
        }
        short
    }

    fn all_of<'a>(&self, items: impl Iterator<Item = &'a Item>) -> Vec<String> {
        let texts = items.map(|it| self.of(it.text()));
        texts.filter(|it| !it.is_empty()).collect()
    }
}

/// `verb target`.
pub fn call(tool: &ToolCall, limit: Option<usize>) -> String {
    let about = match limit {
        Some(limit) => preview(&tool.body, limit),
        None => squeezed(&tool.body),
    };
    match (tool.name.as_str(), about.is_empty()) {
        ("stdin", _) => "(stdin)".to_owned(),
        (name, true) => name.to_owned(),
        (name, false) => format!("{name} {about}"),
    }
}

/// The calls of a turn in which nothing was said.
pub fn calls(items: &[&Item]) -> String {
    let named = items.iter().take(NAMED).map(|it| match &it.content {
        Content::Call { tool, .. } => call(tool, Some(NAME)),
        _ => "(tool output)".to_owned(),
    });
    let mut named: Vec<_> = named.collect();
    if items.len() > NAMED {
        named.push(format!("+{} more", items.len() - NAMED));
    }
    named.join(" · ")
}

pub fn count(count: usize, one: &str) -> String {
    let more = if count == 1 { "" } else { "s" };
    format!("{count} {one}{more}")
}

/// `expand` is the command that shows all of it.
pub fn turn(turn: &Turn, readable: &Readable, expand: &str) -> String {
    let said_by = |by: Speaker| {
        let of = turn.items.iter();
        of.filter(move |it| matches!(it.content, Content::Said { by: it, .. } if it == by))
    };
    let notes = || {
        let of = turn.items.iter();
        of.filter(|it| matches!(it.content, Content::Note(_)))
    };
    let mut notes = readable.all_of(notes());
    let mut injected = readable.all_of(said_by(Speaker::Injected));
    let mut hidden = Vec::new();
    let mut names_calls = false;
    let label = match turn.role {
        Role::Setup if turn.segment > 0 => "compaction summary",
        Role::Setup => "system prompt",
        role => super::role_name(role),
    };
    let shown = match turn.role {
        Role::Setup => readable.of(turn.setup()),
        Role::User => readable.all_of(said_by(Speaker::User)).join("\n\n"),
        Role::Injected => std::mem::take(&mut injected).join("\n\n"),
        Role::Assistant => {
            let mut texts = readable.all_of(said_by(Speaker::Assistant));
            let last = texts.pop();
            let tools = turn.tools();
            match last {
                Some(last) => {
                    hidden.push((texts.len(), "earlier message"));
                    hidden.push((tools.len(), "tool call"));
                    last
                }
                None if !tools.is_empty() => {
                    names_calls = true;
                    calls(&tools)
                }
                None => std::mem::take(&mut notes).join("\n\n"),
            }
        }
    };
    hidden.push((injected.len(), "injected message"));
    hidden.push((notes.len(), "annotation"));
    let hidden = hidden.into_iter().filter(|it| it.0 > 0);
    let hidden: Vec<_> = hidden.map(|(many, one)| count(many, one)).collect();
    let mut lines = vec![format!("[{}] {label}", turn.number)];
    if !shown.is_empty() {
        lines.push(shown);
    }
    if !hidden.is_empty() {
        lines.push(format!("({}: {expand})", hidden.join(", ")));
    } else if names_calls {
        lines.push(format!("({expand})"));
    }
    lines.join("\n")
}

/// Its one line in a list of calls.
pub fn tool_line(place: &str, tool: &ToolCall, is_whole: bool) -> String {
    format!("{place} {}", call(tool, (!is_whole).then_some(LINE)))
}

/// As it is kept, with what the call was given and what came of it.
pub fn raw(place: &str, item: &Item, is_whole: bool) -> String {
    let mut lines = vec![format!("[{place} · {}]", item.role_name())];
    let text = item.text();
    if !text.is_empty() {
        lines.push(text.to_owned());
    }
    if let Content::Call { tool, .. } = &item.content
        && let Some(input) = tool.input.as_ref().filter(|_| is_whole)
    {
        lines.push(format!("[tool_input]\n{input}"));
    }
    match item.result.as_deref() {
        Some("") => lines.push("[tool_result]".to_owned()),
        Some(result) => lines.push(format!("[tool_result]\n{result}")),
        None => {}
    }
    lines.join("\n")
}

/// One of a turn's.
pub fn item(place: &str, item: &Item, readable: &Readable) -> String {
    let result = item.result.as_deref();
    match &item.content {
        Content::Call { tool, .. } => {
            let line = format!("[{place}] {}", call(tool, Some(LINE)));
            let outcome = result.and_then(|it| outcome(tool, it, readable));
            outcome.map_or(line.clone(), |it| format!("{line}\n  {it}"))
        }
        Content::Output => {
            let first = first_line(result.unwrap_or_default(), readable);
            let first = first.unwrap_or_else(|| "(no output)".to_owned());
            format!("[{place}] (tool output): {first}")
        }
        _ => said(place, item, readable),
    }
}

/// With all of the call and its result.
pub fn whole_item(place: &str, item: &Item, readable: &Readable) -> String {
    let result = item.result.as_ref().map(|it| indented(&readable.of(it)));
    match &item.content {
        Content::Call { tool, .. } => {
            let result = result.unwrap_or_else(|| "  (no result)".to_owned());
            let input = tool.input.as_ref();
            match input.filter(|it| **it != squeezed(&tool.body)) {
                Some(input) => format!(
                    "[{place}] {}\nInput:\n{}\nOutput:\n{result}",
                    call(tool, Some(LINE)),
                    indented(&input.replace("\r\n", "\n"))
                ),
                None => format!("[{place}] {}\n{result}", call(tool, None)),
            }
        }
        Content::Output => format!("[{place}] (tool output)\n{}", result.unwrap_or_default()),
        _ => said(place, item, readable),
    }
}

fn said(place: &str, item: &Item, readable: &Readable) -> String {
    let text = readable.of(item.text());
    let gap = if text.is_empty() { "" } else { "\n" };
    format!("[{place}] {}{gap}{text}", item.role_name())
}

/// As Python's `splitlines` has them, which knows more ways to end one than `str::lines`.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    let ends = |it: char| {
        let is_control = matches!(it, '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{1c}'..='\u{1e}');
        is_control || matches!(it, '\u{85}' | '\u{2028}' | '\u{2029}')
    };
    let lines = text.split_inclusive(ends);
    lines.map(move |it| it.trim_end_matches(ends))
}

fn indented(text: &str) -> String {
    if text.is_empty() {
        return "  (no output)".to_owned();
    }
    let lines = lines(text).map(|it| match it.is_empty() {
        true => String::new(),
        false => format!("  {it}"),
    });
    lines.collect::<Vec<_>>().join("\n")
}

fn first_line(text: &str, readable: &Readable) -> Option<String> {
    let text = readable.of(text);
    let line = lines(&text).find(|it| !strip(it).is_empty())?;
    Some(preview(line, RESULT))
}

/// How a call went, where its line should say so.
fn outcome(tool: &ToolCall, result: &str, readable: &Readable) -> Option<String> {
    match tool.name.as_str() {
        "bash" => {
            let result = readable.of(result);
            match exit_code(&result) {
                Some("") => None,
                Some(code) => Some(format!("(failed: exit {code})")),
                None if has_word(&result, "failed") => Some("(failed)".to_owned()),
                None => None,
            }
        }
        "task" => {
            let state = task_state(result).map(strip).filter(|it| !it.is_empty());
            let first = first_line(between_tags(result).unwrap_or(result), readable);
            match (state, first) {
                (Some(state), Some(first)) => Some(format!("({state}) {first}")),
                (Some(state), None) => Some(format!("({state})")),
                (None, first) => first.map(|it| format!("(result) {it}")),
            }
        }
        _ => None,
    }
}

/// Where these letters are, in either case.
fn places_of<'a>(text: &'a str, word: &'a str) -> impl Iterator<Item = usize> {
    let ends = text.len().saturating_sub(word.len() - 1);
    let is_there = move |at: &usize| {
        let there = &text.as_bytes()[*at..*at + word.len()];
        there.eq_ignore_ascii_case(word.as_bytes())
    };
    (0..ends).filter(is_there)
}

fn after<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let there = text.get(..word.len())?;
    there
        .eq_ignore_ascii_case(word)
        .then(|| &text[word.len()..])
}

/// The first that the output names, such as `exit 1`, `exited with code 1`, `exit_code: 1` or `[exit_code] 1`. Empty for 0.
fn exit_code(text: &str) -> Option<&str> {
    let space = |it: &str| it.starts_with(is_space);
    places_of(text, "exit").find_map(|at| {
        let rest = &text[at + "exit".len()..];
        let mut ends = Vec::new();
        for rest in [after(rest, "ed"), Some(rest)].into_iter().flatten() {
            let words = rest.trim_start_matches(is_space);
            if space(rest) {
                let with = after(words, "with").filter(|it| space(it));
                let words = with.map_or(words, |it| it.trim_start_matches(is_space));
                ends.extend(after(words, "status").or_else(|| after(words, "code")));
            }
            ends.push(rest);
        }
        if let Some(rest) = after(rest, "_code") {
            let is_in_brackets = text[..at].ends_with('[');
            ends.extend(rest.strip_prefix(']').filter(|_| is_in_brackets));
            ends.push(rest);
        }
        ends.into_iter().find_map(|rest| {
            let rest = rest.trim_start_matches(is_space);
            let rest = rest.strip_prefix([':', '=']).unwrap_or(rest);
            let rest = rest.trim_start_matches(is_space);
            let length = rest.find(|it: char| !it.is_ascii_digit());
            let digits = &rest[..length.unwrap_or(rest.len())];
            (!digits.is_empty()).then(|| digits.trim_start_matches('0'))
        })
    })
}

fn has_word(text: &str, word: &str) -> bool {
    let is_part = |it: char| it.is_alphanumeric() || it == '_';
    places_of(text, word)
        .any(|at| !text[..at].ends_with(is_part) && !text[at + word.len()..].starts_with(is_part))
}

/// Of `<task id="…" state="completed">`.
fn task_state(text: &str) -> Option<&str> {
    places_of(text, "<task").find_map(|at| {
        let tag = &text[at + "<task".len()..];
        let tag = &tag[..tag.find('>').unwrap_or(tag.len())];
        if tag.starts_with(|it: char| it.is_alphanumeric() || it == '_') {
            return None;
        }
        let states = places_of(tag, "state=").collect::<Vec<_>>();
        states.into_iter().rev().find_map(|at| {
            let value = tag[at + "state=".len()..].strip_prefix(['"', '\''])?;
            let state = &value[..value.find(['"', '\''])?];
            (!state.is_empty()).then_some(state)
        })
    })
}

fn between_tags(text: &str) -> Option<&str> {
    let start = places_of(text, "<task_result>").next()? + "<task_result>".len();
    let end = places_of(&text[start..], "</task_result>").next()?;
    Some(&text[start..start + end])
}
