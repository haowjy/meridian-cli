//! Codex's TUI, the app-server behind it, and what goes between the two: [`TuiLink`] looks at each message, for both
//! directions.

mod offer;
mod talk;

pub use offer::Watch;
pub use talk::{Gift, News, Prompt, Talk};

use super::{Instructions, Tui, TuiRequest, TuiServerRequest};
use crate::codex::{
    ADD_TO_HISTORY, Approval, Codex, INSTRUCTIONS, NO_LOGIN_SHELL, add_instructions, config_params,
    new_instructions,
};
use crate::contract::{CliAdapter, text};
use crate::events::HarnessEvent;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Its server names a new session.
impl Tui for Codex {
    fn args(&self, request: &TuiRequest) -> Result<Vec<String>, &'static str> {
        args(request)
    }

    fn instructions(&self) -> Option<Instructions> {
        Some(Instructions::ByServer)
    }

    fn headless_args(&self, passed: &[String]) -> Vec<String> {
        headless_args(passed)
    }

    fn attach(&self, native_id: &str) -> Option<Box<dyn CliAdapter>> {
        Some(crate::codex::attach(native_id))
    }

    fn server_port(&self, line: &str) -> Option<u16> {
        server_port(line)
    }
}

/// `codex app-server` for a TUI. Its token isn't among these: every user of the machine can read them.
pub(super) fn server_args(request: &TuiServerRequest, left_out: &str) -> Vec<String> {
    let variables = request.variables.iter().filter(|name| **name != left_out);
    let variables: Vec<_> = variables.collect();
    // A JSON string or list of them is TOML too. Codex gives an MCP server next to nothing of its own
    // environment, unless it is named here. Only the call itself is approved: what a spawn then does is
    // decided where it runs.
    let server = format!(
        r#"mcp_servers.meridian={{command={},args=["mcp"],env_vars={},tools={{meridian={{approval_mode="approve"}}}}}}"#,
        json!(request.meridian),
        json!(variables),
    );
    let args = [
        "app-server",
        "--listen",
        // One that Meridian picked could be taken by the time Codex starts.
        "ws://127.0.0.1:0",
        "--ws-auth",
        "capability-token",
        "--ws-token-sha256",
        request.secret_sha256,
        "-c",
        &server,
    ];
    let args = args.into_iter().chain(NO_LOGIN_SHELL);
    args.map(str::to_owned).collect()
}

/// `  listening on: ws://127.0.0.1:38741`
fn server_port(line: &str) -> Option<u16> {
    let (_, port) = line.split_once("listening on: ws://127.0.0.1:")?;
    port.trim_end().parse().ok()
}

/// Whether an argument narrows what Codex may do, or could: a profile may hold anything. Meridian's tool runs
/// outside Codex's sandbox and needs no approval, so what it starts wouldn't be narrowed.
fn restricts(passed: &[String]) -> bool {
    const OPTIONS: [&str; 4] = [
        "--sandbox",
        "--ask-for-approval",
        "--approve-for-me",
        "--profile",
    ];
    const SETTINGS: [&str; 6] = [
        "sandbox_mode",
        "sandbox_workspace_write",
        "approval_policy",
        "default_permissions",
        "permissions",
        "profile",
    ];
    let is_setting = |setting: &str| {
        let key = setting.split(['=', '.']).next().unwrap_or_default();
        SETTINGS.contains(&key.trim_matches([' ', '"', '\'']))
    };
    let mut args = passed.iter().take_while(|arg| *arg != "--");
    while let Some(arg) = args.next() {
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        // A short option's value may follow it at once.
        let is_short = |option: &str| arg.starts_with(option);
        let setting = match name {
            "-c" | "--config" => value.or_else(|| args.next().map(String::as_str)),
            _ => arg.strip_prefix("-c"),
        };
        if OPTIONS.contains(&name)
            || ["-s", "-a", "-p"].into_iter().any(is_short)
            || setting.is_some_and(is_setting)
        {
            return true;
        }
    }
    false
}

/// What of a TUI's arguments the app-server of a headless run takes too, or can be told as a setting. The rest are for
/// the screen, or for the TUI's first thread.
fn headless_args(passed: &[String]) -> Vec<String> {
    let setting = |it: &str| ["-c".to_owned(), it.to_owned()];
    let mut kept = Vec::new();
    let mut args = passed.iter().take_while(|arg| *arg != "--");
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-c" | "--config" | "--enable" | "--disable" => {
                kept.push(arg.clone());
                kept.extend(args.next().cloned());
            }
            "--search" => kept.extend(setting(r#"web_search="live""#)),
            "--dangerously-bypass-approvals-and-sandbox" => {
                kept.extend(setting(r#"approval_policy="never""#));
                kept.extend(setting(r#"sandbox_mode="danger-full-access""#));
            }
            _ if ["-c", "--config=", "--enable=", "--disable="]
                .iter()
                .any(|it| arg.starts_with(it)) =>
            {
                kept.push(arg.clone());
            }
            _ => {}
        }
    }
    kept
}

fn args(request: &TuiRequest) -> Result<Vec<String>, &'static str> {
    let is_remote = |arg: &String| arg.starts_with("--remote");
    if request.passed.iter().any(is_remote) {
        return Err(
            "Meridian runs the server that this Codex connects to, so --remote can't be given",
        );
    }
    if restricts(request.passed) {
        return Err(
            "Meridian can't yet hold the agents that this Codex starts to its sandbox or approvals, so \
             --sandbox, --ask-for-approval, --approve-for-me, --profile and the settings behind them \
             can't be given. Restricted Codex chats come in a later version; until then run codex itself",
        );
    }
    let session = request.native_id.filter(|_| request.is_resume);
    let session = session.into_iter().flat_map(|id| ["resume", id]);
    let server = request.server.into_iter().flat_map(|server| {
        let secret = ["--remote-auth-token-env", server.secret_variable];
        ["--remote", server.url].into_iter().chain(secret)
    });
    let model = request.model.into_iter();
    let model = model.flat_map(|model| ["--model", model]);
    let args = session.chain(server).chain(model).map(str::to_owned);
    Ok(args.chain(request.passed.iter().cloned()).collect())
}

/// Where a TUI is, by what goes between it and its app-server. A client that only listens can't tell: it
/// hears nothing when the TUI goes back to a thread that is still loaded.
#[derive(Debug, Default)]
pub struct Conversations {
    held: BTreeSet<String>,
    shown: Option<String>,
    active: BTreeSet<String>,
}

/// One connection of a TUI's, with its requests for a thread that aren't answered yet.
#[derive(Debug, Default)]
pub struct TuiLink {
    asked: BTreeMap<String, Asked>,
    /// Requests that wait for the person's configuration.
    held: BTreeMap<String, Value>,
    /// Conversations that are open and have yet to take our new instructions, each with the answer that opened it.
    telling: BTreeMap<String, (String, Asked)>,
    /// Those that never answered in time.
    given_up: BTreeSet<String>,
}

#[derive(Debug)]
struct Asked {
    /// The person goes to it.
    is_shown: bool,
    telling: Telling,
    /// How long a part of what Meridian gives it later may be ([`offer::longest_part`]).
    longest_part: Option<usize>,
}

/// What a conversation is opened with, and what goes on record of that. It is settled before the conversation opens.
#[derive(Debug, Clone, Default)]
pub struct Telling {
    /// Ours for its agent, if there are any.
    pub instructions: Option<String>,
    /// What the host calls them, or that there are none. Absent where nobody said.
    pub name: Option<String>,
    /// The thread whose instructions they are, unless it is the TUI's own.
    pub told_by: Option<String>,
    /// The conversation goes on, and may go by others.
    pub is_changed: bool,
}

/// A request of the TUI's that opens a conversation. It waits for ours for that one's agent.
#[derive(Debug)]
pub struct Opening {
    id: Value,
    request: Value,
}

impl Opening {
    /// The conversation whose history it goes on with, its own or a copy. Codex keeps to what that says until it
    /// summarizes, and only then takes what it was opened with. So what changed is added to the history.
    pub fn goes_on_with(&self) -> Option<&str> {
        match self.request["method"] == "thread/start" {
            true => None,
            false => text(&self.request, "/params/threadId"),
        }
    }
}

/// What becomes of a message of the TUI's.
#[derive(Debug)]
pub enum FromTui {
    /// It goes on as it is.
    Pass,
    /// It opens a conversation, and [`TuiLink::open`] says what goes to the server in its place.
    Open(Opening),
    /// It goes out through [`Talk::let_go`], and nothing of the TUI's overtakes it.
    Hold(Prompt),
}

/// What becomes of a message of the app-server's.
#[derive(Debug, Default)]
pub struct Told {
    pub events: Vec<HarnessEvent>,
    pub instead: Option<Instead>,
}

/// What takes the place of a message of the app-server's, which the TUI never hears of.
#[derive(Debug, PartialEq, Eq)]
pub enum Instead {
    /// It was for us, or came too late.
    Nothing,
    ToServer(String),
    /// The same, of our new instructions for the conversation that this request of the TUI's opened. The TUI is owed an answer,
    /// so [`TuiLink::give_up`] on it at some time.
    Instruct {
        id: Value,
        request: String,
    },
    ToTui(String),
}

/// What decides whether a message is of interest. Most aren't, and are long.
#[derive(Deserialize)]
struct Envelope {
    id: Option<Value>,
    method: Option<String>,
}

impl TuiLink {
    /// A message of the TUI's.
    pub fn from_tui(&self, message: &str, talk: &mut Talk) -> FromTui {
        const OPENS: [&str; 3] = ["thread/start", "thread/resume", "thread/fork"];
        let Ok(Envelope {
            id: Some(id),
            method,
        }) = serde_json::from_str(message)
        else {
            return FromTui::Pass;
        };
        if !method
            .as_ref()
            .is_some_and(|it| OPENS.contains(&it.as_str()))
        {
            return talk.on_tui(&id, method.as_deref(), message);
        }
        let request = serde_json::from_str::<Value>(message).unwrap_or_default();
        // One for a title or a side question can't be opened again.
        match request["params"]["ephemeral"] == true {
            true => FromTui::Pass,
            false => FromTui::Open(Opening { id, request }),
        }
    }

    /// What the server gets for it: first the question how the person has configured Codex.
    pub fn open(&mut self, opening: Opening, telling: Telling) -> String {
        let Opening { id, request } = opening;
        // Its `create_thread` tool opens one that the person doesn't go to.
        let by_a_tool = id.as_str().is_some_and(|id| id.starts_with("tui-dynamic-"));
        let asked = Asked {
            is_shown: !by_a_tool,
            telling,
            longest_part: None,
        };
        self.asked.insert(id.to_string(), asked);
        // Under the same ID, so that an error answers the TUI's own request.
        let params = config_params(&request["params"]["cwd"]);
        let question = json!({ "id": id, "method": "config/read", "params": params });
        self.held.insert(id.to_string(), request);
        question.to_string()
    }

    /// The TUI's answer, for one that isn't to be opened.
    pub fn refuse(opening: &Opening, why: &str) -> String {
        refusal(&opening.id, why)
    }

    /// The TUI's answer if Codex hasn't taken our new instructions by now. Whatever it says later counts for nothing.
    pub fn give_up(&mut self, id: &Value, why: &str) -> Option<String> {
        self.telling.remove(&id.to_string())?;
        self.given_up.insert(id.to_string());
        Some(refusal(id, why))
    }

    /// A message of the app-server's. What comes of it goes on record before the TUI hears the message, or a
    /// conversation could act before anyone knows of it.
    pub fn from_server(
        &mut self,
        message: &str,
        all: &mut Conversations,
        talk: &mut Talk,
        now_ms: u64,
    ) -> Told {
        let Ok(envelope) = serde_json::from_str::<Envelope>(message) else {
            return Told::default();
        };
        let parse = || serde_json::from_str::<Value>(message).unwrap_or_default();
        match (envelope.id, envelope.method) {
            (Some(id), None) => {
                let key = id.to_string();
                if let Some(request) = self.release(&key, message) {
                    let instead = Some(Instead::ToServer(request));
                    return Told {
                        instead,
                        ..Told::default()
                    };
                }
                let is_opening = self.telling.contains_key(&key)
                    || self.asked.contains_key(&key)
                    || self.given_up.contains(&key);
                if is_opening {
                    return self.on_opened(&id, message, all, talk);
                }
                Told {
                    events: Vec::new(),
                    instead: talk.on_answer(&id, message, now_ms),
                }
            }
            (None, Some(method)) if Talk::is_event(&method) || is_status(&method) => {
                let message = parse();
                talk.on_event(&method, &message["params"]);
                Told {
                    events: on_status(&method, &message, all).into_iter().collect(),
                    instead: None,
                }
            }
            (Some(id), Some(method)) => {
                let answer = talk.answer_to(&id, &method, || parse()["params"].take());
                Told {
                    events: Vec::new(),
                    instead: answer.map(Instead::ToServer),
                }
            }
            _ => Told::default(),
        }
    }

    /// The answer to a request that opens a conversation, or that gave one our new instructions.
    fn on_opened(
        &mut self,
        id: &Value,
        message: &str,
        all: &mut Conversations,
        talk: &mut Talk,
    ) -> Told {
        let key = id.to_string();
        if self.given_up.remove(&key) {
            return Told {
                events: Vec::new(),
                instead: Some(Instead::Nothing),
            };
        }
        let answer = serde_json::from_str::<Value>(message).unwrap_or_default();
        if let Some((opened, asked)) = self.telling.remove(&key) {
            // An error is the answer then: the TUI's own request had the same ID.
            if answer.get("error").is_some_and(|it| !it.is_null()) {
                return Told::default();
            }
            let reply = serde_json::from_str(&opened).unwrap_or_default();
            return Told {
                events: all.open(&reply, asked, talk),
                instead: Some(Instead::ToTui(opened)),
            };
        }
        let Some(asked) = self.asked.remove(&key) else {
            return Told::default();
        };
        if asked.telling.is_changed
            && let Some(native_id) = opened(&answer)
        {
            let params = new_instructions(native_id, asked.telling.instructions.as_deref());
            let request = json!({ "id": id, "method": ADD_TO_HISTORY, "params": params });
            let (id, request) = (id.clone(), request.to_string());
            self.telling.insert(key, (message.to_owned(), asked));
            return Told {
                events: Vec::new(),
                instead: Some(Instead::Instruct { id, request }),
            };
        }
        Told {
            events: all.open(&answer, asked, talk),
            instead: None,
        }
    }

    /// The request that waited for this answer. None also if it isn't to go out.
    fn release(&mut self, id: &str, message: &str) -> Option<String> {
        let mut request = self.held.remove(id)?;
        let asked = self.asked.get_mut(id)?;
        let answer = serde_json::from_str::<Value>(message).unwrap_or_default();
        let config = answer.pointer("/result/config");
        asked.longest_part = config.and_then(offer::longest_part);
        if let Some(instructions) = &asked.telling.instructions {
            // Without the person's own, ours would take their place in silence.
            let configured = text(config?, INSTRUCTIONS);
            add_instructions(&mut request["params"], configured, instructions);
        }
        Some(request.to_string())
    }
}

fn refusal(id: &Value, why: &str) -> String {
    json!({ "id": id, "error": { "code": -32603, "message": why } }).to_string()
}

fn is_status(method: &str) -> bool {
    matches!(
        method,
        "turn/started" | "turn/completed" | "thread/status/changed"
    )
}

fn on_status(method: &str, message: &Value, all: &mut Conversations) -> Option<HarnessEvent> {
    let active = match method {
        "turn/started" => true,
        "turn/completed" => false,
        "thread/status/changed" => text(message, "/params/status/type") == Some("active"),
        _ => return None,
    };
    let native_id = text(message, "/params/threadId").unwrap_or_default();
    all.set_active(native_id, active)
}

/// The conversation that this answer opened: not a subagent's, nor one for a title or a side question.
fn opened(reply: &Value) -> Option<&str> {
    let thread = &reply["result"]["thread"];
    let is_subagent = text(thread, "/parentThreadId").is_some();
    let native_id = text(thread, "/id").or(text(reply, "/result/threadId"));
    native_id.filter(|_| !is_subagent && thread["ephemeral"] != true)
}

impl Conversations {
    fn open(&mut self, reply: &Value, asked: Asked, talk: &mut Talk) -> Vec<HarnessEvent> {
        let thread = &reply["result"]["thread"];
        let Some(native_id) = opened(reply).map(str::to_owned) else {
            return Vec::new();
        };
        if asked.is_shown {
            talk.show(&native_id, thread, asked.longest_part);
        }
        let Telling { name, told_by, .. } = asked.telling;
        let held = name.map(|name| HarnessEvent::InstructionsHeld {
            native_id: native_id.clone(),
            name: Some(name),
            told_by: told_by.clone(),
        });
        let is_new = self.held.insert(native_id.clone());
        let mut events = Vec::new();
        if asked.is_shown && self.shown.as_ref() != Some(&native_id) {
            self.shown = Some(native_id.clone());
            let native_id = native_id.clone();
            events.push(HarnessEvent::ConversationShown { native_id, told_by });
        } else if is_new {
            let native_id = native_id.clone();
            events.push(HarnessEvent::ConversationHeld { native_id, told_by });
        }
        events.extend(held);
        // While the TUI wasn't connected nobody was told how its executions went.
        if let Some(status) = text(thread, "/status/type") {
            events.extend(self.set_active(&native_id, status == "active"));
        }
        events
    }

    fn set_active(&mut self, native_id: &str, active: bool) -> Option<HarnessEvent> {
        // A subagent's or a side chat's.
        if !self.held.contains(native_id) {
            return None;
        }
        let native_id = native_id.to_owned();
        let changed = match active {
            true => self.active.insert(native_id.clone()),
            false => self.active.remove(&native_id),
        };
        changed.then_some(HarnessEvent::ConversationActive { native_id, active })
    }
}
