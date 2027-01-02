//! What `session log` shows of a conversation: a page of its turns, the items of one, one item, or its tool calls.
//!
//! Numbers, pages and the fields of the JSON are those of Python's `session log`: people cite the numbers and programs read the JSON.

pub mod page;
mod render;

use crate::client::program;
use meridian::transcripts::Transcript;
use meridian_engine::transcript::{Content, Role, Speaker, Step, ToolCall, preview, strip};
use page::{Bounds, Page, Place, USUAL, Window, name, select};
use render::{LINE, Readable};
use serde_json::{Value, json};
use std::io;
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Turns,
    /// The person's own.
    User,
    Tools,
    /// The items of a turn.
    Turn(usize),
    Item(usize, usize),
}

/// What somebody asked to see.
pub struct Asked {
    /// As they named it, for the commands that show more of it. A file's comes after `--file`.
    pub name: String,
    pub is_file: bool,
    pub view: View,
    pub window: Window,
    pub is_raw: bool,
    /// With no limit on the size of a page or of a line.
    pub is_whole: bool,
}

/// What Meridian itself knows of the thread whose conversation it is.
#[derive(Default)]
pub struct Known {
    /// Why nothing is known: it is a file that somebody named, or a session that Meridian didn't start.
    pub label: Option<&'static str>,
    pub agent: Option<String>,
    pub status: Option<String>,
    pub report_command: Option<String>,
}

struct Item {
    content: Content,
    /// As much of it as this view shows ([`Turns`]).
    result: Option<String>,
}

struct Turn {
    number: usize,
    segment: usize,
    role: Role,
    items: Vec<Item>,
    /// The messages of the segment that it is made of. 0 where it is of none.
    first_message: usize,
    last_message: usize,
}

impl Known {
    /// Of one that Meridian knows nothing of.
    pub fn labelled(label: &'static str) -> Self {
        Self {
            label: Some(label),
            ..Self::default()
        }
    }
}

impl Item {
    /// Not the result of a call.
    fn text(&self) -> &str {
        match &self.content {
            Content::Setup(text) | Content::Said { text, .. } | Content::Note(text) => text,
            Content::Call { marker, .. } => marker,
            Content::Output => "",
        }
    }

    fn role_name(&self) -> &'static str {
        match &self.content {
            Content::Setup(_) => "system",
            Content::Said { by, .. } => match by {
                Speaker::User => "user",
                Speaker::Injected => "injected",
                Speaker::Assistant | Speaker::Unseen => "assistant",
            },
            Content::Call { .. } | Content::Output => "tool",
            Content::Note(_) => "annotation",
        }
    }

    fn tool(&self) -> Option<&ToolCall> {
        match &self.content {
            Content::Call { tool, .. } => Some(tool),
            _ => None,
        }
    }

    fn json(&self, place: Place, clips: bool, has_input: bool, has_result: bool) -> Value {
        let tool = self.tool();
        json!({
            "number": name(place),
            "role": self.role_name(),
            "content": self.text(),
            "tool_call": tool.map(|it| match clips {
                true => [it.name.clone(), preview(&it.body, LINE)],
                false => [it.name.clone(), it.body.clone()],
            }),
            "tool_input": tool.and_then(|it| it.input.as_ref()).filter(|_| has_input),
            "tool_result": self.result.as_ref().filter(|_| has_result),
        })
    }
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::Setup => "system",
        Role::User => "user",
        Role::Injected => "injected",
        Role::Assistant => "assistant",
    }
}

impl Turn {
    /// The instructions or the summary, or that there is none.
    fn setup(&self) -> &str {
        match self.items.first().map(|it| &it.content) {
            Some(Content::Setup(text)) => text,
            _ if self.segment == 0 => "[prologue slot reserved: no extractable system prompt]",
            _ => "[compaction handoff slot reserved: no extractable handoff]",
        }
    }

    fn tools(&self) -> Vec<&Item> {
        let tools = self.items.iter();
        let is_one = |it: &&Item| matches!(it.content, Content::Call { .. } | Content::Output);
        tools.filter(is_one).collect()
    }

    /// The items that stand for it on a page of turns, in either form: the last thing that its agent said, or all that somebody else did.
    /// None where there are only calls.
    fn shown(&self, says_something: impl Fn(usize) -> bool) -> Vec<usize> {
        let by = |role| (0..self.items.len()).filter(move |at| self.items[*at].role_name() == role);
        let by = |role| by(role).filter(|at| says_something(*at));
        match self.role {
            Role::Setup => by("system").collect(),
            Role::User => by("user").collect(),
            Role::Injected => by("injected").collect(),
            Role::Assistant => match by("assistant").next_back() {
                Some(last) => vec![last],
                None if self.tools().is_empty() => by("annotation").collect(),
                None => Vec::new(),
            },
        }
    }

    fn json(&self, content: &str, items: Vec<Value>) -> Value {
        json!({
            "index": self.number,
            "segment": self.segment,
            "segment_start_message": self.first_message,
            "segment_end_message": self.last_message,
            "role": role_name(self.role),
            "kind": if self.role == Role::Setup { "setup" } else { "interaction" },
            "content": content,
            "items": items,
        })
    }

    fn summary_json(&self) -> Value {
        let shown = self.shown(|at| !strip(self.items[at].text()).is_empty());
        let shown = shown.iter().map(|at| (*at, &self.items[*at]));
        let texts: Vec<_> = shown.clone().map(|(_, it)| it.text()).collect();
        let content = match self.role {
            Role::Setup => self.setup().to_owned(),
            _ if texts.is_empty() => render::calls(&self.tools()),
            _ => texts.join("\n\n"),
        };
        let items = shown.map(|(at, it)| it.json((self.number, at + 1), true, false, false));
        self.json(&content, items.collect())
    }
}

/// A conversation as far as this view of it needs. **What tools were given and gave back can be hundreds of megabytes**, so nothing of it is
/// kept but what is shown, also while the turn that was asked for hasn't come yet.
struct Turns {
    all: Vec<Turn>,
    view: View,
    is_raw: bool,
    readable: Readable,
}

impl Turns {
    /// Whether this is what was asked for, as far as is known by now. In place of one that comes after the last, that one is shown, and in place
    /// of an empty turn 0 the next.
    fn is_wanted(&self, turn: usize, item: usize) -> bool {
        let (wanted, wanted_item) = match self.view {
            View::Turn(turn) => (turn, None),
            View::Item(turn, item) => (turn, Some(item.max(1))),
            _ => return false,
        };
        let is_last = turn + 1 == self.all.len();
        let is_turn = turn == wanted
            || is_last && turn < wanted
            || turn == 1 && wanted == 0 && self.all[0].items.is_empty();
        let is_last = item == self.all[turn].items.len();
        is_turn && wanted_item.is_none_or(|it| item == it || is_last && item < it)
    }

    /// Let go of these if they aren't what was asked for.
    fn forget_unwanted(&mut self, turn: usize, items: Range<usize>) {
        for item in items {
            if !self.is_wanted(turn, item) {
                let item = &mut self.all[turn].items[item - 1];
                item.result = None;
                if let Content::Call { tool, .. } = &mut item.content {
                    tool.input = None;
                }
            }
        }
    }

    fn forget_unwanted_turn(&mut self, turn: usize) {
        self.forget_unwanted(turn, 1..self.all[turn].items.len() + 1);
    }

    fn shows_one_item(&self) -> bool {
        matches!(self.view, View::Item(..))
    }

    fn take(&mut self, step: Step) {
        match step {
            Step::Turn {
                number,
                segment,
                role,
            } => {
                self.all.push(Turn {
                    number,
                    segment,
                    role,
                    items: Vec::new(),
                    first_message: 0,
                    last_message: 0,
                });
                if let Some(before) = number.checked_sub(1) {
                    self.forget_unwanted_turn(before);
                }
            }
            Step::Item {
                turn: number,
                item,
                message,
                mut content,
            } => {
                if let Content::Call { tool, .. } = &mut content
                    && !self.shows_one_item()
                {
                    tool.input = None;
                }
                let turn = &mut self.all[number];
                if turn.first_message == 0 {
                    turn.first_message = message;
                }
                turn.last_message = turn.last_message.max(message);
                turn.items.push(Item {
                    content,
                    result: None,
                });
                self.forget_unwanted(number, item.saturating_sub(1).max(1)..item + 1);
                // What it says is known only now.
                if number == 0 && self.all.len() > 1 {
                    self.forget_unwanted_turn(1);
                }
            }
            Step::Result {
                turn: number,
                item,
                message,
                text,
            } => {
                let is_wanted = self.is_wanted(number, item);
                let is_whole = self.is_raw || self.shows_one_item();
                let turn = &mut self.all[number];
                turn.last_message = turn.last_message.max(message);
                let item = &mut turn.items[item - 1];
                item.result = match (is_wanted, is_whole) {
                    (false, _) => None,
                    (true, true) => Some(text),
                    (true, false) => render::outcome(&item.content, &text, &self.readable),
                };
            }
        }
    }
}

/// Read it, and say what was asked for, as text or as JSON.
pub fn show(
    transcript: Transcript,
    asked: &Asked,
    known: Known,
    as_json: bool,
) -> io::Result<String> {
    let mut turns = Turns {
        all: Vec::new(),
        view: asked.view,
        is_raw: asked.is_raw,
        readable: Readable(transcript.readable()),
    };
    let source = match asked.is_file {
        true => "file".to_owned(),
        false => format!("{} transcript", transcript.cli.name()),
    };
    let id = transcript.id.clone();
    let missing = transcript.read(&mut |step| turns.take(step))?;
    let log = Log {
        turns: turns.all,
        readable: turns.readable,
        source,
        id,
        hints: missing.hints(),
        asked,
        known,
        as_json,
    };
    let shown = match asked.view {
        View::Turns | View::User => log.turns(),
        View::Tools => log.tools(),
        View::Turn(turn) => log.items(turn),
        View::Item(turn, item) => log.item(turn, item),
    };
    Ok(log.written(shown))
}

struct Log<'a> {
    turns: Vec<Turn>,
    readable: Readable,
    source: String,
    id: String,
    hints: Vec<String>,
    asked: &'a Asked,
    known: Known,
    as_json: bool,
}

/// What is on a page, in the form that was asked for.
enum Body {
    Text(Vec<String>),
    Json(Vec<Value>),
}

/// A page, before it is put together.
struct Shown {
    /// The title and what is right below it.
    head: Vec<String>,
    body: Body,
    foot: Option<String>,
    showing: String,
    focus: Option<usize>,
    earlier: Option<String>,
    later: Option<String>,
    /// The page has its limit.
    is_limited: bool,
}

/// Renders each unit once, though the size of a page is asked for before its text. The size is that of the text in both forms, so a page has
/// the same turns in both.
struct Rendered<F> {
    texts: Vec<Option<String>>,
    render: F,
    /// The bytes between two units.
    gap: usize,
    is_limited: bool,
}

impl<F: Fn(usize) -> String> Rendered<F> {
    fn size(&mut self, at: usize) -> usize {
        if !self.is_limited {
            return 0;
        }
        let text = self.texts[at].get_or_insert_with(|| (self.render)(at));
        text.len() + self.gap
    }

    fn page(
        &mut self,
        places: &[Place],
        window: &Window,
        usual: Option<usize>,
        not_before: Place,
    ) -> Page {
        select(places, window, usual, not_before, |at| self.size(at))
    }

    fn texts(mut self, page: &Page) -> Vec<String> {
        let texts = (page.start..page.end)
            .map(|at| self.texts[at].take().unwrap_or_else(|| (self.render)(at)));
        texts.collect()
    }
}

impl Log<'_> {
    fn label(&self) -> &str {
        match self.asked.is_file {
            true => &self.id,
            false => &self.asked.name,
        }
    }

    fn body(&self, text: impl FnOnce() -> Vec<String>, json: impl FnOnce() -> Vec<Value>) -> Body {
        match self.as_json {
            true => Body::Json(json()),
            false => Body::Text(text()),
        }
    }

    fn title(&self) -> String {
        if self.asked.is_raw {
            return format!("Session {} ({}: {})", self.label(), self.source, self.id);
        }
        let known = [&self.known.agent, &self.known.status];
        let parts = known.into_iter().flatten().map(|it| format!(" · {it}"));
        format!("# Session {}{}", self.label(), parts.collect::<String>())
    }

    /// The command that shows this of it.
    fn command(&self, view: &str, options: &[(&str, Option<String>)]) -> String {
        let name = quoted(&self.asked.name);
        let of = match self.asked.is_file {
            true => format!("--file {name}"),
            false => name,
        };
        let mut command = format!("{} session log {of}{view}", program());
        for (option, value) in options {
            if let Some(value) = value {
                command += &format!(" {option} {value}");
            }
        }
        command
    }

    fn expand(&self, turn: usize) -> String {
        self.command("", &[("--expand", Some(turn.to_string()))])
    }

    /// The commands that show what comes before and after this page, in the same view.
    fn around(
        &self,
        held: &Window,
        page: &Page,
        places: &[Place],
        name: impl Fn(Place) -> String,
        usual: Option<usize>,
    ) -> (Option<String>, Option<String>) {
        let asked = self.asked;
        let size = asked.window.limit;
        let size = match usual {
            Some(usual) => size.filter(|it| *it != usual),
            None => size.or(asked.window.around.map(|_| USUAL)),
        };
        let command = |from: Option<Place>, before: Option<Place>, size: Option<usize>| {
            let view = match asked.view {
                View::User => " --user",
                View::Tools => " --tools",
                View::Turn(_) if asked.is_raw => " --raw",
                _ => "",
            };
            let turn = match asked.view {
                View::Turn(_) => places.first().map(|it| it.0.to_string()),
                _ => None,
            };
            let options = [
                ("--expand", turn),
                ("--from", from.map(&name)),
                ("--before", before.map(&name)),
                ("--limit", size.map(|it| it.to_string())),
            ];
            let mut command = self.command(view, &options);
            if asked.is_whole {
                command += " --no-truncate";
            }
            command
        };
        let earlier = page.previous.and_then(|_| {
            let before = match page.focus {
                Some(_) => Some(places[page.start]),
                None => held.from.or(held.before),
            };
            Some(command(None, Some(before?), size))
        });
        let later = page.next.map(|next| {
            let before = held.before.filter(|_| page.is_cut);
            let size = size.filter(|_| before.is_none());
            command(Some(places[next]), before, size)
        });
        (earlier, later)
    }

    /// The first turn is there also when nobody knows what it says, and then it is no turn to look at.
    fn first(&self) -> usize {
        usize::from(self.turns[0].items.is_empty())
    }

    fn turn_bounds(&self) -> Option<Bounds> {
        let (first, last) = (self.first(), self.turns.len() - 1);
        (first <= last).then_some(Bounds {
            first: (first, 0),
            last: (last, 0),
            end: (last + 1, 0),
            unit: "turn",
        })
    }

    fn turns(&self) -> Shown {
        let asked = self.asked;
        let is_users = asked.view == View::User;
        let bounds = self.turn_bounds();
        let (held, mut note) = bounds.map_or((asked.window, None), |it| it.hold(asked.window));
        let turns = self.turns[self.first()..].iter();
        let turns = turns.filter(|it| !is_users || it.role == Role::User);
        let turns: Vec<_> = turns.collect();
        let places: Vec<_> = turns.iter().map(|it| (it.number, 0)).collect();
        let mut rendered = Rendered {
            texts: vec![None; turns.len()],
            render: |at: usize| {
                let turn: &Turn = turns[at];
                render::turn(turn, &self.readable, &self.expand(turn.number))
            },
            gap: "\n\n".len(),
            is_limited: !asked.is_whole,
        };
        // The instructions aren't what somebody wants who asks for the newest.
        let page = rendered.page(&places, &held, Some(USUAL), (1, 0));
        let focus = page.focus.map(|it| places[it].0);
        if note.is_none()
            && is_users
            && let Some((turn, _)) = held.around.or(held.from)
            && focus != Some(turn)
        {
            let instead = focus.map_or("nothing shown after it".to_owned(), |it| {
                format!("showing {it}")
            });
            note = Some(format!(
                "Turn {turn} isn't the user's; {instead}. Drop --user to see it."
            ));
        }
        let (earlier, later) = self.around(&held, &page, &places, name, Some(USUAL));
        let shown = &turns[page.start..page.end];
        let showing = range(&places[page.start..page.end], name);
        let mut summary = vec![
            render::count(self.turns.len(), "turn"),
            match shown.is_empty() {
                true => "nothing to show".to_owned(),
                false => format!("showing {showing}"),
            },
        ];
        summary.extend(ways(&earlier, &later));
        let mut head = vec![self.title(), summary.join(" · ")];
        head.extend(self.compactions_line());
        head.extend(
            self.known
                .report_command
                .iter()
                .map(|it| format!("Report: {it}")),
        );
        head.extend(note);
        let also = "Also: --user (only the user's messages) · --tools (tool calls)";
        Shown {
            head,
            body: self.body(
                || rendered.texts(&page),
                || shown.iter().map(|it| it.summary_json()).collect(),
            ),
            foot: (!is_users).then(|| also.to_owned()),
            showing,
            focus,
            earlier,
            later,
            is_limited: !asked.is_whole,
        }
    }

    fn tools(&self) -> Shown {
        let asked = self.asked;
        let mut window = asked.window;
        let mut note = None;
        if let Some(bounds) = self.turn_bounds() {
            if !window.is_placed() && window.limit.is_none() {
                window.from = Some(bounds.first);
            }
            (window, note) = bounds.hold(window);
        }
        let all = self.turns.iter().flat_map(|turn| {
            let items = turn.items.iter().enumerate();
            items.filter_map(|(at, it)| Some(((turn.number, at + 1), it, it.tool()?)))
        });
        let all: Vec<_> = all.collect();
        let places: Vec<_> = all.iter().map(|it| it.0).collect();
        let mut rendered = Rendered {
            texts: vec![None; all.len()],
            render: |at: usize| render::tool_line(&name(places[at]), all[at].2, asked.is_whole),
            gap: "\n".len(),
            is_limited: !asked.is_whole,
        };
        let page = rendered.page(&places, &window, None, (0, 0));
        let (earlier, later) = self.around(&window, &page, &places, name, None);
        let shown = &all[page.start..page.end];
        let showing = range(&places[page.start..page.end], name);
        let mut title = vec![match shown.is_empty() {
            true => format!("Tool calls in {}", self.label()),
            false => format!("Tool calls in {}, items {showing}", self.label()),
        }];
        title.extend(ways(&earlier, &later));
        let entries = || {
            let turns = shown.chunk_by(|one, next| one.0.0 == next.0.0);
            let entries = turns.map(|items| {
                let turn = &self.turns[items[0].0.0];
                let items = items.iter();
                let items = items.map(|(at, it, _)| it.json(*at, !asked.is_whole, false, false));
                turn.json("", items.collect())
            });
            entries.collect()
        };
        let lines = || {
            vec![match shown.is_empty() {
                true => "(no tool calls)".to_owned(),
                false => rendered.texts(&page).join("\n"),
            }]
        };
        let mut head = vec![title.join(" · ")];
        head.extend(note);
        Shown {
            head,
            body: self.body(lines, entries),
            foot: None,
            showing,
            focus: page.focus.map(|it| places[it].0),
            earlier,
            later,
            is_limited: !asked.is_whole,
        }
    }

    /// The turn with this number, or the nearest that there is.
    fn turn(&self, number: usize) -> (&Turn, Option<String>) {
        let last = self.turns.len() - 1;
        if number == 0 && self.first() == 1 && last >= 1 {
            let note = "Turn 0 is before the first turn (1); showing turn 1.";
            return (&self.turns[1], Some(note.to_owned()));
        }
        let note = (number > last)
            .then(|| format!("Turn {number} is past the last turn ({last}); showing turn {last}."));
        (&self.turns[number.min(last)], note)
    }

    fn context(&self, turn: &Turn) -> String {
        let number = turn.number.to_string();
        format!(
            "Context: {}",
            self.command("", &[("--around", Some(number))])
        )
    }

    /// Of a compaction whose summary nobody knows.
    fn empty_turn(&self, turn: &Turn, note: Option<String>) -> Shown {
        let role = role_name(turn.role);
        let about = format!("Turn {} ({role}) · 0 items · nothing to show", turn.number);
        let mut head = vec![self.title(), about, self.context(turn)];
        head.extend(note);
        Shown {
            head,
            body: self.body(
                || vec![turn.setup().to_owned()],
                || vec![turn.json("", Vec::new())],
            ),
            foot: None,
            showing: format!("{}.0", turn.number),
            focus: Some(turn.number),
            earlier: None,
            later: None,
            is_limited: false,
        }
    }

    fn items(&self, number: usize) -> Shown {
        let asked = self.asked;
        let (turn, turn_note) = self.turn(number);
        if turn.items.is_empty() {
            return self.empty_turn(turn, turn_note);
        }
        let (number, last) = (turn.number, turn.items.len());
        let place = |(_, item): Place| (number, item);
        let mut window = Window {
            from: asked.window.from.map(place),
            before: asked.window.before.map(place),
            around: asked.window.around.map(place),
            limit: asked.window.limit,
        };
        if !window.is_placed() && window.limit.is_none() {
            window.from = Some((number, 1));
        }
        let bounds = Bounds {
            first: (number, 1),
            last: (number, last),
            end: (number, last + 1),
            unit: "item",
        };
        let (held, item_note) = bounds.hold(window);
        let places: Vec<_> = (1..=last).map(|it| (number, it)).collect();
        let mut rendered = Rendered {
            texts: vec![None; last],
            render: |at: usize| {
                let (place, item) = (name(places[at]), &turn.items[at]);
                match asked.is_raw {
                    true => render::raw(&place, item, false),
                    false => render::item(&place, item, &self.readable),
                }
            },
            gap: "\n\n".len(),
            is_limited: !asked.is_whole,
        };
        let page = rendered.page(&places, &held, None, (0, 0));
        let item_name = |(_, item): Place| item.to_string();
        let (earlier, later) = self.around(&held, &page, &places, item_name, None);
        let shown = &places[page.start..page.end];
        let showing = match shown.is_empty() {
            true => format!("{number}.0"),
            false => range(shown, name),
        };
        let mut summary = vec![
            format!("Turn {number} ({})", role_name(turn.role)),
            render::count(last, "item"),
            match shown.is_empty() {
                true => "nothing to show".to_owned(),
                false => format!("showing {showing}"),
            },
        ];
        summary.extend(ways(&earlier, &later));
        let mut head = vec![self.title(), summary.join(" · "), self.context(turn)];
        head.extend(turn_note.into_iter().chain(item_note));
        let clips = !asked.is_whole && !asked.is_raw;
        let entries = || {
            let items = shown.iter().map(|place| {
                let item = &turn.items[place.1 - 1];
                item.json(*place, clips, false, asked.is_raw)
            });
            vec![turn.json("", items.collect())]
        };
        Shown {
            head,
            body: self.body(|| rendered.texts(&page), entries),
            foot: None,
            showing,
            focus: Some(number),
            earlier,
            later,
            is_limited: !asked.is_whole,
        }
    }

    fn item(&self, number: usize, wanted: usize) -> Shown {
        let asked = self.asked;
        let (turn, turn_note) = self.turn(number);
        let last = turn.items.len();
        if last == 0 {
            return self.empty_turn(turn, turn_note);
        }
        let number = turn.number;
        let at = wanted.clamp(1, last);
        let (item, place) = (&turn.items[at - 1], name((number, at)));
        let note = match wanted {
            0 => Some(format!(
                "Item {number}.0 is before the first item ({number}.1); showing {place}."
            )),
            _ if wanted > last => Some(format!(
                "Item {number}.{wanted} is past the last item ({number}.{last}); showing {place}."
            )),
            _ => None,
        };
        let raw = if asked.is_raw { " --raw" } else { "" };
        let whole = self.command(raw, &[("--expand", Some(number.to_string()))]);
        let about = format!("Item {place} ({}) · Turn: {whole}", item.role_name());
        let mut head = vec![self.title(), about];
        head.extend(turn_note.into_iter().chain(note));
        let text = || match asked.is_raw {
            true => render::raw(&place, item, true),
            false => render::whole_item(&place, item, &self.readable),
        };
        let json = || turn.json("", vec![item.json((number, at), false, true, true)]);
        Shown {
            head,
            body: self.body(|| vec![text()], || vec![json()]),
            foot: None,
            focus: Some(number),
            showing: place,
            earlier: None,
            later: None,
            is_limited: false,
        }
    }

    /// The turns that compactions left a summary in.
    fn compactions(&self) -> Vec<usize> {
        let setups = self.turns.iter().filter(|it| it.role == Role::Setup);
        setups.skip(1).map(|it| it.number).collect()
    }

    fn compactions_line(&self) -> Option<String> {
        const NAMED: usize = 10;
        let all = self.compactions();
        let list = |numbers: &[usize]| {
            let numbers = numbers.iter().map(|it| format!("[{it}]"));
            numbers.collect::<Vec<_>>().join(" · ")
        };
        match all.len() {
            0 => None,
            1..=NAMED => Some(format!("Compactions: {}", list(&all))),
            many => Some(format!(
                "Compactions ({many}): {} · … · {}",
                list(&all[..3]),
                list(&all[many - 5..])
            )),
        }
    }

    fn written(&self, shown: Shown) -> String {
        let entries = match shown.body {
            Body::Text(blocks) => return self.text(&shown.head, &blocks, shown.foot),
            Body::Json(entries) => entries,
        };
        let setups = self.turns.iter().filter(|it| it.role == Role::Setup);
        let written = json!({
            "session_id": self.id,
            "requested_ref": (!self.asked.is_file).then_some(&self.asked.name),
            "source": self.source,
            "view_label": self.known.label,
            "spawn_agent": self.known.agent,
            "spawn_status": self.known.status,
            "total_entries": self.turns.len(),
            "total_segments": setups.count(),
            "compactions": self.compactions(),
            "showing": shown.showing,
            "focus_index": shown.focus,
            "entries": entries,
            "previous_command": shown.earlier,
            "next_command": shown.later,
            "report_command": self.known.report_command,
            "hints": self.hints,
            "truncate": shown.is_limited,
        });
        written.to_string()
    }

    fn text(&self, head: &[String], blocks: &[String], foot: Option<String>) -> String {
        let label = self.known.label.map(|it| format!("{it}\n"));
        let mut text = label.unwrap_or_default() + &head.join("\n");
        for block in blocks.iter().chain(&foot) {
            text += "\n\n";
            text += block;
        }
        if !self.hints.is_empty() {
            text += &format!("\n\n{}", self.hints.join("\n"));
        }
        text
    }
}

fn ways(earlier: &Option<String>, later: &Option<String>) -> Vec<String> {
    let earlier = earlier.iter().map(|it| format!("Earlier: {it}"));
    let later = later.iter().map(|it| format!("Later: {it}"));
    earlier.chain(later).collect()
}

/// The first and the last of a page.
fn range(places: &[Place], name: impl Fn(Place) -> String) -> String {
    match (places.first(), places.last()) {
        (Some(first), Some(last)) => format!("{}-{}", name(*first), name(*last)),
        _ => "0-0".to_owned(),
    }
}

/// For a shell, also of a path with spaces.
fn quoted(word: &str) -> String {
    let is_plain = |it: char| it.is_ascii_alphanumeric() || "@%+=:,./_-".contains(it);
    match word.is_empty()
        || !word
            .chars()
            .all(|it| is_plain(it) || cfg!(windows) && it == '\\')
    {
        true if cfg!(windows) => format!("\"{word}\""),
        true => format!("'{}'", word.replace('\'', "'\"'\"'")),
        false => word.to_owned(),
    }
}
