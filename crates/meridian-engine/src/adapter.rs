//! Which CLIs there are, and all that a host needs to drive one or to open its TUI.

pub use crate::contract::{
    AcpProgram, ChatClient, Connection, HarnessCapabilities, HarnessKind, HttpRequest, HttpServer,
    LaunchError, LaunchPlan, LaunchRequest, NewInstructions, Readiness, SessionMode,
};
pub use crate::fake::FakeLine;
pub use crate::own_files::OwnFiles;
pub use crate::policy::{Approval, HookAnswer, OpenCodeRule, Policy, PolicyHook};
/// What stands in for a person's `~/.gemini` while `agy` runs in a chat.
pub use crate::tui::agy as agy_tui;
/// What goes between Codex's TUI and its server.
pub use crate::tui::codex as codex_tui;
/// The same for OpenCode.
pub use crate::tui::opencode as opencode_tui;
pub use crate::tui::{
    Fate, HookedInstructions, Surroundings, Telling, ToolCaller, TuiConnection, TuiHook, TuiPlan,
    TuiRequest, TuiServer, TuiServerPlan, TuiServerRequest, caller_of_tool, headless_args,
    is_session_saved, own_permissions, plan_tui, plan_tui_server, read_tui_hook, split_permissions,
    takes_new_session_id, tui_add_server, tui_plugin, tui_resumes_by, tui_secret_variable,
    tui_server_port, tui_takes_instructions,
};

use crate::LaunchMode;
use crate::contract::{CliAdapter, Harness};
use crate::policy::{Objection, undecided};
use crate::resolve::plain_path;
use crate::transcript::Conversations;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::path::PathBuf;

/// One list for both, or a CLI could be driven and not be found by its name.
macro_rules! register {
    ($($kind:ident => $harness:expr,)+) => {
        impl HarnessKind {
            /// Those that this build can run.
            pub const ALL: [Self; [$(Self::$kind),+].len()] = [$(Self::$kind),+];

            fn harness(self) -> &'static dyn Harness {
                match self {
                    $(Self::$kind => &$harness,)+
                    Self::Unknown(it) => it,
                }
            }
        }
    };
}

register! {
    Claude => crate::claude::Claude,
    Codex => crate::codex::Codex,
    Agy => crate::agy::Agy,
    Pi => crate::pi::Pi,
    Acp => crate::acp::Acp,
    OpenCode => crate::opencode::OpenCode,
    Fake => crate::fake::Fake,
}

impl HarnessKind {
    /// One that this build can run.
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|it| it.name() == name)
    }

    pub fn name(self) -> &'static str {
        self.harness().name()
    }

    /// What it sets in every shell command: the conversation that the command belongs to. Of a subagent's,
    /// the one that started it.
    pub fn session_variable(self) -> Option<&'static str> {
        self.harness().session_variable()
    }
}

impl HarnessKind {
    pub fn is_known(self) -> bool {
        !matches!(self, Self::Unknown(_))
    }
}

impl Serialize for HarnessKind {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(self.name())
    }
}

impl<'de> Deserialize<'de> for HarnessKind {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let name = String::deserialize(from)?;
        Ok(Self::named(&name).unwrap_or_else(|| Self::Unknown(crate::unknown::named(&name))))
    }
}

pub fn capabilities(kind: HarnessKind) -> HarnessCapabilities {
    kind.harness().capabilities()
}

pub fn plan_launch(request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
    let mut asked = for_cli(request);
    if let Some(maker) = asked.kind.harness().fork_launch(&asked) {
        asked = maker;
    }
    asked.kind.harness().plan_launch(&asked)
}

/// For [`crate::core::Engine`].
pub(crate) fn adapter(request: &LaunchRequest) -> Box<dyn CliAdapter> {
    let mut request = for_cli(request);
    if let Some(maker) = request.kind.harness().fork_launch(&request) {
        request = maker;
    }
    request.kind.harness().adapter(&request)
}

/// With directories that every CLI takes, whatever a host made them of.
pub(crate) fn for_cli(request: &LaunchRequest) -> LaunchRequest {
    LaunchRequest {
        cwd: plain_path(&request.cwd),
        account_dir: request.account_dir.as_deref().map(plain_path),
        own_dir: request.own_dir.as_deref().map(plain_path),
        ..request.clone()
    }
}

/// Where this CLI keeps its conversations, when it is started like this. With their own IDs that names them.
pub fn native_store(kind: HarnessKind, cli: Surroundings) -> Option<PathBuf> {
    kind.harness().store(cli)
}

/// What in its environment says so.
pub fn store_variables(kind: HarnessKind) -> &'static [&'static str] {
    kind.harness().store_variables()
}

/// How to read what it keeps there.
pub fn conversations(kind: HarnessKind) -> Option<&'static Conversations> {
    kind.harness().conversations()
}

/// How many seconds this CLI's provider keeps the prompt cache, where what it is started with says so.
pub fn cache_lifetime(kind: HarnessKind, env: &[(String, String)]) -> Option<u64> {
    let env = env.iter().map(|(name, value)| (name.into(), value.into()));
    kind.harness().cache_lifetime(&env.collect::<Vec<_>>())
}

pub(crate) fn harness(kind: HarnessKind) -> &'static dyn Harness {
    kind.harness()
}

/// Whether a fork on this model, by the harness's name for it, is known to begin without its parent's prompt cache.
pub fn forks_cold(kind: HarnessKind, model: Option<&str>) -> bool {
    kind.harness().forks_cold(model)
}

/// Whether this CLI's agent can be held to this. One that can't runs open.
pub fn holds(kind: HarnessKind, approval: Approval) -> bool {
    kind.harness().holds(approval)
}

/// Whether this CLI's agent can be held to asking before some tools and commands, whatever else it may do unasked.
pub fn asks(kind: HarnessKind) -> bool {
    kind.harness().asks()
}

/// What of a policy an agent isn't held to in this CLI, to be said at its start.
pub fn leaves_open(kind: HarnessKind, policy: &Policy, mode: LaunchMode) -> Vec<String> {
    kind.harness().leaves_open(policy, mode)
}

/// What the program of the hook answers, by the policy and what the CLI told it. None lets the call run. Whatever can't be read
/// refuses it.
pub fn decide(
    kind: HarnessKind,
    policy: &Policy,
    payload: &serde_json::Value,
) -> Option<HookAnswer> {
    let harness = kind.harness();
    let Some(call) = harness.asked_hook(payload) else {
        let why = format!(
            "this Meridian can't read what {} says of it",
            harness.name()
        );
        return Some(cannot_decide(kind, &why));
    };
    Some(match policy.objects(&call)? {
        Objection::Denies(why) => harness.hook_refusal(why),
        Objection::Asks(why) => harness.hook_question(why),
    })
}

/// What it answers where it can't decide.
pub fn cannot_decide(kind: HarnessKind, why: &str) -> HookAnswer {
    kind.harness().hook_refusal(undecided(why))
}

/// Why a spawn's CLI can't be given this message, for whoever sends it. The CLI's adapter refuses it too.
pub fn refuses_message(kind: HarnessKind, text: &str) -> Option<&'static str> {
    kind.harness().refuses_message(text)
}
