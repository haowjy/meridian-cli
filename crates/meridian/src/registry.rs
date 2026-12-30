//! Every operation a client can ask the daemon for: its names, who may ask, and what goes in and comes out.
//! Adding one means a variant of [`ClientRequest`] and a row here, and a test holds the two together.

use crate::limits::{Caller, refused};
use crate::wire::{
    BUILD, ClientRequest, ClientResponse, OperationSchema, OperationSchemas, RemoteScope, refusal,
};
use schemars::JsonSchema;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::io;

/// Who may ask. The daemon holds a request to it before anything is done, as only it knows whose spawns are
/// whose; what follows from the limits of a running process is checked by the operation itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerPolicy {
    Anyone,
    /// Anyone, though only a person with `force`. Everyone else is told this.
    OwnerToForce(&'static str),
    /// A person. Everyone else is told this.
    Owner(&'static str),
    /// One who may start spawns.
    MaySpawn,
    /// Whoever the target is a spawn of, at any depth.
    OwnSpawns,
    /// The target itself too.
    OwnSpawnsOrSelf,
    /// Only the TUI that Meridian started, which the operation itself makes sure of.
    ChatTui,
    /// Another machine's Meridian. What it may have done, the operation itself settles.
    Machine,
}

impl CallerPolicy {
    pub fn name(self) -> &'static str {
        match self {
            Self::Anyone => "anyone",
            Self::OwnerToForce(_) => "owner_to_force",
            Self::Owner(_) => "owner",
            Self::MaySpawn => "may_spawn",
            Self::OwnSpawns => "own_spawns",
            Self::OwnSpawnsOrSelf => "own_spawns_or_self",
            Self::ChatTui => "chat_tui",
            Self::Machine => "machine",
        }
    }

    /// `forced` is the request's `force`. `is_own` says whether the target is a spawn of the caller's. A person's are all of them.
    pub fn check(
        self,
        caller: &Caller,
        target: Option<&str>,
        forced: bool,
        is_own: impl FnOnce(&str) -> io::Result<bool>,
    ) -> io::Result<()> {
        let target = target.unwrap_or_default();
        match self {
            Self::Anyone | Self::ChatTui => Ok(()),
            Self::Machine if caller.machine.is_some() => Ok(()),
            Self::Machine => Err(refused("only another machine's Meridian asks for this")),
            _ if caller.is_owner() => Ok(()),
            Self::OwnerToForce(why) if forced => Err(refused(why)),
            Self::OwnerToForce(_) => Ok(()),
            Self::Owner(why) => Err(refused(why)),
            Self::MaySpawn => caller.may_start(),
            Self::OwnSpawnsOrSelf if caller.handle() == Some(target) => Ok(()),
            Self::OwnSpawns | Self::OwnSpawnsOrSelf => match is_own(target)? {
                true => Ok(()),
                false => Err(refused(format!("{target} isn't one of your spawns"))),
            },
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct OperationSpec {
    /// What it is called everywhere, and on the wire too.
    pub name: &'static str,
    /// What `op` is when this build asks. Older ones know those from before the registry by no other name.
    pub wire_op: &'static str,
    /// The words that ask for it on the command line. One that only Meridian's own programs ask for has none.
    pub cli_command: Option<&'static str>,
    pub remote_scope: RemoteScope,
    pub caller_policy: CallerPolicy,
    /// Asking again without a request key does nothing more.
    pub idempotent: bool,
    /// It changes nothing, so also a caller that may only look asks for it (`Authority::Onlooker`).
    pub only_looks: bool,
    /// The log of the thread it is about decides the answer, so that is read to its end first.
    pub needs_log: bool,
    /// The variants of [`ClientResponse`] that answer it, besides `error`.
    answers: &'static [&'static str],
}

const fn asked_for_by(
    cli_command: &'static str,
    name: &'static str,
    wire_op: &'static str,
    answers: &'static [&'static str],
) -> OperationSpec {
    OperationSpec {
        name,
        wire_op,
        cli_command: Some(cli_command),
        remote_scope: RemoteScope::None,
        caller_policy: CallerPolicy::Anyone,
        idempotent: false,
        only_looks: false,
        needs_log: false,
        answers,
    }
}

const fn internal(
    name: &'static str,
    wire_op: &'static str,
    answers: &'static [&'static str],
) -> OperationSpec {
    OperationSpec {
        cli_command: None,
        ..asked_for_by("", name, wire_op, answers)
    }
}

const PERSON_STARTS_CHATS: CallerPolicy = CallerPolicy::Owner("only a person may start a chat");

const OWNER_CONFIRMS: CallerPolicy = CallerPolicy::Owner(
    "only the user, at a terminal of their own, says whether the variables that a project sets count. Ask them to run \
     `meridian-next config confirm` there",
);

const OWNER_DECIDES_ON_HUBS: CallerPolicy = CallerPolicy::Owner(
    "only this machine's owner, at a shell, says which hub it is in, whom it trusts and whether it takes new work. An \
     agent may run `meridian hub status` and `meridian hub list`",
);

pub static OPERATIONS: &[OperationSpec] = &[
    internal("daemon.ping", "ping", &["pong"])
        .remotely(RemoteScope::Read)
        .looks(),
    asked_for_by("daemon stop", "daemon.stop", "daemon_stop", &["stopping"])
        .by(CallerPolicy::Owner("only a person may stop the daemon"))
        .repeatable(),
    asked_for_by(
        "spawn",
        "spawn.create",
        "spawn.begin",
        &["accepted", "unconfirmed"],
    )
    .by(CallerPolicy::MaySpawn)
    .by_the_log(),
    asked_for_by("spawn show", "spawn.show", "show", &["thread"])
        .remotely(RemoteScope::Read)
        .looks()
        .by_the_log(),
    asked_for_by("spawn wait", "spawn.wait", "wait", &["waited"])
        .remotely(RemoteScope::Read)
        .looks()
        .by_the_log(),
    asked_for_by("spawn wait", "spawn.owed", "spawn.owed", &["owed"]).looks(),
    asked_for_by("spawn list", "spawn.list", "spawn.list", &["threads"])
        .remotely(RemoteScope::Read)
        .looks(),
    asked_for_by("spawn cancel", "spawn.cancel", "cancel", &["done"])
        .by(CallerPolicy::OwnSpawns)
        .remotely(RemoteScope::Control)
        .repeatable(),
    asked_for_by("spawn done", "spawn.done", "done", &["done"])
        .by(CallerPolicy::OwnSpawnsOrSelf)
        .remotely(RemoteScope::Control)
        .by_the_log(),
    // To one of the caller's own spawns it is more than a note, which needs `Control`.
    asked_for_by(
        "message",
        "thread.message",
        "message",
        &["accepted", "held", "unconfirmed"],
    )
    .remotely(RemoteScope::Note)
    .by_the_log(),
    // It only looks, like `spawn show`. What is typed there are requests of their own.
    asked_for_by("attach", "thread.attach", "attach", &["thread", "line"])
        .by(CallerPolicy::OwnSpawns)
        .remotely(RemoteScope::Read)
        .looks()
        .by_the_log(),
    asked_for_by("spawn answer", "thread.answer", "answer", &["done"])
        .by(CallerPolicy::Owner(
            "only a person may answer a permission request. They answer with `meridian-next spawn answer` or `attach`, \
             and unanswered it is declined after 4 minutes",
        ))
        .remotely(RemoteScope::Control)
        .by_the_log(),
    asked_for_by("attach", "thread.interrupt", "interrupt", &["done"])
        .by(CallerPolicy::OwnSpawns)
        .remotely(RemoteScope::Control)
        .by_the_log(),
    asked_for_by("live", "thread.live", "thread.live", &["threads"]).looks(),
    internal("thread.list_summary", "thread.list_summary", &["threads"])
        .remotely(RemoteScope::Read)
        .looks(),
    asked_for_by(
        "chat",
        "chat.start",
        "chat.begin",
        &["chat_launch", "unconfirmed"],
    )
    .by(PERSON_STARTS_CHATS),
    internal("chat.started", "chat_started", &["done"])
        .by(PERSON_STARTS_CHATS)
        .repeatable(),
    internal("chat.exited", "chat_exited", &["chat_exited"])
        .by(PERSON_STARTS_CHATS)
        .repeatable(),
    internal(
        "chat.report_conversation",
        "report_conversation",
        &["conversation_reported"],
    )
    .by(CallerPolicy::ChatTui)
    .repeatable(),
    internal("chat.follow", "chat.follow", &["done"])
        .by(CallerPolicy::ChatTui)
        .repeatable(),
    internal(
        "chat.instructions",
        "chat.instructions",
        &["chat_instructions"],
    )
    .by(CallerPolicy::ChatTui)
    .repeatable(),
    // These two are found by a project's directory, which another machine doesn't know.
    asked_for_by("work list", "work.list", "work.list", &["work"]).looks(),
    asked_for_by("standing", "standing.show", "standing.show", &["standing"]).looks(),
    asked_for_by(
        "config reload",
        "config.reload",
        "config.reload",
        &["config_reloaded"],
    )
    .by(CallerPolicy::OwnerToForce(
        "only a person may have other threads start anew",
    ))
    .repeatable(),
    asked_for_by(
        "config confirm",
        "config.review",
        "config.review",
        &["config_review"],
    )
    .by(OWNER_CONFIRMS)
    .repeatable(),
    asked_for_by(
        "config confirm",
        "config.confirm",
        "config.confirm",
        &["done"],
    )
    .by(OWNER_CONFIRMS)
    .repeatable(),
    asked_for_by(
        "config show",
        "config.show",
        "config.show",
        &["config_shown"],
    )
    .looks(),
    asked_for_by(
        "config get",
        "config.get",
        "config.get",
        &["config_setting"],
    )
    .looks(),
    asked_for_by("schema", "schema.show", "schema.show", &["schemas"]).looks(),
    // Never from another machine, not even to look: whom this one trusts is its owner's to know, here.
    asked_for_by("hub join", "hub.enroll", "hub.enroll", &["hub_enrolled"])
        .by(OWNER_DECIDES_ON_HUBS)
        .repeatable(),
    asked_for_by("hub join", "hub.join", "hub.join", &["hub_status"])
        .by(OWNER_DECIDES_ON_HUBS)
        .repeatable(),
    asked_for_by("hub leave", "hub.leave", "hub.leave", &["hub_left"])
        .by(OWNER_DECIDES_ON_HUBS)
        .repeatable(),
    asked_for_by("hub status", "hub.status", "hub.status", &["hub_status"]).looks(),
    asked_for_by("hub list", "hub.list", "hub.list", &["hub_machines"]).looks(),
    asked_for_by(
        "hub reconnect",
        "hub.reconnect",
        "hub.reconnect",
        &["hub_status"],
    )
    .by(OWNER_DECIDES_ON_HUBS)
    .repeatable(),
    asked_for_by(
        "hub trust",
        "hub.candidate",
        "hub.candidate",
        &["hub_candidate"],
    )
    .by(OWNER_DECIDES_ON_HUBS)
    .repeatable(),
    asked_for_by("hub trust", "hub.trust", "hub.trust", &["hub_trust"])
        .by(OWNER_DECIDES_ON_HUBS)
        .repeatable(),
    asked_for_by("hub trust", "hub.distrust", "hub.distrust", &["hub_trust"])
        .by(OWNER_DECIDES_ON_HUBS)
        .repeatable(),
    asked_for_by("hub drain", "hub.drain", "hub.drain", &["hub_status"])
        .by(OWNER_DECIDES_ON_HUBS)
        .repeatable(),
    asked_for_by(
        "hub drain",
        "hub.cancel_drain",
        "hub.cancel_drain",
        &["hub_status"],
    )
    .by(OWNER_DECIDES_ON_HUBS)
    .repeatable(),
    // What two machines settle about a spawn that one of them runs for the other.
    internal("remote.start", "remote.begin", &["accepted"])
        .by(CallerPolicy::Machine)
        .remotely(RemoteScope::Spawn)
        .repeatable(),
    internal("remote.cancel", "remote.cancel", &["thread"])
        .by(CallerPolicy::Machine)
        .remotely(RemoteScope::Agreed)
        .repeatable(),
    internal("remote.known", "remote.known", &["thread"])
        .by(CallerPolicy::Machine)
        .remotely(RemoteScope::Agreed)
        .repeatable(),
    internal("remote.report", "remote.report", &["done"])
        .by(CallerPolicy::Machine)
        .remotely(RemoteScope::Agreed)
        .repeatable(),
];

/// By any of its names.
pub fn lookup(name: &str) -> Option<&'static OperationSpec> {
    OPERATIONS
        .iter()
        .find(|it| it.name == name || it.wire_op == name)
}

/// All of them, or the one with this name.
pub fn describe(name: Option<&str>) -> Option<OperationSchemas> {
    let operations = match name {
        None => OPERATIONS.iter().map(OperationSpec::describe).collect(),
        Some(name) => vec![lookup(name)?.describe()],
    };
    Some(OperationSchemas {
        build: BUILD.to_owned(),
        operations,
    })
}

impl OperationSpec {
    /// The connection with whoever was to do it was lost, and doing it twice would be something else.
    pub fn unknown_outcome(&self, handle: Option<&str>, program: &str) -> io::Error {
        let what = self.cli_command.unwrap_or("this");
        let mut message = format!(
            "the connection was lost before the answer came, so it isn't known whether `{what}` was done. It isn't sent \
             again."
        );
        if let Some(handle) = handle {
            message += &format!(" To see how it stands: {program} spawn show {handle}");
        }
        refusal(message, Some("outcome_unknown".to_owned()))
    }

    const fn by(self, caller_policy: CallerPolicy) -> Self {
        Self {
            caller_policy,
            ..self
        }
    }

    const fn remotely(self, remote_scope: RemoteScope) -> Self {
        Self {
            remote_scope,
            ..self
        }
    }

    const fn repeatable(self) -> Self {
        Self {
            idempotent: true,
            ..self
        }
    }

    /// It is repeatable too.
    const fn looks(self) -> Self {
        Self {
            only_looks: true,
            ..self.repeatable()
        }
    }

    const fn by_the_log(self) -> Self {
        Self {
            needs_log: true,
            ..self
        }
    }

    pub fn input_schema(&self) -> Value {
        variants_of::<ClientRequest>(|it| it["properties"]["op"]["const"] == self.wire_op)
    }

    pub fn output_schema(&self) -> Value {
        variants_of::<ClientResponse>(|it| {
            // One without fields is only its name.
            let name = it["const"].as_str();
            let fields = it["properties"].as_object();
            let name = name.or_else(|| fields?.keys().next().map(String::as_str));
            name.is_some_and(|name| self.answers.contains(&name) || name == "error")
        })
    }

    fn describe(&self) -> OperationSchema {
        OperationSchema {
            name: self.name.to_owned(),
            wire_op: self.wire_op.to_owned(),
            cli_command: self.cli_command.map(str::to_owned),
            internal: self.cli_command.is_none(),
            remote_scope: self.remote_scope,
            caller_policy: self.caller_policy.name().to_owned(),
            idempotent: self.idempotent,
            input: self.input_schema(),
            output: self.output_schema(),
        }
    }
}

/// The schema of an enum with only these of its variants, and the definitions that those use.
fn variants_of<T: JsonSchema>(is_wanted: impl Fn(&Value) -> bool) -> Value {
    let mut schema = schemars::schema_for!(T).to_value();
    let definitions = schema["$defs"].take();
    let Value::Array(variants) = schema["oneOf"].take() else {
        return Value::Null;
    };
    // All that are only a name come as one.
    let mut variants: Vec<_> = variants
        .into_iter()
        .flat_map(|variant| match variant["enum"].as_array() {
            Some(names) => names.iter().map(|name| json!({ "const": name })).collect(),
            None => vec![variant],
        })
        .collect();
    variants.retain(is_wanted);
    let mut schema = match variants.len() {
        1 => variants.remove(0),
        _ => json!({ "oneOf": variants }),
    };
    let mut used = BTreeSet::new();
    let mut unread = vec![schema.clone()];
    while let Some(part) = unread.pop() {
        for name in references(&part) {
            // Only the first time, as two may use each other.
            if used.insert(name.clone()) {
                unread.push(definitions[&name].clone());
            }
        }
    }
    if !used.is_empty() {
        let used = used.into_iter().map(|name| {
            let definition = definitions[&name].clone();
            (name, definition)
        });
        schema["$defs"] = Value::Object(used.collect::<Map<_, _>>());
    }
    schema["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    schema
}

fn references(schema: &Value) -> Vec<String> {
    match schema {
        Value::Object(fields) => {
            let own = fields.get("$ref").and_then(Value::as_str);
            let own = own.and_then(|it| it.strip_prefix("#/$defs/"));
            let below = fields.values().flat_map(references);
            own.map(str::to_owned).into_iter().chain(below).collect()
        }
        Value::Array(items) => items.iter().flat_map(references).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Another machine may never decide, or even see, whom this one trusts.
    #[test]
    fn no_other_machine_asks_about_hubs() {
        let mut rows = OPERATIONS.iter().filter(|it| it.name.starts_with("hub."));
        assert!(rows.clone().count() > 0);
        assert!(rows.all(|it| it.remote_scope == RemoteScope::None));
    }

    /// Whoever starts something without having read all of it leaves out what a newer build asked for.
    #[test]
    fn no_start_with_something_unknown_is_read() {
        let task = json!({"prompt": "x"});
        let new = json!({"args": []});
        let limits = json!({"may_spawn": true, "remaining_depth": 1});
        let herdr = json!({"kind": "herdr", "id": "x"});
        let continued = json!({"handle": "p1", "args": []});
        let starts = [
            json!({"op": "spawn.begin", "task": task, "env": [], "from": {"new": new}}),
            json!({"op": "spawn.begin", "task": task, "env": [], "from": {"continued": continued}}),
            json!({"op": "chat.begin", "args": [], "terminal": {"kind": "plain"}}),
            json!({"op": "chat.begin", "args": [], "terminal": herdr}),
            json!({"op": "remote.begin", "handle": "p1", "task": task, "spawn": new, "limits": limits}),
        ];
        let read = |start: &Value| serde_json::from_value::<ClientRequest>(start.clone());
        let parts = [
            "",
            "/task",
            "/from/new",
            "/from/continued",
            "/spawn",
            "/limits",
            "/terminal",
        ];
        let mut tried = 0;
        for start in starts {
            read(&start).unwrap();
            for part in parts {
                let mut newer = start.clone();
                if let Some(place) = newer.pointer_mut(part) {
                    place["unheard_of"] = json!(true);
                    let why = read(&newer).unwrap_err().to_string();
                    assert!(
                        why.starts_with("unknown field `unheard_of`"),
                        "{part}: {why}"
                    );
                    tried += 1;
                }
            }
        }
        assert_eq!(tried, 14);
    }

    /// Every variant of the request has its row and every row its variant, and each is read by both names
    /// and says the same again.
    #[test]
    fn every_request_has_its_operation() {
        let schema = schemars::schema_for!(ClientRequest).to_value();
        let variants = schema["oneOf"].as_array().unwrap();
        let ops = variants.iter().map(|it| &it["properties"]["op"]["const"]);
        let mut ops: Vec<_> = ops.map(|it| it.as_str().unwrap()).collect();
        let mut rows: Vec<_> = OPERATIONS.iter().map(|it| it.wire_op).collect();
        ops.sort();
        rows.sort();
        assert_eq!(ops, rows);

        let samples = json!([
            {"op": "ping"},
            {"op": "spawn.begin", "task": {"prompt": "x"}, "env": [], "from":
                {"new": {"args": [], "cwd": "/", "harness": "claude"}}},
            {"op": "chat.begin", "args": [], "task_dir": "/", "terminal": {"kind": "plain"}},
            {"op": "chat_started", "handle": "c1", "proc_num": 1},
            {"op": "chat_exited", "handle": "c1", "proc_num": 1, "code": 0},
            {"op": "report_conversation", "native_id": "x", "shown": true},
            {"op": "chat.follow"},
            {"op": "chat.instructions", "native_id": "x"},
            {"op": "show", "handle": "p1"},
            {"op": "wait", "handle": "p1", "assignment": "x"},
            {"op": "spawn.owed"},
            {"op": "attach", "handle": "p1"},
            {"op": "message", "handle": "p1", "text": "x", "may_join": true, "env": []},
            {"op": "answer", "handle": "p1", "request_id": "x", "allow": true},
            {"op": "interrupt", "handle": "p1"},
            {"op": "cancel", "handle": "p1"},
            {"op": "done", "handle": "p1"},
            {"op": "daemon_stop"},
            {"op": "thread.live", "machine": "x", "refresh": true},
            {"op": "spawn.list", "view": "active", "limit": 5},
            {"op": "thread.list_summary"},
            {"op": "work.list", "done": true},
            {"op": "standing.show", "work": "x"},
            {"op": "config.reload", "force": true},
            {"op": "config.review", "project_root": "/"},
            {"op": "config.confirm", "place": "/", "seen": "x", "counts": true},
            {"op": "config.show", "all": true},
            {"op": "config.get", "key": "x"},
            {"op": "schema.show", "op_name": "x"},
            {"op": "hub.enroll", "url": "x", "token": "x", "ca_cert": "/x"},
            {"op": "hub.join", "url": "x", "hub_id": "x"},
            {"op": "hub.leave"},
            {"op": "hub.status"},
            {"op": "hub.list"},
            {"op": "hub.reconnect"},
            {"op": "hub.candidate", "machine": "x", "replace": true},
            {"op": "hub.trust", "machine": "x", "name": "x", "fingerprint": "x", "replace": true},
            {"op": "hub.distrust", "machine": "x"},
            {"op": "hub.drain", "retire_at": 1},
            {"op": "hub.cancel_drain"},
        ]);
        let between_machines = json!([
            {"op": "remote.begin", "handle": "p1", "project": "x", "limits": null, "task": {"prompt": "x"},
                "spawn": {"args": [], "cwd": "."}},
            {"op": "remote.cancel", "start": "x"},
            {"op": "remote.known", "start": "x"},
            {"op": "remote.report", "handle": "p1", "start": "x", "state": {
                "handle": "p2", "assignment": "x", "status": "ok", "report": "x", "unfinished_text": "", "ended": true,
                "permissions": [], "waiting_for": [], "undelivered": [], "leftovers": [],
                "leftovers_may_be_incomplete": false, "cursor": {"proc_num": 1, "line": 1}}},
        ]);
        let samples = [samples, between_machines].map(|it| it.as_array().unwrap().clone());
        let samples = samples.concat();
        assert_eq!(samples.len(), OPERATIONS.len());
        for sample in samples {
            let mut sample = sample.clone();
            let request: ClientRequest = serde_json::from_value(sample.clone()).unwrap();
            let spec = lookup(request.wire_op()).unwrap();
            assert_eq!(sample["op"], spec.wire_op);
            let written = serde_json::to_value(&request).unwrap();
            for (field, value) in sample.as_object().unwrap() {
                // What a part leaves out is written with its default.
                let is_part = value.is_object();
                assert!(is_part || written[field] == *value, "{} {field}", spec.name);
            }
            sample["op"] = json!(spec.name);
            let renamed: ClientRequest = serde_json::from_value(sample).unwrap();
            assert_eq!(serde_json::to_value(renamed).unwrap(), written);
            assert!(spec.input_schema().is_object(), "{}", spec.name);
            let outputs = spec.output_schema()["oneOf"].as_array().map_or(1, Vec::len);
            assert_eq!(outputs, spec.answers.len() + 1, "{}", spec.name);
        }
    }
}
