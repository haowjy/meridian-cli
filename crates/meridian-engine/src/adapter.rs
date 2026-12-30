//! Which CLIs there are, and all that a host needs to drive one or to open its TUI.

pub use crate::contract::{
    AcpProgram, ChatClient, Connection, HarnessCapabilities, HarnessKind, HttpRequest, HttpServer,
    LaunchError, LaunchPlan, LaunchRequest, NewInstructions, Readiness, SessionMode,
    is_version_from,
};
pub use crate::fake::FakeLine;
pub use crate::own_files::OwnFiles;
pub use crate::sandbox::{
    Approvals, Axis, Carried, Enforcement, EnforcementReport, ExtraRoot, McpServer, MountPoints,
    NetworkPolicy, Opening, RootMode, Sandbox, SandboxPolicy, StandIn, SymlinkPattern, System,
    TEMP_DIR_BYTES, UserSetup, Weakness,
};
/// What stands in for a person's `~/.gemini` while `agy` runs in a chat.
pub use crate::tui::agy as agy_tui;
/// What goes between Codex's TUI and its server.
pub use crate::tui::codex as codex_tui;
/// The same for OpenCode.
pub use crate::tui::opencode as opencode_tui;
pub use crate::tui::{
    Fate, HookedInstructions, Surroundings, Telling, ToolCaller, TuiConnection, TuiHook, TuiPlan,
    TuiRequest, TuiServer, TuiServerPlan, TuiServerRequest, caller_of_tool, headless_args,
    is_session_saved, plan_tui, plan_tui_server, read_tui_hook, takes_new_session_id, tui_plugin,
    tui_resumes_by, tui_secret_variable, tui_server_port, tui_takes_instructions,
};

use crate::contract::{CliAdapter, Harness, ProjectFile};
use crate::resolve::plain_path;
use serde_json::Value;
use std::collections::BTreeSet;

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

pub fn capabilities(kind: HarnessKind) -> HarnessCapabilities {
    kind.harness().capabilities()
}

pub fn plan_launch(request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
    let asked = for_cli(request);
    let harness = asked.kind.harness();
    let mut plan = harness.plan_launch(&asked)?;
    if let Some(maker) = harness.fork_launch(&asked) {
        // The conversation runs in the CLI itself, under the policy, and so the refusals and the report are its own.
        let enforcement = plan.enforcement;
        plan = maker.kind.harness().plan_launch(&maker)?;
        plan.enforcement = enforcement;
    }
    if is_given_up(request) {
        plan.enforcement = Some(EnforcementReport::unsupported(
            "Meridian confines no CLI on Windows",
        ));
    }
    let stand_ins = plan
        .mount_points
        .iter_mut()
        .flat_map(|it| &mut it.stand_ins);
    for stand_in in stand_ins {
        // Any CLI may start in the directory meanwhile, and would stumble over a directory in place of its file.
        let mut files = all_project_files().filter_map(|(name, text)| Some((name, text?)));
        if let Some((_, text)) = files.find(|(name, _)| stand_in.path.ends_with(name)) {
            stand_in.text = Some(text.into());
        }
    }
    Ok(plan)
}

fn all_project_files() -> impl Iterator<Item = ProjectFile> {
    let all = HarnessKind::ALL.iter();
    all.flat_map(|it| it.harness().project_files()).copied()
}

/// What any of the CLIs runs, or reads as settings, of the directory that it starts in: whoever writes one of these decides
/// what the next CLI there does.
pub fn project_files() -> BTreeSet<&'static str> {
    all_project_files().map(|(name, _)| name).collect()
}

/// Whether an agent in this CLI writes wherever another one leads it that can replace one of its roots
/// ([`SandboxPolicy::can_replace`]).
pub fn follows_replaced_roots(kind: HarnessKind, system: System) -> bool {
    kind.harness().follows_replaced_roots(system)
}

/// For [`crate::core::Engine`].
pub(crate) fn adapter(request: &LaunchRequest) -> Box<dyn CliAdapter> {
    let mut request = for_cli(request);
    if let Some(maker) = request.kind.harness().fork_launch(&request) {
        request = maker;
    }
    request.kind.harness().adapter(&request)
}

/// No CLI has a sandbox that holds on Windows, so a policy that asks nobody sets nothing there. One that asks the host
/// needs none.
fn is_given_up(request: &LaunchRequest) -> bool {
    let sandbox = request.sandbox.as_ref();
    let asks_nobody = sandbox.is_some_and(|it| it.policy.approvals == Approvals::Deny);
    request.system == System::Windows && asks_nobody
}

/// With directories that every CLI takes, whatever a host made them of, and with the policy that its module has to hold.
pub(crate) fn for_cli(request: &LaunchRequest) -> LaunchRequest {
    let sandbox = request.sandbox.as_ref().filter(|_| !is_given_up(request));
    let mut sandbox = sandbox.cloned();
    if let Some(Sandbox {
        policy,
        ledger,
        temp_dir,
        ..
    }) = &mut sandbox
    {
        // Even a lock that an agent holds there would stop every launch.
        policy.deny_read.push(ledger.clone());
        policy.deny_write.push(ledger.clone());
        let roots = policy.extra_roots.iter_mut().map(|it| &mut it.real_path);
        let links = policy.allowed_symlink_patterns.iter_mut();
        let paths = roots.chain(links.map(|it| &mut it.base));
        for path in paths
            .chain(&mut policy.deny_read)
            .chain(&mut policy.deny_write)
            .chain([ledger, temp_dir])
        {
            *path = plain_path(path);
        }
    }
    let cwd = plain_path(&request.cwd);
    let task_dir = request.task_dir.as_deref().map(plain_path);
    let has_policy = sandbox.is_some();
    LaunchRequest {
        task_dir: task_dir.filter(|it| !has_policy && !it.starts_with(&cwd)),
        cwd,
        account_dir: request.account_dir.as_deref().map(plain_path),
        own_dir: request.own_dir.as_deref().map(plain_path),
        sandbox,
        ..request.clone()
    }
}

/// Whether this CLI, started with these arguments, may ask before it does something or refuse to.
pub fn may_hold_back(kind: HarnessKind, args: &[String]) -> bool {
    kind.harness().may_hold_back(args)
}

/// Of a permission's detail, what is to be done, on one line. All of it where this CLI has no field for that.
pub fn asked_input(kind: HarnessKind, detail: &Value) -> String {
    let fields = kind.harness().asked_fields().iter();
    let fields = fields.filter_map(|it| detail.get(it).filter(|it| !it.is_null()));
    let fields: Vec<_> = fields.map(Value::to_string).collect();
    match fields.is_empty() {
        true => detail.to_string(),
        false => fields.join(" "),
    }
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

/// Why a spawn's CLI can't be given this message, for whoever sends it. The CLI's adapter refuses it too.
pub fn refuses_message(kind: HarnessKind, text: &str) -> Option<&'static str> {
    kind.harness().refuses_message(text)
}
