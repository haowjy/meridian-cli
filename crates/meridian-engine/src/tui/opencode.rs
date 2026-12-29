//! OpenCode's TUI, the server behind it, and what the requests between the two mean for Meridian.

use super::{
    Instructions, Telling, Tui, TuiConnection, TuiRequest, TuiServerPlan, TuiServerRequest,
};
use crate::contract::{Harness, HttpRequest, text};
use crate::opencode::{
    CONFIG_VARIABLE, NESTED, OpenCode, PASSWORD_VARIABLE, encoded, instructions, provider_and_model,
};
use serde_json::{Value, json};

pub use crate::opencode::{REST_LIMIT_MS, Rest, Said};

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
        let server = request.server.into_iter();
        let server = server.flat_map(|server| ["--server", server.url]);
        let session = request.native_id.filter(|_| request.is_resume);
        let session = session.into_iter().flat_map(|id| ["--session", id]);
        let args = server.chain(session).map(str::to_owned);
        Ok(args.chain(request.passed.iter().cloned()).collect())
    }

    fn instructions(&self) -> Option<Instructions> {
        Some(Instructions::ByServer)
    }

    fn env_remove(&self) -> Vec<&'static str> {
        NESTED.to_vec()
    }

    /// `opencode serve` takes none of them.
    fn headless_args(&self, _passed: &[String]) -> Vec<String> {
        Vec::new()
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
    let mut env = Vec::new();
    if let Some(model) = request.model {
        if request.variables.contains(&CONFIG_VARIABLE) {
            return Err(
                "OPENCODE_CONFIG_CONTENT is set, and Meridian tells OpenCode the model by it. Leave out one of the two",
            );
        }
        env.push((CONFIG_VARIABLE, json!({ "model": model }).to_string()));
    }
    Ok(TuiServerPlan {
        program: OpenCode.name().into(),
        args: ["serve", "--stdio", "--port", "0"]
            .map(str::to_owned)
            .into(),
        env,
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
        /// The person writes to it, so this is where they are. No other request says that, as the TUI also sends some for the
        /// tabs behind.
        is_prompt: bool,
    },
}

/// Whatever isn't a read and names a conversation may have its agent or its model do something, a request of a later OpenCode
/// too. Of what does nothing there, only two are let by: to delete one, for which it needn't be taken on first, and to say that it
/// was looked at, which the TUI does by itself for each tab that the person comes past.
pub fn from_tui<'a>(method: &str, path: &'a str) -> FromTui<'a> {
    let below = path.strip_prefix("/api/session");
    let below = below.or_else(|| path.strip_prefix("/api/experimental/session"));
    if (method, below) == ("POST", Some("")) {
        return FromTui::Begin;
    }
    let mut parts = below.unwrap_or_default().split('/').skip(1);
    // OpenCode takes no other ID.
    let Some(native_id) = parts.next().filter(|it| it.starts_with("ses")) else {
        return FromTui::Pass;
    };
    match (method, parts.next(), parts.next()) {
        ("GET" | "HEAD", ..) | ("DELETE", None, _) | (_, Some("view"), None) => FromTui::Pass,
        ("POST", Some("fork"), None) => FromTui::Copy(native_id),
        (_, action, rest) => FromTui::Use {
            native_id,
            is_prompt: matches!((action, rest), (Some("prompt" | "command" | "skill"), None)),
        },
    }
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
    /// Another one's agent began it and writes to it.
    pub is_subagent: bool,
}

pub fn read_session(reply: &Value) -> Option<Session> {
    Some(Session {
        native_id: text(reply, "/data/id")?.to_owned(),
        is_subagent: text(reply, "/data/parentID").is_some(),
    })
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
