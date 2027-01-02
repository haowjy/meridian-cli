//! OpenCode's TUI, the server behind it, and what the requests between the two mean for Meridian.

mod gate;
mod talk;
mod tool;

use super::{
    Instructions, Telling, Tui, TuiConnection, TuiRequest, TuiServer, TuiServerPlan,
    TuiServerRequest,
};
use crate::contract::{Harness, HttpRequest, text};
use crate::opencode::{
    NESTED, OpenCode, PASSWORD_VARIABLE, encoded, instructions, provider_and_model,
};
use crate::policy::Policy;
use serde_json::{Value, json};

pub use crate::opencode::{REST_LIMIT_MS, Rest, Said};
pub use gate::{
    Gate, Gift, Posted, Room, ask_for_active, ask_for_inbox, ask_for_message, give, is_there,
    posted,
};
pub use talk::{Lack, News, Talk};
pub use tool::grant;

const CONFIG_VARIABLE: &str = "OPENCODE_CONFIG_CONTENT";

/// Whose password it is, for the server and for its TUI.
pub const USER: &str = "opencode";

/// It names a new session itself, with the first prompt in it.
impl Tui for OpenCode {
    fn args(&self, request: &TuiRequest) -> Result<Vec<String>, &'static str> {
        let is_elsewhere = |it: &String| {
            let name = it.split('=').next();
            matches!(name, Some("--server" | "--standalone"))
        };
        if request.passed.iter().any(is_elsewhere) {
            return Err(
                "Meridian runs the server that this OpenCode connects to, so --server and --standalone can't be given",
            );
        }
        if request
            .model
            .is_some_and(|it| provider_and_model(it).is_none())
        {
            return Err("OpenCode needs a model with its provider: provider/model");
        }
        let session = request.native_id.filter(|_| request.is_resume);
        let session = session.into_iter().flat_map(|id| ["--session", id]);
        let args = session.map(str::to_owned);
        Ok(args.chain(request.passed.iter().cloned()).collect())
    }

    fn add_server(&self, args: &mut Vec<String>, server: TuiServer, _is_resume: bool) {
        args.splice(0..0, ["--server".to_owned(), server.url.to_owned()]);
    }

    fn instructions(&self) -> Option<Instructions> {
        Some(Instructions::ByServer)
    }

    fn env_remove(&self) -> Vec<&'static str> {
        NESTED.to_vec()
    }

    /// `opencode serve` takes none of them.
    fn headless_args(&self, passed: &[String]) -> (Vec<String>, Vec<String>) {
        (Vec::new(), passed.to_vec())
    }

    fn secret_variable(&self) -> Option<&'static str> {
        Some(PASSWORD_VARIABLE)
    }

    fn server_port(&self, line: &str) -> Option<u16> {
        Some(crate::http::address(line)?.port())
    }
}

/// The TUI has no option for the model of a new conversation. It takes what the configuration says, unless the person or the
/// agent that they chose in it says otherwise.
pub(super) fn server_plan(request: &TuiServerRequest) -> Result<TuiServerPlan, &'static str> {
    let mut variables = request.env.iter();
    let theirs = variables.find(|(name, value)| name == CONFIG_VARIABLE && !value.is_empty());
    let theirs = theirs.map(|(_, value)| value.as_str());
    let config = tool::configured(theirs, request.model, request.meridian).map_err(|_| {
        "OPENCODE_CONFIG_CONTENT can't be read as JSON, and Meridian has to add its tool to what is in it. Take the \
         comments out, or keep it in a file and set OPENCODE_CONFIG to that"
    })?;
    Ok(TuiServerPlan {
        program: OpenCode.name().into(),
        args: ["serve", "--stdio", "--port", "0"]
            .map(str::to_owned)
            .into(),
        env: vec![(CONFIG_VARIABLE, config)],
        env_remove: NESTED.to_vec(),
        connection: TuiConnection::Http {
            password_variable: PASSWORD_VARIABLE,
        },
    })
}

/// What a request of the TUI's means for the conversations that it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FromTui<'a> {
    Pass,
    /// Begins one, which the reply names.
    Begin,
    /// Begins one that has all of this one.
    Copy(&'a str),
    /// Has the agent or the model of this one do something, as far as anybody knows.
    Use {
        native_id: &'a str,
        asks: Asks,
    },
}

/// What the person wants of a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asks {
    /// The body says more. This and a command are all that says where the person is, as the TUI also sends some requests for
    /// the tabs behind.
    Prompt,
    /// It begins a turn, too.
    Command,
    /// To end the turn, to take it back, or to leave a question of the agent's open.
    Stop,
    /// Whether something is permitted. The body says it.
    Answer,
    Other,
}

impl Asks {
    pub fn is_for_a_turn(self) -> bool {
        matches!(self, Self::Prompt | Self::Command)
    }
}

/// The conversation that a request names, unless it only reads there, and what comes after the name.
fn named<'a>(method: &str, path: &'a str) -> Option<(&'a str, Option<&'a str>)> {
    let below = path.strip_prefix("/api/session/");
    let below = below.or_else(|| path.strip_prefix("/api/experimental/session/"));
    let below = below.filter(|_| !matches!(method, "GET" | "HEAD"))?;
    let (native_id, rest) = match below.split_once('/') {
        Some((native_id, rest)) => (native_id, Some(rest)),
        None => (below, None),
    };
    // OpenCode takes no other ID.
    native_id.starts_with("ses").then_some((native_id, rest))
}

/// Whose [`Gate`] a request goes through.
pub fn conversation<'a>(method: &str, path: &'a str) -> Option<&'a str> {
    named(method, path).map(|(native_id, _)| native_id)
}

/// Whatever isn't a read and names a conversation may have its agent or its model do something, a request of a later OpenCode
/// too. Of what does nothing there, only two are let by: to delete one, for which it needn't be taken on first, and to say that it
/// was looked at, which the TUI does by itself for each tab that the person comes past.
pub fn from_tui<'a>(method: &str, path: &'a str) -> FromTui<'a> {
    if let ("POST", "/api/session" | "/api/experimental/session") = (method, path) {
        return FromTui::Begin;
    }
    let Some((native_id, rest)) = named(method, path) else {
        return FromTui::Pass;
    };
    let rest = rest.unwrap_or_default();
    let (first, last) = (rest.split('/').next(), rest.rsplit('/').next());
    let asks = match (method, rest) {
        ("DELETE", "") | (_, "view") => return FromTui::Pass,
        ("POST", "fork") => return FromTui::Copy(native_id),
        ("POST", "prompt") => Asks::Prompt,
        ("POST", "command" | "skill") => Asks::Command,
        ("POST", "interrupt" | "revert/stage") => Asks::Stop,
        ("DELETE", _) if first == Some("form") => Asks::Stop,
        ("POST", _) if (first, last) == (Some("permission"), Some("reply")) => Asks::Answer,
        _ => Asks::Other,
    };
    FromTui::Use { native_id, asks }
}

/// The stream of all that happens in the server.
const EVENTS: &str = "/api/event";

pub fn ask_for_events() -> HttpRequest {
    ask_server(EVENTS)
}

pub fn ask_for_plugins() -> HttpRequest {
    ask_server("/api/plugin")
}

/// Whether a server that has just begun has its models, by what it says to [`ask_for_plugins`]. Plugins bring them, and until
/// all are there the list is empty.
pub fn is_ready(plugins: Said) -> bool {
    !matches!(plugins, Said::Done(Value::Array(plugins)) if plugins.is_empty())
}

/// Whether this opens the built-in terminal. The TUI then has no password with it, but a ticket in the address that it was
/// given for its password. Only OpenCode knows whether that is good.
pub fn has_ticket(method: &str, path: &str, query: Option<&str>) -> bool {
    let id = path.strip_prefix("/api/experimental/persistent-pty/");
    let id = id.and_then(|it| it.strip_suffix("/connect"));
    let mut given = query.unwrap_or_default().split('&');
    method == "GET"
        && id.is_some_and(|it| !it.is_empty() && !it.contains('/'))
        && given.any(|it| it.starts_with("ticket="))
}

/// A session, as OpenCode answers when it is asked for one, or makes one.
pub struct Session {
    pub native_id: String,
    /// Whose agent began it and writes to it, if it is a subagent's.
    pub parent: Option<String>,
    /// The rules the session already holds.
    pub permissions: Option<Value>,
}

pub fn read_session(reply: &Value) -> Option<Session> {
    Some(Session {
        native_id: text(reply, "/data/id")?.to_owned(),
        parent: text(reply, "/data/parentID").map(str::to_owned),
        permissions: reply
            .pointer("/data/permissions")
            .filter(|it| !it.is_null())
            .cloned(),
    })
}

/// The policy as rules of OpenCode's, for [`set_rules`].
pub fn rules(policy: &Policy) -> Vec<Value> {
    crate::opencode::rules(policy)
}

/// Put our rules into the session, unless it already has them.
pub fn set_rules(native_id: &str, held: Option<&Value>, ours: &[Value]) -> Option<HttpRequest> {
    crate::opencode::set_rules(native_id, held, ours, String::new())
}

pub fn ask_for_session(native_id: &str) -> HttpRequest {
    request("GET", native_id, "", None)
}

/// Answered with 204, like the next.
pub fn choose_model(native_id: &str, model: &str) -> Option<HttpRequest> {
    let (provider, model) = provider_and_model(model)?;
    let body = json!({ "model": { "providerID": provider, "id": model } });
    Some(request("POST", native_id, "/model", Some(body)))
}

/// None if the conversation goes by them already.
pub fn instruct(native_id: &str, telling: &Telling) -> Option<HttpRequest> {
    let ours = telling.instructions.as_deref();
    telling
        .is_changed
        .then(|| instructions(native_id, ours, String::new()))
}

fn ask_server(path: &str) -> HttpRequest {
    HttpRequest {
        id: String::new(),
        method: "GET".into(),
        path: path.into(),
        body: None,
    }
}

fn request(method: &str, native_id: &str, rest: &str, body: Option<Value>) -> HttpRequest {
    HttpRequest {
        id: String::new(),
        method: method.into(),
        path: format!("/api/session/{}{rest}", encoded(native_id)),
        body,
    }
}

/// In the form of an error of OpenCode's own, whose message the TUI shows.
pub fn refusal(why: &str) -> Value {
    json!({ "_tag": "InvalidRequestError", "message": why })
}
