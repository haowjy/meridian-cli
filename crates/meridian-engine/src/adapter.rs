//! Which CLIs there are, and all that a host needs to drive one or to open its TUI.

pub use crate::contract::{
    AcpProgram, AdapterStep, CliAdapter, Connection, HarnessCapabilities, HarnessKind, HttpServer,
    LaunchError, LaunchPlan, LaunchRequest, Readiness, SessionMode, StreamState,
};
pub use crate::fake::FakeLine;
pub use crate::tui::{
    ClaudeHook, Conversations, ToolCaller, TuiLink, TuiPlan, TuiRequest, TuiServer, attach_to_tui,
    caller_of_tool, headless_args, is_session_saved, plan_tui, plan_tui_server, read_claude_hook,
    tui_server_port,
};

use crate::contract::Harness;
use crate::resolve::plain_path;

/// One list for both, or a CLI could be driven and not be found by its name.
macro_rules! register {
    ($($kind:ident => $harness:expr,)+) => {
        impl HarnessKind {
            pub const ALL: [Self; [$(Self::$kind),+].len()] = [$(Self::$kind),+];

            fn harness(self) -> &'static dyn Harness {
                match self {
                    $(Self::$kind => &$harness,)+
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
    pub fn name(self) -> &'static str {
        self.harness().name()
    }

    /// What it sets in every shell command: the conversation that the command belongs to. Of a subagent's,
    /// the one that started it.
    pub fn session_variable(self) -> Option<&'static str> {
        self.harness().session_variable()
    }
}

pub fn capabilities(kind: HarnessKind) -> HarnessCapabilities {
    kind.harness().capabilities()
}

pub fn plan_launch(request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
    let request = for_cli(request);
    request.kind.harness().plan_launch(&request)
}

pub fn adapter(request: &LaunchRequest) -> Box<dyn CliAdapter> {
    let request = for_cli(request);
    request.kind.harness().adapter(&request)
}

/// Of the way in that it takes, and with directories that every CLI takes, whatever a host made them of.
fn for_cli(request: &LaunchRequest) -> LaunchRequest {
    let stand_in = request.kind.harness().stand_in(request);
    let request = stand_in.unwrap_or_else(|| request.clone());
    LaunchRequest {
        cwd: plain_path(&request.cwd),
        account_dir: request.account_dir.as_deref().map(plain_path),
        ..request
    }
}

/// Whether this CLI, started with these arguments, may ask before it does something or refuse to.
pub fn may_hold_back(kind: HarnessKind, args: &[String]) -> bool {
    kind.harness().may_hold_back(args)
}

/// How many seconds this CLI's provider keeps the prompt cache, where what it is started with says so.
pub fn cache_lifetime(kind: HarnessKind, env: &[(String, String)]) -> Option<u64> {
    let env = env.iter().map(|(name, value)| (name.into(), value.into()));
    kind.harness().cache_lifetime(&env.collect::<Vec<_>>())
}

/// Whether a fork on this model, by the harness's name for it, is known to begin without its parent's prompt cache.
pub fn forks_cold(kind: HarnessKind, model: Option<&str>) -> bool {
    kind.harness().forks_cold(model)
}

/// Why a spawn's CLI can't be given this message, for whoever sends it. The CLI's adapter refuses it too.
pub fn refuses_message(kind: HarnessKind, text: &str) -> Option<&'static str> {
    kind.harness().refuses_message(text)
}
