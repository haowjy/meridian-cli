//! Codex's TUI, the app-server behind it, and what goes between the two: [`TuiLink`] looks at each message, for both
//! directions.

mod offer;
mod talk;

pub use offer::{Look, Seen};
pub use talk::{Gift, News, Prompt, Talk};

use super::{
    Instructions, Surroundings, Telling, Tui, TuiConnection, TuiRequest, TuiServer, TuiServerPlan,
    TuiServerRequest,
};
use crate::ATTEMPT_VARIABLE;
use crate::codex::{
    ADD_TO_HISTORY, Approval, Codex, HOME_VARIABLE, INSTRUCTIONS, NO_LOGIN_SHELL, add_instructions,
    be_an_agent, config_params, new_instructions, policy,
};
use crate::contract::{Harness, NESTED_VARIABLE, text};
use crate::events::HarnessEvent;
use crate::policy::{Policy, PolicyHook};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Its server names a new session.
impl Tui for Codex {
    fn args(&self, request: &TuiRequest) -> Result<Vec<String>, &'static str> {
        args(request)
    }

    fn add_server(&self, args: &mut Vec<String>, server: TuiServer, is_resume: bool) {
        // `resume <id>` is a subcommand and stays first.
        let at = if is_resume && args.first().map(String::as_str) == Some("resume") {
            2.min(args.len())
        } else {
            0
        };
        let more = [
            "--remote",
            server.url,
            "--remote-auth-token-env",
            server.secret_variable,
        ];
        args.splice(at..at, more.into_iter().map(str::to_owned));
    }

    fn instructions(&self) -> Option<Instructions> {
        Some(Instructions::ByServer)
    }

    fn headless_args(&self, passed: &[String]) -> (Vec<String>, Vec<String>) {
        let mut kept = Vec::new();
        let mut dropped = Vec::new();
        for item in read_passed(passed) {
            if item.as_settings.is_empty() {
                dropped.extend(item.as_given);
            } else {
                kept.extend(item.as_settings);
            }
        }
        (kept, dropped)
    }

    fn split_permissions(&self, passed: &[String]) -> (Vec<String>, Vec<String>) {
        let mut other = Vec::new();
        let mut perms = Vec::new();
        for item in read_passed(passed) {
            if item.permissions().next().is_some() {
                perms.extend(item.as_given);
            } else {
                other.extend(item.as_given);
            }
        }
        (other, perms)
    }

    fn own_permissions(&self, passed: &[String]) -> Option<Map<String, Value>> {
        own_permissions(passed)
    }

    /// Its own command leads to the server, which ends with the TUI. It saves a session at the first prompt.
    fn resumes_by(
        &self,
        native_id: &str,
        cli: Surroundings,
        shell: Surroundings,
    ) -> Option<String> {
        let home_of = |it: Surroundings| {
            let set = it.set(HOME_VARIABLE);
            set.unwrap_or_else(|| it.home().join(".codex"))
        };
        let home = home_of(cli);
        let saved = self.conversations()?.files_of(&home, native_id);
        saved.is_ok_and(|it| !it.is_empty()).then(|| {
            let is_elsewhere = home != home_of(shell);
            let elsewhere = is_elsewhere.then(|| in_shell(HOME_VARIABLE, &home));
            format!(
                "Codex's own command above can't reconnect, as its server ended with the chat. Without meridian:\n\
                 {}codex resume {native_id}",
                elsewhere.unwrap_or_default()
            )
        })
    }

    fn server_port(&self, line: &str) -> Option<u16> {
        server_port(line)
    }
}

/// What sets a variable for the command after it, as a person types that: in PowerShell on Windows.
fn in_shell(name: &str, value: &Path) -> String {
    let value = value.to_string_lossy();
    match cfg!(windows) {
        true => format!("$env:{name}='{}'; ", value.replace('\'', "''")),
        false => format!("{name}='{}' ", value.replace('\'', r"'\''")),
    }
}

/// `codex app-server` for a TUI. Its token isn't among these: every user of the machine can read them.
pub(super) fn server_plan(request: &TuiServerRequest) -> TuiServerPlan {
    let variables = request.env.iter().map(|(name, _)| name.as_str());
    let variables = variables.filter(|name| *name != NESTED_VARIABLE);
    let variables = variables.chain([ATTEMPT_VARIABLE]);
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
    let args = args.into_iter().chain(NO_LOGIN_SHELL).map(str::to_owned);
    let ours = policy::args(request.policy, request.policy_hook, request.cwd);
    TuiServerPlan {
        program: Codex.name().into(),
        args: args.chain(ours).collect(),
        env: Vec::new(),
        env_remove: Vec::new(),
        connection: TuiConnection::WebSocket,
    }
}

/// `  listening on: ws://127.0.0.1:38741`. Where the environment asks for color (`FORCE_COLOR`), codes stand around the address.
fn server_port(line: &str) -> Option<u16> {
    let (_, address) = line.split_once("listening on:")?;
    let (_, port) = address.split_once("ws://127.0.0.1:")?;
    let end = port.find(|it: char| !it.is_ascii_digit());
    port[..end.unwrap_or(port.len())].parse().ok()
}

/// One of the arguments that a person gave the TUI, with its value.
struct Passed {
    as_given: Vec<String>,
    /// What tells an app-server the same: each setting as `-c` and that. Empty for what is for the screen, or for the TUI's first
    /// thread.
    as_settings: Vec<String>,
}

impl Passed {
    /// The settings in it that say what Codex may do, each with its value.
    fn permissions(&self) -> impl Iterator<Item = (&str, Value)> {
        const SETTINGS: [&str; 7] = [
            "approvals_reviewer",
            "sandbox_mode",
            "sandbox_workspace_write",
            "approval_policy",
            "default_permissions",
            "permissions",
            "profile",
        ];
        let settings = self.as_settings.iter().filter_map(|it| it.split_once('='));
        settings.filter_map(|(key, value)| {
            let (key, value) = (key.trim(), value.trim());
            let first = key.split('.').next().unwrap_or_default();
            let is_one = SETTINGS.contains(&first.trim_matches(['"', '\'']));
            let value = toml::from_str::<toml::Table>(&format!("v = {value}"))
                .ok()
                .and_then(|mut table| serde_json::to_value(table.remove("v")?).ok())
                .unwrap_or_else(|| json!(value.trim_matches(['"', '\''])));
            is_one.then_some((key, value))
        })
    }
}

/// What a person's arguments say of what Codex may do, as a request that opens a conversation names it. **The TUI's own options and the
/// server's arguments aren't enough**: the TUI refuses these options where it resumes a conversation of a server's, and a
/// conversation that is resumed or copied keeps what it was saved with unless the request names another.
fn own_permissions(passed: &[String]) -> Option<Map<String, Value>> {
    let read = read_passed(passed);
    let mut named = Map::new();
    let mut settings = Map::new();
    for (key, value) in read.iter().flat_map(Passed::permissions) {
        let parameter = match key {
            "approval_policy" => "approvalPolicy",
            "approvals_reviewer" => "approvalsReviewer",
            "sandbox_mode" => "sandbox",
            "default_permissions" => "permissions",
            _ => {
                settings.insert(key.to_owned(), value);
                continue;
            }
        };
        named.insert(parameter.to_owned(), value);
    }
    if !settings.is_empty() {
        named.insert("config".to_owned(), Value::Object(settings));
    }
    (!named.is_empty()).then_some(named)
}

fn read_passed(passed: &[String]) -> Vec<Passed> {
    let end = passed.iter().position(|it| it == "--");
    let (options, rest) = passed.split_at(end.unwrap_or(passed.len()));
    let mut read = Vec::new();
    let mut args = options.iter();
    while let Some(arg) = args.next() {
        let mut as_given = vec![arg.clone()];
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) if arg.starts_with("--") => (name, Some(value)),
            // A short option's value may follow it at once.
            _ if arg.starts_with('-') && !arg.starts_with("--") && arg.is_char_boundary(2) => {
                let (name, value) = arg.split_at(2);
                let value = value.strip_prefix('=').unwrap_or(value);
                (name, Some(value).filter(|it| !it.is_empty()))
            }
            _ => (arg.as_str(), None),
        };
        let has_inline_value = value.is_some();
        let mut value = || {
            value.map(str::to_owned).or_else(|| {
                let next = args.next()?;
                as_given.push(next.clone());
                Some(next.clone())
            })
        };
        let set = |settings: &[&str]| -> Vec<String> {
            let each = settings.iter().flat_map(|it| ["-c", it]);
            each.map(str::to_owned).collect()
        };
        let named = |key: &str, value: Option<String>| {
            value.map_or_else(Vec::new, |it| set(&[&format!("{key}={}", json!(it))]))
        };
        let as_settings = match name {
            "--sandbox" | "-s" => named("sandbox_mode", value()),
            "--ask-for-approval" | "-a" => named("approval_policy", value()),
            "--profile" | "-p" => named("profile", Some(value().unwrap_or_default())),
            "-c" | "--config" => value().map_or_else(Vec::new, |it| set(&[&it])),
            "--enable"
            | "--disable"
            | "--forced-login-method"
            | "--log-dir"
            | "--startup-client-info"
            | "--cloud-skills-snapshot"
            | "--code-mode-host" => value().map_or_else(Vec::new, |it| vec![name.to_owned(), it]),
            "--strict-config"
            | "--analytics-default-enabled"
            | "--startup-sign-out"
            | "--startup-oauth"
            | "--print-startup-config"
                if !has_inline_value =>
            {
                vec![name.to_owned()]
            }
            "--search" => set(&[r#"web_search="live""#]),
            "--dangerously-bypass-approvals-and-sandbox" | "--yolo" => set(&[
                r#"approval_policy="never""#,
                r#"sandbox_mode="danger-full-access""#,
            ]),
            "--approve-for-me" => set(&[
                r#"approval_policy="on-request""#,
                r#"approvals_reviewer="auto_review""#,
                r#"sandbox_mode="workspace-write""#,
            ]),
            _ => Vec::new(),
        };
        read.push(Passed {
            as_given,
            as_settings,
        });
    }
    read.extend((!rest.is_empty()).then(|| Passed {
        as_given: rest.to_vec(),
        as_settings: Vec::new(),
    }));
    read
}

fn args(request: &TuiRequest) -> Result<Vec<String>, &'static str> {
    let is_remote = |arg: &String| arg.starts_with("--remote");
    if request
        .passed
        .iter()
        .take_while(|it| *it != "--")
        .any(is_remote)
    {
        return Err(
            "Meridian runs the server that this Codex connects to, so --remote can't be given",
        );
    }
    let read = read_passed(request.passed);
    if read
        .iter()
        .flat_map(Passed::permissions)
        .any(|(key, _)| key == "profile")
    {
        return Err(
            "Codex drops --profile without a word where it connects to a server, as it does here. Give the settings of that \
             profile one by one with -c",
        );
    }
    let session = request.native_id.filter(|_| request.is_resume);
    let session = session.into_iter().flat_map(|id| ["resume", id]);
    let model = request.model.into_iter();
    let model = model.flat_map(|model| ["--model", model]);
    let args = session.chain(model).map(str::to_owned);
    let passed = read
        .into_iter()
        .filter(|it| it.permissions().next().is_none());
    Ok(args.chain(passed.flat_map(|it| it.as_given)).collect())
}

/// What holds the agents of a chat's server to their policy.
#[derive(Debug, Clone, Default)]
pub struct Held {
    pub policy: Policy,
    pub hook: Option<PolicyHook>,
}

/// One connection of a TUI's, with its requests for a thread that aren't answered yet.
#[derive(Debug, Default)]
pub struct TuiLink {
    held_to: Held,
    /// Requests that wait for whether Codex runs our hook where they are to be opened.
    checking: BTreeMap<String, Value>,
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
    /// It isn't an older one.
    begins: bool,
    telling: Telling,
    /// How long a part of what Meridian gives it later may be ([`offer::longest_part`]).
    longest_part: Option<usize>,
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
    pub fn new(held_to: Held) -> Self {
        Self {
            held_to,
            ..Self::default()
        }
    }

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

    /// What the server gets for it: first the question whether it runs our hook, if there is one, and then how the person has configured
    /// Codex.
    pub fn open(&mut self, opening: Opening, telling: Telling) -> String {
        let Opening { id, mut request } = opening;
        policy::add_to(&mut request["params"], &self.held_to.policy);
        // Its `create_thread` tool opens one that the person doesn't go to.
        let by_a_tool = id.as_str().is_some_and(|id| id.starts_with("tui-dynamic-"));
        let asked = Asked {
            is_shown: !by_a_tool,
            begins: !by_a_tool && request["method"] != "thread/resume",
            telling,
            longest_part: None,
        };
        self.asked.insert(id.to_string(), asked);
        if policy::needs_hook(&self.held_to.policy) {
            let params = policy::list_params(&request["params"]["cwd"]);
            // Under the same ID, so that an error answers the TUI's own request.
            let question = json!({ "id": id, "method": policy::LIST, "params": params });
            self.checking.insert(id.to_string(), request);
            return question.to_string();
        }
        self.ask_configuration(&id, request)
    }

    fn ask_configuration(&mut self, id: &Value, request: Value) -> String {
        let params = config_params(&request["params"]["cwd"]);
        let question = json!({ "id": id, "method": "config/read", "params": params });
        self.held.insert(id.to_string(), request);
        question.to_string()
    }

    /// The answer to whether Codex runs our hook. None where nobody asked.
    fn on_checked(&mut self, id: &Value, message: &str) -> Option<Instead> {
        let request = self.checking.remove(&id.to_string())?;
        let answer = serde_json::from_str::<Value>(message).unwrap_or_default();
        let Held { policy, hook } = &self.held_to;
        Some(
            match policy::check(policy, hook.as_ref(), &answer["result"]) {
                Ok(()) => Instead::ToServer(self.ask_configuration(id, request)),
                Err(why) => {
                    self.asked.remove(&id.to_string());
                    Instead::ToTui(refusal(id, &why))
                }
            },
        )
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
    pub fn from_server(&mut self, message: &str, talk: &mut Talk) -> Told {
        let Ok(envelope) = serde_json::from_str::<Envelope>(message) else {
            return Told::default();
        };
        let parse = || serde_json::from_str::<Value>(message).unwrap_or_default();
        match (envelope.id, envelope.method) {
            (Some(id), None) => {
                if let Some(instead) = self.on_checked(&id, message) {
                    return Told {
                        events: Vec::new(),
                        instead: Some(instead),
                    };
                }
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
                    return self.on_opened(&id, message, talk);
                }
                Told {
                    events: Vec::new(),
                    instead: talk.on_answer(&id, message),
                }
            }
            (None, Some(method)) if Talk::is_event(&method) => {
                let event = talk.on_event(&method, &parse()["params"]);
                Told {
                    events: event.into_iter().collect(),
                    instead: None,
                }
            }
            (Some(id), Some(method)) => {
                talk.on_request(&id, &method, message);
                Told::default()
            }
            _ => Told::default(),
        }
    }

    /// The answer to a request that opens a conversation, or that gave one our new instructions.
    fn on_opened(&mut self, id: &Value, message: &str, talk: &mut Talk) -> Told {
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
                events: open(&reply, asked, talk),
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
            events: open(&answer, asked, talk),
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
        if asked.telling.agent.is_some() {
            be_an_agent(&mut request["params"]);
        }
        Some(request.to_string())
    }
}

fn refusal(id: &Value, why: &str) -> String {
    json!({ "id": id, "error": { "code": -32603, "message": why } }).to_string()
}

/// The conversation that this answer opened: not a subagent's, nor one for a title or a side question.
fn opened(reply: &Value) -> Option<&str> {
    let thread = &reply["result"]["thread"];
    let is_subagent = text(thread, "/parentThreadId").is_some();
    let native_id = text(thread, "/id").or(text(reply, "/result/threadId"));
    native_id.filter(|_| !is_subagent && thread["ephemeral"] != true)
}

fn open(reply: &Value, asked: Asked, talk: &mut Talk) -> Vec<HarnessEvent> {
    match opened(reply) {
        Some(native_id) => talk.open(native_id, &reply["result"]["thread"], asked),
        None => Vec::new(),
    }
}
