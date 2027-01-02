//! What `session log` shows of a conversation: a page of its turns, the items of one, one item, or its tool calls.
//!
//! Numbers, pages and the fields of the JSON are those of Python's `session log`: people cite the numbers and programs read the JSON.

pub mod page;
mod render;

use crate::client::program;
use meridian::transcripts::Transcript;
use meridian::transport::error;
use meridian_engine::transcript::{Content, Role, Speaker, Step, ToolCall, preview};
use page::{Page, Place, USUAL, Window, name, select};
use render::LINE;
pub use render::{Readable, call};
use serde_json::{Value, json};
use std::io::{self, ErrorKind};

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
    /// Whether the CLI itself marked this call as failed.
    failed: bool,
}

struct Turn {
    number: usize,
    segment: usize,
    role: Role,
    items: Vec<Item>,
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
            Content::Call(_) | Content::Output => "",
        }
    }

    fn role_name(&self) -> &'static str {
        role_of(&self.content)
    }

    fn tool(&self) -> Option<&ToolCall> {
        match &self.content {
            Content::Call(tool) => Some(tool),
            _ => None,
        }
    }

    fn json(&self, place: Place, clips: bool, has_input: bool, has_result: bool) -> Value {
        let tool = self.tool();
        let content = match &self.content {
            Content::Call(tool) => format!("[tool: {}]", render::call(tool, Some(120))),
            _ => self.text().to_owned(),
        };
        json!({
            "number": name(place),
            "role": self.role_name(),
            "content": content,
            "tool_call": tool.map(|it| match clips {
                true => [it.name.clone(), preview(&it.body, LINE)],
                false => [it.name.clone(), it.body.clone()],
            }),
            "tool_input": tool.and_then(|it| it.input.as_ref()).filter(|_| has_input),
            "tool_result": self.result.as_ref().filter(|_| has_result),
        })
    }
}

/// Who an item is by, as the JSON calls it.
pub fn role_of(content: &Content) -> &'static str {
    match content {
        Content::Setup(_) => "system",
        Content::Said { by, .. } => match by {
            Speaker::User => "user",
            Speaker::Injected => "injected",
            Speaker::Assistant | Speaker::Unseen => "assistant",
        },
        Content::Call(_) | Content::Output => "tool",
        Content::Note(_) => "annotation",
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
        let is_one = |it: &&Item| matches!(it.content, Content::Call(_) | Content::Output);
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
            "role": role_name(self.role),
            "kind": if self.role == Role::Setup { "setup" } else { "interaction" },
            "content": content,
            "items": items,
        })
    }

    fn summary_json(&self) -> Value {
        let shown = self.shown(|at| !self.items[at].text().trim().is_empty());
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

/// Drops heavy payloads during streaming so memory stays proportional to what the requested view displays.
struct Turns {
    all: Vec<Turn>,
    view: View,
    as_json: bool,
    is_whole: bool,
    readable: Readable,
}

impl Turns {
    fn keeps_whole(&self, turn: usize, item: usize) -> bool {
        match self.view {
            View::Item(wt, wi) => turn == wt && item == wi,
            View::Turn(wt) => self.as_json && turn == wt,
            _ => false,
        }
    }

    fn keeps_item(&self, turn: usize, item: usize, role: Role) -> bool {
        match self.view {
            View::Item(wt, wi) => turn == wt && item == wi,
            View::Turn(wt) => turn == wt,
            View::User => role == Role::User,
            View::Turns | View::Tools => true,
        }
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
                });
            }
            Step::Item {
                turn: number,
                item,
                mut content,
            } => {
                let role = self.all[number].role;
                if !self.keeps_item(number, item, role) {
                    content = stub(content);
                } else if !self.keeps_whole(number, item) {
                    match &mut content {
                        Content::Call(tool) => {
                            let keep_body = self.view == View::Tools && self.is_whole;
                            if !keep_body {
                                tool.body = preview(&tool.body, LINE);
                            }
                            tool.input = None;
                        }
                        _ if self.view == View::Tools => content = stub(content),
                        _ => {}
                    }
                }
                self.all[number].items.push(Item {
                    content,
                    result: None,
                    failed: false,
                });
            }
            Step::Result {
                turn: number,
                item,
                text,
                failed,
            } => {
                let keeps_whole = self.keeps_whole(number, item);
                let is_turn_text = matches!(self.view, View::Turn(wt) if wt == number);
                let item = &mut self.all[number].items[item - 1];
                item.failed = failed;
                item.result = if keeps_whole {
                    Some(text)
                } else if is_turn_text && matches!(item.content, Content::Output) {
                    render::first_line(&text, &self.readable)
                } else {
                    None
                };
            }
        }
    }
}

/// Keeps only the item's shape (for counting) and frees all retained strings.
fn stub(content: Content) -> Content {
    match content {
        Content::Setup(_) => Content::Setup(String::new()),
        Content::Said { by, .. } => Content::Said {
            by,
            text: String::new(),
        },
        Content::Call(_) => Content::Call(ToolCall {
            name: String::new(),
            body: String::new(),
            input: None,
        }),
        Content::Output => Content::Output,
        Content::Note(_) => Content::Note(String::new()),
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
        as_json,
        is_whole: asked.is_whole,
        readable: Readable(transcript.readable()),
    };
    let source = match asked.is_file {
        true => "file".to_owned(),
        false => format!("{} transcript", transcript.cli.name()),
    };
    let summary = transcript.read(&mut |step| turns.take(step))?;
    let id = summary.id.unwrap_or_default();
    let hints = if summary.incomplete {
        vec!["Part of this conversation couldn't be read.".to_owned()]
    } else {
        Vec::new()
    };
    let log = Log {
        turns: turns.all,
        readable: turns.readable,
        source,
        id,
        hints,
        asked,
        known,
        as_json,
    };
    let shown = match asked.view {
        View::Turns | View::User => log.turns(),
        View::Tools => log.tools(),
        View::Turn(turn) => log.items(turn)?,
        View::Item(turn, item) => log.item(turn, item)?,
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

/// One paged slice of units, with its rendered text and navigation commands.
struct Paged {
    page: Page,
    texts: Vec<String>,
    showing: String,
    earlier: Option<String>,
    later: Option<String>,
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

    /// Selects a page of units, rendering each at most once, and builds its Earlier/Later commands.
    fn paged(&self, places: &[Place], window: &Window, render: impl Fn(usize) -> String) -> Paged {
        let is_turns = matches!(self.asked.view, View::Turns | View::User);
        let usual = is_turns.then_some(USUAL);
        let not_before = if is_turns { (1, 0) } else { (0, 0) };
        let gap = if self.asked.view == View::Tools { 1 } else { 2 };
        let place_name = |place: Place| match self.asked.view {
            View::Turn(_) => place.1.to_string(),
            _ => name(place),
        };
        let is_limited = !self.asked.is_whole;
        let mut cache: Vec<Option<String>> = vec![None; places.len()];
        let page = select(places, window, usual, not_before, |at| {
            if !is_limited {
                return 0;
            }
            cache[at].get_or_insert_with(|| render(at)).len() + gap
        });
        let texts = if self.as_json {
            Vec::new()
        } else {
            (page.start..page.end)
                .map(|at| cache[at].take().unwrap_or_else(|| render(at)))
                .collect()
        };
        let (earlier, later) = self.around(window, &page, places, place_name, usual);
        let showing = range(&places[page.start..page.end], name);
        Paged {
            page,
            texts,
            showing,
            earlier,
            later,
        }
    }

    /// The commands that show what comes before and after this page, in the same view.
    fn around(
        &self,
        window: &Window,
        page: &Page,
        places: &[Place],
        place_name: impl Fn(Place) -> String,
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
                _ => "",
            };
            let turn = match asked.view {
                View::Turn(_) => places.first().map(|it| it.0.to_string()),
                _ => None,
            };
            let options = [
                ("--expand", turn),
                ("--from", from.map(&place_name)),
                ("--before", before.map(&place_name)),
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
                None => window.from.or(window.before),
            };
            Some(command(None, Some(before?), size))
        });
        let later = page.next.map(|next| {
            let before = window.before.filter(|_| page.is_cut);
            let size = size.filter(|_| before.is_none());
            command(Some(places[next]), before, size)
        });
        (earlier, later)
    }

    /// The first turn is there also when nobody knows what it says, and then it is no turn to look at.
    fn first(&self) -> usize {
        usize::from(self.turns[0].items.is_empty())
    }

    fn turns(&self) -> Shown {
        let asked = self.asked;
        let is_users = asked.view == View::User;
        let turns: Vec<_> = self.turns[self.first()..]
            .iter()
            .filter(|it| !is_users || it.role == Role::User)
            .collect();
        let places: Vec<_> = turns.iter().map(|it| (it.number, 0)).collect();
        let paged = self.paged(&places, &asked.window, |at| {
            render::turn(turns[at], &self.readable, &self.expand(turns[at].number))
        });
        let shown = &turns[paged.page.start..paged.page.end];
        let mut summary = vec![
            render::count(self.turns.len(), "turn"),
            match shown.is_empty() {
                true => "nothing to show".to_owned(),
                false => format!("showing {}", paged.showing),
            },
        ];
        summary.extend(ways(&paged.earlier, &paged.later));
        let mut head = vec![self.title(), summary.join(" · ")];
        head.extend(self.compactions_line());
        head.extend(
            self.known
                .report_command
                .iter()
                .map(|it| format!("Report: {it}")),
        );
        let also = "Also: --user (only the user's messages) · --tools (tool calls)";
        Shown {
            head,
            body: self.body(
                || paged.texts,
                || shown.iter().map(|it| it.summary_json()).collect(),
            ),
            foot: (!is_users).then(|| also.to_owned()),
            showing: paged.showing,
            focus: paged.page.focus.map(|it| places[it].0),
            earlier: paged.earlier,
            later: paged.later,
            is_limited: !asked.is_whole,
        }
    }

    fn tools(&self) -> Shown {
        let asked = self.asked;
        let mut window = asked.window;
        if !window.is_placed() && window.limit.is_none() {
            window.from = Some((self.first(), 0));
        }
        let all: Vec<_> = self
            .turns
            .iter()
            .flat_map(|turn| {
                turn.items
                    .iter()
                    .enumerate()
                    .filter_map(|(at, it)| Some(((turn.number, at + 1), it, it.tool()?)))
            })
            .collect();
        let places: Vec<_> = all.iter().map(|it| it.0).collect();
        let paged = self.paged(&places, &window, |at| {
            render::tool_line(&name(places[at]), all[at].2, asked.is_whole)
        });
        let shown = &all[paged.page.start..paged.page.end];
        let mut title = vec![match shown.is_empty() {
            true => format!("Tool calls in {}", self.label()),
            false => format!("Tool calls in {}, items {}", self.label(), paged.showing),
        }];
        title.extend(ways(&paged.earlier, &paged.later));
        let entries = || {
            shown
                .chunk_by(|one, next| one.0.0 == next.0.0)
                .map(|items| {
                    let turn = &self.turns[items[0].0.0];
                    let items = items
                        .iter()
                        .map(|(at, it, _)| it.json(*at, !asked.is_whole, false, false));
                    turn.json("", items.collect())
                })
                .collect()
        };
        let lines = || {
            vec![match shown.is_empty() {
                true => "(no tool calls)".to_owned(),
                false => paged.texts.join("\n"),
            }]
        };
        Shown {
            head: vec![title.join(" · ")],
            body: self.body(lines, entries),
            foot: None,
            showing: paged.showing,
            focus: paged.page.focus.map(|it| places[it].0),
            earlier: paged.earlier,
            later: paged.later,
            is_limited: !asked.is_whole,
        }
    }

    fn turn(&self, number: usize) -> io::Result<&Turn> {
        let last = self.turns.len() - 1;
        if number == 0 && self.first() == 1 {
            let problem = match last {
                0 => "this conversation has no turns".to_owned(),
                last => format!("turn 0 has nothing to show; turns are 1–{last}"),
            };
            return Err(error(ErrorKind::InvalidInput, problem));
        }
        if number > last {
            let problem = match last == 0 && self.first() == 1 {
                true => format!("turn {number} is past the end; this conversation has no turns"),
                false => format!("turn {number} is past the last turn ({last})"),
            };
            return Err(error(ErrorKind::InvalidInput, problem));
        }
        Ok(&self.turns[number])
    }

    fn context(&self, turn: &Turn) -> String {
        let number = turn.number.to_string();
        format!(
            "Context: {}",
            self.command("", &[("--around", Some(number))])
        )
    }

    fn items(&self, number: usize) -> io::Result<Shown> {
        let asked = self.asked;
        let turn = self.turn(number)?;
        let last = turn.items.len();
        if last == 0 {
            let about = format!(
                "Turn {number} ({}) · 0 items · nothing to show",
                role_name(turn.role)
            );
            return Ok(Shown {
                head: vec![self.title(), about, self.context(turn)],
                body: self.body(
                    || vec![turn.setup().to_owned()],
                    || vec![turn.json("", Vec::new())],
                ),
                foot: None,
                showing: format!("{number}.0"),
                focus: Some(number),
                earlier: None,
                later: None,
                is_limited: false,
            });
        }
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
        let places: Vec<_> = (1..=last).map(|it| (number, it)).collect();
        let paged = self.paged(&places, &window, |at| {
            render::item(&name(places[at]), &turn.items[at], &self.readable)
        });
        let shown = &places[paged.page.start..paged.page.end];
        let showing = match shown.is_empty() {
            true => format!("{number}.0"),
            false => paged.showing,
        };
        let mut summary = vec![
            format!("Turn {number} ({})", role_name(turn.role)),
            render::count(last, "item"),
            match shown.is_empty() {
                true => "nothing to show".to_owned(),
                false => format!("showing {showing}"),
            },
        ];
        summary.extend(ways(&paged.earlier, &paged.later));
        let entries = || {
            let items = shown
                .iter()
                .map(|place| turn.items[place.1 - 1].json(*place, false, true, true));
            vec![turn.json("", items.collect())]
        };
        Ok(Shown {
            head: vec![self.title(), summary.join(" · "), self.context(turn)],
            body: self.body(|| paged.texts, entries),
            foot: None,
            showing,
            focus: Some(number),
            earlier: paged.earlier,
            later: paged.later,
            is_limited: !asked.is_whole,
        })
    }

    fn item(&self, number: usize, wanted: usize) -> io::Result<Shown> {
        let turn = self.turn(number)?;
        let last = turn.items.len();
        if last == 0 {
            return Err(error(
                ErrorKind::InvalidInput,
                format!("turn {number} has no items"),
            ));
        }
        if wanted == 0 {
            return Err(error(
                ErrorKind::InvalidInput,
                format!(
                    "item {number}.0 does not exist; items in turn {number} are {number}.1–{number}.{last}"
                ),
            ));
        }
        if wanted > last {
            return Err(error(
                ErrorKind::InvalidInput,
                format!("item {number}.{wanted} is past the last item ({number}.{last})"),
            ));
        }
        let (item, place) = (&turn.items[wanted - 1], name((number, wanted)));
        let whole = self.command("", &[("--expand", Some(number.to_string()))]);
        let about = format!("Item {place} ({}) · Turn: {whole}", item.role_name());
        Ok(Shown {
            head: vec![self.title(), about],
            body: self.body(
                || vec![render::whole_item(&place, item, &self.readable)],
                || vec![turn.json("", vec![item.json((number, wanted), false, true, true)])],
            ),
            foot: None,
            focus: Some(number),
            showing: place,
            earlier: None,
            later: None,
            is_limited: false,
        })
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
fn range(places: &[Place], place_name: impl Fn(Place) -> String) -> String {
    match (places.first(), places.last()) {
        (Some(first), Some(last)) => format!("{}-{}", place_name(*first), place_name(*last)),
        _ => "0-0".to_owned(),
    }
}

/// For a shell, also of a path with spaces.
pub fn quoted(word: &str) -> String {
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
