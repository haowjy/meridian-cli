//! Every setting Meridian has, and how files that set it are read together. No I/O: `load.rs` reads
//! the files. `KEY_CATALOG` alone says what a key takes, who may set it, how layers combine and when
//! a change applies; the typed `MeridianConfig` is read out of the merged result.
//!
//! **Where a `[context.*]` path leads is decided by `schema::place_context`** and nowhere else. The user's own may
//! lead anywhere, a project's only to what is below its root, and one in a clone only to what is in that clone.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use mars_schema::agent::EffortRequest;
use meridian_engine::adapter::Approval;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use toml::{Table, Value};

use crate::limits::is_meridians;

/// When a valid change takes effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApplyTier {
    Live,
    NextSpawn,
    Restart,
}

/// Which files may set a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConfigScope {
    UserOnly,
    /// Each of these is judged by what a clone could do with it, in `JUDGED` in `tests/config.rs`.
    Project,
    /// From the committed `meridian.toml` only as its owner has agreed to it (`daemon/confirmed.rs`). Until then it is read into
    /// [`Merged::project_env`] and [`Merged::project_folders`].
    Agreed,
}

/// What a higher layer does to a lower one's value. The user's value always replaces the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MergeOp {
    Replace,
    Min,
    Union,
    /// The value that comes first in the key's `Choice`.
    Strictest,
    /// Entries of a table are kept side by side, and one set twice is replaced.
    MergeByKey,
}

/// Who reads a key, and so whose `MERIDIAN_*` variable can override it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReadBy {
    Client,
    Launch,
    Daemon,
}

/// What of a key only a person is shown. Everyone else may be an agent, and so may whoever reads its output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Secrecy {
    Open,
    /// It holds a secret, or whom to write to.
    Value,
    /// The key too: a URL in it may have a token in it.
    Name,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueKind {
    Bool,
    Integer {
        min: i64,
        max: i64,
    },
    /// A count that older builds let go below zero, meaning zero.
    FlooredCount,
    Text,
    /// Text that may be empty and is kept as written.
    RawText,
    /// Goes into the names of files.
    Id,
    /// For `Strictest`, strictest first.
    Choice(&'static [&'static str]),
    TextList,
    /// Made absolute: `~` is the home and a relative one starts at its file's directory.
    Path,
    PathList,
    Hooks,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DefaultValue {
    Unset,
    Bool(bool),
    Integer(i64),
    Text(&'static str),
    List(&'static [&'static str]),
    /// One `notify` row for each notification event.
    NotifyHooks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Convert {
    Same,
    /// From any number to whole seconds, rounded up and at least 1.
    Seconds,
    MinutesToSeconds,
    Not,
}

/// An older name that works for one more minor release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Alias {
    pub key: &'static str,
    pub convert: Convert,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConfigKeyMeta {
    /// A part in angle brackets stands for any name.
    pub key: &'static str,
    pub kind: ValueKind,
    pub default: DefaultValue,
    pub scope: ConfigScope,
    pub merge: MergeOp,
    pub tier: ApplyTier,
    pub read_by: ReadBy,
    pub env_var: Option<&'static str>,
    pub secrecy: Secrecy,
    /// When one file sets several, the first wins.
    pub deprecated_aliases: &'static [Alias],
}

impl ConfigKeyMeta {
    const fn env(mut self, variable: &'static str) -> Self {
        self.env_var = Some(variable);
        self
    }

    const fn secret(mut self, secrecy: Secrecy) -> Self {
        self.secrecy = secrecy;
        self
    }

    const fn merged(mut self, merge: MergeOp) -> Self {
        self.merge = merge;
        self
    }

    const fn aliases(mut self, aliases: &'static [Alias]) -> Self {
        self.deprecated_aliases = aliases;
        self
    }
}

const fn key(
    key: &'static str,
    kind: ValueKind,
    default: DefaultValue,
    scope: ConfigScope,
    tier: ApplyTier,
    read_by: ReadBy,
) -> ConfigKeyMeta {
    ConfigKeyMeta {
        key,
        kind,
        default,
        scope,
        merge: MergeOp::Replace,
        tier,
        read_by,
        env_var: None,
        secrecy: Secrecy::Open,
        deprecated_aliases: &[],
    }
}

const fn same(key: &'static str) -> Alias {
    Alias {
        key,
        convert: Convert::Same,
    }
}

const fn seconds(key: &'static str) -> Alias {
    Alias {
        key,
        convert: Convert::Seconds,
    }
}

const fn minutes(key: &'static str) -> Alias {
    Alias {
        key,
        convert: Convert::MinutesToSeconds,
    }
}

const fn not(key: &'static str) -> Alias {
    Alias {
        key,
        convert: Convert::Not,
    }
}

use ApplyTier::{Live, NextSpawn, Restart};
use ConfigScope::{Agreed, Project, UserOnly};
use MergeOp::{MergeByKey, Min, Strictest, Union};
use ReadBy::{Client, Daemon, Launch};
use ValueKind::{Bool, Choice, FlooredCount, Id, Integer, PathList, RawText, Text, TextList};

const UNSET: DefaultValue = DefaultValue::Unset;
const TRUE: DefaultValue = DefaultValue::Bool(true);
const FALSE: DefaultValue = DefaultValue::Bool(false);
const EMPTY: DefaultValue = DefaultValue::List(&[]);

const fn number(value: i64) -> DefaultValue {
    DefaultValue::Integer(value)
}

const fn text(value: &'static str) -> DefaultValue {
    DefaultValue::Text(value)
}

/// Small enough that a time that far ahead still exists.
const LONGEST: i64 = u32::MAX as i64;
const COUNT: ValueKind = Integer {
    min: 0,
    max: LONGEST,
};
const POSITIVE: ValueKind = Integer {
    min: 1,
    max: LONGEST,
};
const DAYS: ValueKind = Integer {
    min: -1,
    max: i32::MAX as i64,
};
/// What a harness does by default is unknown, so that is the widest.
const SANDBOX: ValueKind = Choice(&[
    "read-only",
    "workspace-write",
    "danger-full-access",
    "default",
]);
const APPROVAL: ValueKind = Choice(&["confirm", "auto", "never", "default"]);
const ACCESS: ValueKind = Choice(&["ro", "rw"]);
const WAKE: ValueKind = Choice(&["warm", "always", "never"]);
const EFFORT: ValueKind = Choice(EffortRequest::VALUES);

// One line for each key, as in the design's tables.
#[rustfmt::skip]
pub const KEY_CATALOG: &[ConfigKeyMeta] = &[
    key("project.id", Id, UNSET, Project, Restart, Daemon),
    // Spawning and interactive primaries.
    key("spawn.max_depth", COUNT, number(3), Project, NextSpawn, Launch)
        .merged(Min)
        .env("MERIDIAN_MAX_DEPTH")
        .aliases(&[same("defaults.max_depth"), same("max_depth")]),
    key("spawn.auto_bg", Bool, TRUE, Project, NextSpawn, Launch).env("MERIDIAN_SPAWN_AUTO_BG"),
    key("spawn.builtin_agents", Bool, TRUE, Project, NextSpawn, Launch).env("MERIDIAN_SPAWN_BUILTIN_AGENTS"),
    key("spawn.deny_headless", TextList, EMPTY, Project, NextSpawn, Launch)
        .merged(Union)
        .env("MERIDIAN_SPAWN_DENY_HEADLESS")
        .aliases(&[same("spawn.deny_headless_harnesses")]),
    key("primary.agent", Text, UNSET, Project, Restart, Launch).env("MERIDIAN_AGENT"),
    key("primary.account", Text, UNSET, Project, Restart, Launch).env("MERIDIAN_PRIMARY_ACCOUNT"),
    key("primary.effort", EFFORT, UNSET, Project, NextSpawn, Launch).env("MERIDIAN_EFFORT"),
    key("primary.sandbox", SANDBOX, UNSET, Project, Restart, Launch).merged(Strictest).env("MERIDIAN_SANDBOX"),
    key("primary.approval", APPROVAL, UNSET, Project, Restart, Launch).merged(Strictest).env("MERIDIAN_APPROVAL"),
    key("primary.auto_update", Choice(&["sync", "upgrade", "off"]), text("sync"), Project, NextSpawn, Client)
        .env("MERIDIAN_PRIMARY_AUTO_UPDATE"),
    // Mars has these now, and Meridian's count only where Mars leaves them out (`MOVED_TO_MARS`).
    key("primary.autocompact", Integer { min: 1000, max: LONGEST, }, UNSET, Project, Restart, Launch),
    key("primary.autocompact_pct", Integer { min: 1, max: 100 }, UNSET, Project, Restart, Launch),
    // Timeouts.
    key("timeouts.kill_grace_seconds", POSITIVE, number(5), Project, Live, Daemon)
        .aliases(&[minutes("timeouts.kill_grace_minutes"), minutes("kill_grace_minutes")]),
    key("timeouts.startup_seconds", POSITIVE, number(300), Project, Live, Launch)
        .env("MERIDIAN_STARTUP_SECONDS")
        .aliases(&[minutes("timeouts.startup_minutes"), minutes("timeouts.startup_timeout_minutes"), minutes("startup_timeout_minutes")]),
    key("timeouts.wait_seconds", POSITIVE, number(1800), Project, Live, Client)
        .env("MERIDIAN_WAIT_SECONDS")
        .aliases(&[minutes("timeouts.wait_minutes"), minutes("timeouts.wait_timeout_minutes"), minutes("wait_timeout_minutes")]),
    key("timeouts.child_idle_seconds", POSITIVE, number(1800), Project, Live, Daemon)
        .aliases(&[seconds("timeouts.resident_deadline_seconds"), seconds("resident_deadline_seconds")]),
    key("timeouts.remote_unreachable_seconds", POSITIVE, number(600), Project, Live, Daemon),
    // Idle and the prompt cache.
    key("idle.enabled", Bool, TRUE, Project, Live, Daemon),
    key("idle.ttl_seconds", POSITIVE, UNSET, Project, Live, Daemon),
    key("idle.push_seconds", COUNT, number(60), Project, Live, Daemon),
    key("idle.long_turn_seconds", COUNT, number(120), Project, Live, Daemon),
    key("idle.quick_turn_push_seconds", POSITIVE, number(600), Project, Live, Daemon),
    key("idle.warn_minutes", COUNT, number(10), Project, Live, Daemon),
    key("idle.warn_email", Bool, TRUE, Project, Live, Daemon),
    key("idle.late_fire_tolerance_seconds", COUNT, number(120), Project, Live, Daemon),
    key("idle.wake", WAKE, text("warm"), Project, Live, Daemon),
    key("idle.keepwarm", Bool, FALSE, Project, Live, Daemon),
    key("idle.keepwarm_pings", FlooredCount, number(3), Project, Live, Daemon),
    key("idle.state_reminder", Bool, TRUE, Project, Live, Daemon),
    key("idle.compact_min_tokens", COUNT, number(100_000), Project, Live, Daemon),
    key("idle.min_warm_tokens", COUNT, number(100_000), Project, Live, Daemon),
    key("harness.<id>.idle.enabled", Bool, UNSET, Project, Live, Daemon).merged(MergeByKey),
    key("harness.<id>.idle.ttl_seconds", POSITIVE, UNSET, Project, Live, Daemon).merged(MergeByKey),
    key("harness.<id>.idle.wake", WAKE, UNSET, Project, Live, Daemon).merged(MergeByKey),
    key("harness.<id>.idle.warn_minutes", COUNT, UNSET, Project, Live, Daemon).merged(MergeByKey),
    key("harness.<id>.idle.keepwarm", Bool, UNSET, Project, Live, Daemon).merged(MergeByKey),
    key("harness.<id>.idle.keepwarm_pings", FlooredCount, UNSET, Project, Live, Daemon).merged(MergeByKey),
    key("harness.<id>.idle.state_reminder", Bool, UNSET, Project, Live, Daemon).merged(MergeByKey),
    key("harness.<id>.idle.compact_min_tokens", COUNT, UNSET, Project, Live, Daemon).merged(MergeByKey),
    key("harness.<id>.idle.min_warm_tokens", COUNT, UNSET, Project, Live, Daemon).merged(MergeByKey),
    // Notifications and hooks.
    key("notify.push_backend", Text, text("ntfy"), UserOnly, Live, Daemon),
    key("notify.email_backend", Text, text("gmail"), UserOnly, Live, Daemon),
    key("notify.include_messages", Bool, TRUE, UserOnly, Live, Daemon),
    key("notify.ntfy_server", Text, text("https://ntfy.sh"), UserOnly, Live, Daemon).secret(Secrecy::Value),
    key("notify.ntfy_topic", Text, UNSET, UserOnly, Live, Daemon).secret(Secrecy::Value),
    key("notify.email_to", Text, UNSET, UserOnly, Live, Daemon).secret(Secrecy::Value),
    key("notify.email_from", Text, UNSET, UserOnly, Live, Daemon).secret(Secrecy::Value),
    key("notify.smtp_user", Text, UNSET, UserOnly, Live, Daemon).secret(Secrecy::Value),
    key("notify.smtp_host", Text, text("smtp.gmail.com"), UserOnly, Live, Daemon).secret(Secrecy::Value),
    key("notify.smtp_port", Integer { min: 1, max: 65535 }, number(587), UserOnly, Live, Daemon).secret(Secrecy::Value),
    key("notify.smtp_password_file", ValueKind::Path, UNSET, UserOnly, Live, Daemon).secret(Secrecy::Value),
    key("hooks", ValueKind::Hooks, DefaultValue::NotifyHooks, UserOnly, Live, Daemon).merged(MergeByKey).secret(Secrecy::Value),
    // Accounts and harnesses.
    key("accounts.<name>.harness", Text, UNSET, UserOnly, Restart, Launch).merged(MergeByKey),
    key("accounts.<name>.dir", ValueKind::Path, UNSET, UserOnly, Restart, Launch).merged(MergeByKey),
    key("harness.<id>.allow_native_subagents", Bool, UNSET, UserOnly, Restart, Launch)
        .aliases(&[same("harness.<id>.allow_builtin_agents")]),
    key("harness.agy.custom_agent", Bool, TRUE, Project, Restart, Launch)
        .env("MERIDIAN_HARNESS_AGY_CUSTOM_AGENT"),
    key("harness.pi.load_all_extensions", Bool, FALSE, UserOnly, Restart, Launch)
        .env("MERIDIAN_PI_LOAD_ALL_EXTENSIONS")
        .aliases(&[same("harness.pi.load_all_pi_extensions")]),
    key("harness.pi.extra_extension_paths", PathList, EMPTY, UserOnly, Restart, Launch),
    key("harness.pi.managed_bash", Bool, TRUE, Project, Restart, Launch)
        .env("MERIDIAN_PI_MANAGED_BASH")
        .aliases(&[not("harness.pi.disable_managed_bash"), same("harness.pi.background_tasks.enabled")]),
    // Output, state, environment, directories and integrations.
    key("output.format", Choice(&["text", "json"]), text("text"), Project, Live, Client).env("MERIDIAN_FORMAT"),
    key("state.retention_days", DAYS, number(30), UserOnly, Live, Daemon).aliases(&[same("retention_days")]),
    key("state.adhoc_retention_days", DAYS, number(30), UserOnly, Live, Daemon),
    key("environment.ignore_direnv", Bool, FALSE, UserOnly, Restart, Launch).env("MERIDIAN_IGNORE_DIRENV"),
    key("env.<name>", RawText, UNSET, Agreed, Restart, Launch).merged(MergeByKey).secret(Secrecy::Value),
    key("context.<name>.source", Choice(&["local", "git"]), UNSET, Project, Restart, Launch).merged(MergeByKey),
    key("context.<name>.path", Text, UNSET, Project, Restart, Launch).merged(MergeByKey),
    key("context.<name>.archive", Text, UNSET, Project, Restart, Launch).merged(MergeByKey),
    key("context.<name>.remote", Text, UNSET, Project, Restart, Launch).merged(MergeByKey).secret(Secrecy::Value),
    key("context.<name>.autosync", Bool, UNSET, Project, Live, Daemon).merged(MergeByKey),
    // Or a repository could make a directory writable that the user gave read-only.
    key("context.<name>.access", ACCESS, UNSET, Project, Restart, Launch).merged(Strictest),
    key("workspace.<name>.path", ValueKind::Path, UNSET, Agreed, Restart, Launch).merged(MergeByKey),
    key("workspace.<name>.access", ACCESS, UNSET, Project, Restart, Launch).merged(Strictest),
    key("message.people", TextList, UNSET, UserOnly, Live, Daemon),
    key("inbox.router.model", Text, UNSET, UserOnly, NextSpawn, Launch).merged(MergeByKey),
    key("inbox.router.harness", Text, UNSET, UserOnly, NextSpawn, Launch).merged(MergeByKey),
    key("inbox.router.effort", EFFORT, UNSET, UserOnly, NextSpawn, Launch).merged(MergeByKey),
    key("statusline.segments", TextList, DefaultValue::List(&["model", "context", "quota", "cache", "agent", "meridian_id", "work", "branch"]), UserOnly, Live, Client),
    key("git.<url>", ValueKind::Path, UNSET, UserOnly, Live, Daemon).merged(MergeByKey).secret(Secrecy::Name),
    // The central hub.
    key("hub.url", Text, UNSET, UserOnly, Live, Daemon).secret(Secrecy::Value),
    key("hub.hub_id", Text, UNSET, UserOnly, Live, Daemon),
    key("hub.ca_cert", ValueKind::Path, UNSET, UserOnly, Live, Daemon),
    key("hub.kind", Choice(&["machine", "sandbox"]), text("machine"), UserOnly, Restart, Daemon),
    key("hub.tags", TextList, EMPTY, UserOnly, Live, Daemon),
    key("hub.remote_access", Choice(&["full", "read-only", "off"]), text("full"), UserOnly, Live, Daemon),
    key("hub.sandbox_may_spawn", Bool, FALSE, UserOnly, Live, Daemon),
];

/// Defaults of a key with a name in it.
const NAMED_DEFAULTS: &[(&str, i64)] = &[
    ("harness.agy.idle.warn_minutes", 5),
    ("harness.agy.idle.compact_min_tokens", 200_000),
];

/// Still read for one minor release, where Mars has nothing to say.
const MOVED_TO_MARS: &[&str] = &["primary.autocompact", "primary.autocompact_pct"];

/// What Python Meridian had and this has no use for, with everything below it.
const REMOVED_KEYS: &[&str] = &[
    "timeouts.guardrail_minutes",
    "timeouts.guardrail_timeout_minutes",
    "guardrail_timeout_minutes",
    "timeouts.pi_child_wave_timeout_seconds",
    "pi_child_wave_timeout_seconds",
    "timeouts.pi_task_ping_interval_seconds",
    "pi_task_ping_interval_seconds",
    "timeouts.resident_poll_seconds",
    "resident_poll_seconds",
    "timeouts.resident_rearm_budget",
    "resident_rearm_budget",
    "spawn.skill_delivery",
    "experimental.skill_delivery",
    "spawn.default_wait_yield_seconds",
    "spawn.min_wait_yield_seconds",
    "harness.<id>.wait_yield_seconds",
    "harness.<id>.spawn_watch",
    "harness.opencode.version",
    "output.show",
    "output.verbosity",
    "primary.timeout",
    "work",
];

const NOTIFICATION_EVENTS: &[&str] = &[
    "notify.your_turn",
    "notify.cache_expiring",
    "notify.needs_permission",
    "notify.manual",
];
const HOOK_EVENTS: &[&str] = &[
    "spawn.created",
    "spawn.started",
    "spawn.finished",
    "work.created",
    "work.activated",
    "work.done",
    "notify.your_turn",
    "notify.cache_expiring",
    "notify.needs_permission",
    "notify.manual",
    "inbox.received",
];

// ---- The typed configuration ----

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeridianConfig {
    #[serde(default)]
    pub project: ProjectConfig,
    pub spawn: SpawnConfig,
    pub primary: PrimaryConfig,
    pub timeouts: TimeoutsConfig,
    pub idle: IdleConfig,
    pub notify: NotifyConfig,
    pub hooks: Vec<HookRow>,
    #[serde(default)]
    pub accounts: BTreeMap<String, AccountConfig>,
    pub harness: BTreeMap<String, HarnessConfig>,
    pub output: OutputConfig,
    pub state: StateConfig,
    pub environment: EnvironmentConfig,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub context: BTreeMap<String, ContextConfig>,
    #[serde(default)]
    pub workspace: BTreeMap<String, WorkspaceConfig>,
    #[serde(default)]
    pub message: MessageConfig,
    #[serde(default)]
    pub inbox: InboxConfig,
    pub statusline: StatuslineConfig,
    #[serde(default)]
    pub git: BTreeMap<String, PathBuf>,
    pub hub: HubConfig,
}

impl MeridianConfig {
    /// `[idle]` with what this harness has of its own, which `typed` has put together.
    pub fn idle_for(&self, harness: &str) -> &IdleConfig {
        let own = self.harness.get(harness);
        own.map_or(&self.idle, |own| &own.idle)
    }
}

/// Use `ProjectIdentity`, which also says what a project without an ID is called.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    pub id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpawnConfig {
    pub max_depth: u32,
    pub auto_bg: bool,
    pub builtin_agents: bool,
    pub deny_headless: Vec<String>,
}

impl SpawnConfig {
    pub fn denies_headless(&self, harness: &str) -> bool {
        let mut denied = self.deny_headless.iter();
        denied.any(|it| it.eq_ignore_ascii_case(harness))
    }
}

/// Defaults of interactive chats only.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrimaryConfig {
    pub agent: Option<String>,
    /// May name an account this machine doesn't have. Refuse the launch then: it must not go to another.
    pub account: Option<String>,
    pub effort: Option<EffortRequest>,
    pub sandbox: Option<Sandbox>,
    #[serde(default, deserialize_with = "approval")]
    pub approval: Option<Approval>,
    pub auto_update: AutoUpdate,
    pub autocompact: Option<u64>,
    pub autocompact_pct: Option<u8>,
}

/// Strictest first, `Default` being unknown. Python Meridian holds its chats to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Sandbox {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
    Default,
}

/// By the names of [`APPROVAL`].
fn approval<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Option<Approval>, D::Error> {
    Ok(Approval::named(&String::deserialize(from)?))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AutoUpdate {
    Sync,
    Upgrade,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeoutsConfig {
    pub kill_grace_seconds: u64,
    pub startup_seconds: u64,
    pub wait_seconds: u64,
    pub child_idle_seconds: u64,
    pub remote_unreachable_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdleConfig {
    pub enabled: bool,
    /// Counts only where the harness or model doesn't say how long its cache lives.
    pub ttl_seconds: Option<u64>,
    pub push_seconds: u64,
    pub long_turn_seconds: u64,
    pub quick_turn_push_seconds: u64,
    pub warn_minutes: u64,
    pub warn_email: bool,
    pub late_fire_tolerance_seconds: u64,
    pub wake: WakePolicy,
    pub keepwarm: bool,
    pub keepwarm_pings: u32,
    pub state_reminder: bool,
    pub compact_min_tokens: u64,
    pub min_warm_tokens: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WakePolicy {
    Warm,
    Always,
    Never,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotifyConfig {
    pub push_backend: String,
    pub email_backend: String,
    pub include_messages: bool,
    pub ntfy_server: String,
    pub ntfy_topic: Option<String>,
    pub email_to: Option<String>,
    pub email_from: Option<String>,
    pub smtp_user: Option<String>,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_password_file: Option<PathBuf>,
}

/// One hook for one event. A name and an event together occur once.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookRow {
    pub name: String,
    pub event: String,
    #[serde(flatten)]
    pub action: HookAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u32>,
    /// A number and one of `smhd`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval: Option<String>,
    pub enabled: bool,
    pub priority: i64,
    pub require_serial: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when: Option<HookWhen>,
    #[serde(default)]
    pub options: Table,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HookAction {
    Command(String),
    Builtin(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookWhen {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountConfig {
    pub harness: String,
    pub dir: PathBuf,
}

/// The last four are set for the one harness that has them, and `None` for every other.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessConfig {
    /// Complete: what it leaves out is as in `[idle]`. Read it with `MeridianConfig::idle_for`.
    pub idle: IdleConfig,
    #[serde(default)]
    pub allow_native_subagents: bool,
    pub custom_agent: Option<bool>,
    pub load_all_extensions: Option<bool>,
    pub extra_extension_paths: Option<Vec<PathBuf>>,
    pub managed_bash: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputConfig {
    pub format: OutputFormat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputFormat {
    Text,
    Json,
}

/// -1 keeps everything.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateConfig {
    pub retention_days: i32,
    pub adhoc_retention_days: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentConfig {
    pub ignore_direnv: bool,
}

/// `path` and `archive` are as written, and only `place_context` says where they lead.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextConfig {
    #[serde(default)]
    pub source: ContextSource,
    pub path: Option<String>,
    pub archive: Option<String>,
    pub remote: Option<String>,
    pub autosync: Option<bool>,
    #[serde(default)]
    pub access: Access,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContextSource {
    #[default]
    Local,
    Git,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Access {
    Ro,
    #[default]
    Rw,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceConfig {
    /// Absent while only its access is set, as beside a project's own that its owner hasn't agreed to.
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub access: Access,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageConfig {
    pub people: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InboxConfig {
    pub router: RouterConfig,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouterConfig {
    pub model: Option<String>,
    pub harness: Option<String>,
    pub effort: Option<EffortRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatuslineConfig {
    pub segments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubConfig {
    pub url: Option<String>,
    /// The hash of the hub's key, and all that pins it.
    pub hub_id: Option<String>,
    pub ca_cert: Option<PathBuf>,
    pub kind: HubKind,
    pub tags: Vec<String>,
    pub remote_access: RemoteAccess,
    /// Whether an agent on a machine that joined as a sandbox may start any here, within what `remote_access` allows.
    pub sandbox_may_spawn: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HubKind {
    Machine,
    /// Lives as long as its container and never speaks for the owner.
    Sandbox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RemoteAccess {
    Full,
    ReadOnly,
    Off,
}

/// Which project a directory is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectIdentity {
    pub id: String,
    /// The ID comes from the committed `meridian.toml`, so it means the same project on every
    /// machine. One that isn't shared only names a directory here: never compare it across machines.
    pub shared: bool,
}

// ---- Reading layers together ----

/// Lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Layer {
    Default,
    User,
    Project,
    Local,
    /// The file of one command's `--config`, trusted no more than a project's.
    Request,
}

impl Layer {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::User => "user",
            Self::Project => "project",
            Self::Local => "local",
            Self::Request => "request",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileSource {
    pub layer: Layer,
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LayerInput {
    pub source: FileSource,
    pub table: Table,
}

/// What reading paths takes.
pub struct Places<'a> {
    /// Its real path.
    pub project_root: Option<&'a Path>,
    /// The operating system's home, for `~`.
    pub os_home: Option<&'a Path>,
    /// The path with its links followed, as far as it exists. `None` when nobody can say.
    pub real_path: &'a dyn Fn(&Path) -> Option<PathBuf>,
}

/// Something in a file that has no effect, or won't have much longer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigWarning {
    pub code: &'static str,
    pub key: String,
    pub path: Option<PathBuf>,
    pub message: String,
}

/// Why a file can't be used. Whoever asks for something is told, so it never holds a value that isn't one of a
/// few known words, nor a key that may be secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigProblem {
    /// Empty when it is about the whole file.
    pub key: String,
    pub path: Option<PathBuf>,
    pub message: String,
}

impl fmt::Display for ConfigProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(path) = &self.path {
            write!(f, "{}: ", path.display())?;
        }
        if !self.key.is_empty() {
            write!(f, "`{}`: ", self.key)?;
        }
        f.write_str(&self.message)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Merged {
    pub config: MeridianConfig,
    /// Every key that has a value, defaults included.
    pub values: BTreeMap<String, Value>,
    /// Where each came from: all that had a say for `min`, `union` and `strictest`, else the last.
    pub provenance: BTreeMap<String, Vec<FileSource>>,
    pub warnings: Vec<ConfigWarning>,
    /// `[env]` of the project's `meridian.toml`, which is in none of the others.
    pub project_env: BTreeMap<String, String>,
    /// The same of the folders that it names, `workspace.<name>` and `context.<name>`: each one's path. A context is here only where it is
    /// in a clone, which is outside of the project. It stays in `config` too, for display.
    pub project_folders: BTreeMap<String, String>,
}

type KeyPath = Vec<String>;

struct Setting {
    meta: &'static ConfigKeyMeta,
    value: Value,
    sources: Vec<FileSource>,
}

/// Read layers together, lowest first. The defaults are always below them.
pub fn merge(layers: &[LayerInput], places: &Places) -> Result<Merged, Vec<ConfigProblem>> {
    let mut reader = Reader {
        places,
        warnings: Vec::new(),
        problems: Vec::new(),
    };
    let read: Vec<_> = layers
        .iter()
        .map(|layer| (&layer.source, reader.read(layer)))
        .collect();

    let mut settings = defaults();
    let (mut project_env, mut project_folders) = (BTreeMap::new(), BTreeMap::new());
    for (source, values) in &read {
        for (path, (meta, value)) in values {
            if meta.scope == Agreed && source.layer == Layer::Project {
                let text = value.as_str().expect("a variable is text, as a path is");
                match path[0].as_str() {
                    "env" => project_env.insert(path[1].clone(), text.to_owned()),
                    _ => project_folders.insert(format!("workspace.{}", path[1]), text.to_owned()),
                };
                continue;
            }
            if source.layer != Layer::User && leads_outside(path, value, &read, places) {
                let message =
                    "leads outside the project, which only your own config may do; ignored";
                reader.warn("context_outside_project", path, source, message);
                continue;
            }
            match settings.get_mut(path) {
                Some(setting) => setting.put(value.clone(), source),
                None => {
                    let setting = Setting {
                        meta,
                        value: value.clone(),
                        sources: vec![(*source).clone()],
                    };
                    settings.insert(path.clone(), setting);
                }
            }
        }
    }

    let read = settings.iter().map(|(path, it)| (&path[..], &it.value));
    let config = match typed(read) {
        Ok(config) => config,
        Err(problem) => {
            if reader.problems.is_empty() {
                reader.problems.push(problem);
            }
            return Err(reader.problems);
        }
    };
    if !reader.problems.is_empty() {
        return Err(reader.problems);
    }

    if let Some(account) = &config.primary.account
        && !config.accounts.contains_key(account)
    {
        let path = ["primary", "account"].map(String::from);
        let source = settings[&path[..]].sources[0].clone();
        let message = format!("no account `{account}` in your config's [accounts]");
        reader.warn("unknown_account", &path, &source, message);
    }

    for (name, context) in &config.context {
        let is_projects = ["source", "path", "archive", "remote"].iter().any(|field| {
            let key = ["context", name, field].map(str::to_owned);
            let source = settings.get(&key[..]).and_then(|it| it.sources.last());
            source.is_some_and(|it| it.layer == Layer::Project)
        });
        if let Some(remote) = context.clone_remote().filter(|_| is_projects) {
            // Without a path it is the whole clone.
            let path = context.path.as_deref().unwrap_or(".");
            let places = [path].into_iter().chain(context.archive.as_deref());
            let places: Vec<_> = places.collect();
            let folder = format!("{} in {remote}", places.join(" and "));
            project_folders.insert(format!("context.{name}"), folder);
        }
    }

    let mut values = BTreeMap::new();
    let mut provenance = BTreeMap::new();
    for (path, setting) in settings {
        let key = render_key(&path);
        values.insert(key.clone(), setting.value);
        provenance.insert(key, setting.sources);
    }
    Ok(Merged {
        config,
        values,
        provenance,
        warnings: reader.warnings,
        project_env,
        project_folders,
    })
}

/// Here alone a harness's `[idle]` gets what it leaves out.
fn typed<'a>(
    values: impl Iterator<Item = (&'a [String], &'a Value)>,
) -> Result<MeridianConfig, ConfigProblem> {
    let mut table = Table::new();
    for (path, value) in values {
        insert(&mut table, path, value.clone());
    }
    let shared = table.get("idle").and_then(Value::as_table).cloned();
    let harnesses = table.get_mut("harness").and_then(Value::as_table_mut);
    for (_, harness) in harnesses.into_iter().flatten() {
        let own = harness.as_table_mut().map(|harness| {
            let own = harness.entry("idle");
            own.or_insert_with(|| Table::new().into())
        });
        let Some(Value::Table(own)) = own else {
            continue;
        };
        for (field, value) in shared.iter().flatten() {
            own.entry(field.clone()).or_insert_with(|| value.clone());
        }
    }
    table.try_into().map_err(|error| ConfigProblem {
        key: String::new(),
        path: None,
        // It shows no source line, as this table was never text.
        message: error.to_string().trim().replace('\n', " "),
    })
}

/// By its key, such as `spawn.max_depth`.
type Values = BTreeMap<String, Value>;

/// The values with what `MERIDIAN_*` variables make of them, for the keys that this reader reads, or `None`
/// when there is no such variable. An agent can set them too, so without `is_owner` those of the user's own
/// keys don't count.
pub fn with_variables(
    values: &Values,
    read_by: ReadBy,
    is_owner: bool,
    variable: impl Fn(&str) -> Option<String>,
) -> Result<Option<(MeridianConfig, Values)>, ConfigProblem> {
    let is_read = |meta: &&ConfigKeyMeta| {
        meta.read_by == read_by && (is_owner || meta.scope != ConfigScope::UserOnly)
    };
    let mut changed = None;
    for meta in KEY_CATALOG.iter().filter(is_read) {
        let Some((name, text)) = meta.env_var.and_then(|name| Some((name, variable(name)?))) else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        let problem = |message| ConfigProblem {
            key: name.to_owned(),
            path: None,
            message,
        };
        let value = from_variable(meta.kind, text.trim()).map_err(problem)?;
        let values = changed.get_or_insert_with(|| values.clone());
        let value = match values.get(meta.key) {
            Some(lower) => merge_value(meta, lower, value),
            None => value,
        };
        values.insert(meta.key.to_owned(), value);
    }
    let Some(values) = changed else {
        return Ok(None);
    };
    let paths: Vec<_> = values.keys().filter_map(|key| parse_key(key)).collect();
    let config = typed(paths.iter().map(Vec::as_slice).zip(values.values()))?;
    Ok(Some((config, values)))
}

fn from_variable(kind: ValueKind, text: &str) -> Result<Value, String> {
    let value = match kind {
        Bool => match text.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => true.into(),
            "false" | "0" | "no" | "off" => false.into(),
            _ => return Err("expected true or false".into()),
        },
        Integer { .. } | FlooredCount => match text.parse::<i64>() {
            Ok(number) => number.into(),
            Err(_) => return Err("expected a whole number".into()),
        },
        TextList => {
            let items = text.split(',').map(str::trim).filter(|it| !it.is_empty());
            items.map(Value::from).collect::<Vec<_>>().into()
        }
        _ => text.into(),
    };
    // Of no kind that is about a file's place.
    checked(kind, &value, |path| Ok(path.into()))
}

impl Setting {
    fn put(&mut self, value: Value, source: &FileSource) {
        let from_user = source.layer == Layer::User;
        if self.meta.kind == ValueKind::Hooks {
            self.value = merge_hooks(&self.value, value);
        } else if from_user {
            self.value = value;
        } else {
            self.value = merge_value(self.meta, &self.value, value);
        }
        let has_one_source = matches!(self.meta.merge, MergeOp::Replace | MergeOp::MergeByKey);
        let is_default = self.sources[0].layer == Layer::Default;
        if from_user || has_one_source || self.meta.merge == MergeOp::Union && is_default {
            self.sources.clear();
        }
        self.sources.push(source.clone());
    }
}

/// Both values are of the key's kind.
fn merge_value(meta: &ConfigKeyMeta, lower: &Value, higher: Value) -> Value {
    match meta.merge {
        MergeOp::Replace | MergeOp::MergeByKey => higher,
        MergeOp::Min => Value::from(lower.as_integer().min(higher.as_integer()).unwrap_or(0)),
        MergeOp::Union => {
            let mut all = lower.as_array().cloned().unwrap_or_default();
            for item in higher.as_array().into_iter().flatten() {
                if !all.contains(item) {
                    all.push(item.clone());
                }
            }
            Value::Array(all)
        }
        MergeOp::Strictest => {
            let ValueKind::Choice(strictest_first) = meta.kind else {
                return higher;
            };
            let rank = |value: &Value| {
                let word = value.as_str();
                strictest_first
                    .iter()
                    .position(|known| Some(*known) == word)
            };
            if rank(lower) <= rank(&higher) {
                lower.clone()
            } else {
                higher
            }
        }
    }
}

/// A row replaces the one with its name and event.
fn merge_hooks(lower: &Value, higher: Value) -> Value {
    let same = |a: &Value, b: &Value| {
        ["name", "event"]
            .iter()
            .all(|field| a.get(field) == b.get(field))
    };
    let mut rows = lower.as_array().cloned().unwrap_or_default();
    for row in higher.as_array().into_iter().flatten() {
        rows.retain(|earlier| !same(earlier, row));
        rows.push(row.clone());
    }
    Value::Array(rows)
}

fn defaults() -> BTreeMap<KeyPath, Setting> {
    let source = || {
        vec![FileSource {
            layer: Layer::Default,
            path: None,
        }]
    };
    let mut settings = BTreeMap::new();
    for meta in KEY_CATALOG {
        let Some(value) = default_value(meta.default) else {
            continue;
        };
        let path = meta.key.split('.').map(String::from).collect();
        let sources = source();
        settings.insert(
            path,
            Setting {
                meta,
                value,
                sources,
            },
        );
    }
    for (key, value) in NAMED_DEFAULTS {
        let path: KeyPath = key.split('.').map(String::from).collect();
        if let Found::Key(meta, _) = find(&path) {
            let sources = source();
            let value = Value::from(*value);
            settings.insert(
                path,
                Setting {
                    meta,
                    value,
                    sources,
                },
            );
        }
    }
    settings
}

fn default_value(default: DefaultValue) -> Option<Value> {
    Some(match default {
        DefaultValue::Unset => return None,
        DefaultValue::Bool(value) => value.into(),
        DefaultValue::Integer(value) => value.into(),
        DefaultValue::Text(value) => value.into(),
        DefaultValue::List(values) => Value::from(values.to_vec()),
        DefaultValue::NotifyHooks => {
            let rows = NOTIFICATION_EVENTS.iter().map(|event| {
                let mut row = Table::new();
                row.insert("name".into(), "notify".into());
                row.insert("event".into(), (*event).into());
                row.insert("builtin".into(), "notify".into());
                row.insert("enabled".into(), true.into());
                row.insert("priority".into(), 0.into());
                row.insert("require_serial".into(), false.into());
                row.insert("options".into(), Table::new().into());
                Value::Table(row)
            });
            Value::Array(rows.collect())
        }
    })
}

fn insert(table: &mut Table, path: &[String], value: Value) {
    match path {
        [] => {}
        [last] => {
            table.insert(last.clone(), value);
        }
        [first, rest @ ..] => {
            let section = table
                .entry(first.clone())
                .or_insert_with(|| Table::new().into());
            if let Value::Table(section) = section {
                insert(section, rest, value);
            }
        }
    }
}

// ---- Reading one layer ----

type LayerValues = BTreeMap<KeyPath, (&'static ConfigKeyMeta, Value)>;

struct Reader<'a> {
    places: &'a Places<'a>,
    warnings: Vec<ConfigWarning>,
    problems: Vec<ConfigProblem>,
}

impl Reader<'_> {
    fn warn(
        &mut self,
        code: &'static str,
        path: &[String],
        source: &FileSource,
        message: impl Into<String>,
    ) {
        self.warnings.push(ConfigWarning {
            code,
            key: render_key(path),
            path: source.path.clone(),
            message: message.into(),
        });
    }

    fn problem(&mut self, path: &[String], source: &FileSource, message: impl Into<String>) {
        let key = match find(path) {
            Found::Key(meta, _) if meta.secrecy == Secrecy::Name => meta.key.to_owned(),
            _ => render_key(path),
        };
        self.problems.push(ConfigProblem {
            key,
            path: source.path.clone(),
            message: message.into(),
        });
    }

    fn read(&mut self, layer: &LayerInput) -> LayerValues {
        // By key, and by which of its names is used: 0 is the present one.
        let mut found = BTreeMap::new();
        self.walk(&layer.source, &layer.table, &mut Vec::new(), &mut found);

        let mut values: LayerValues = BTreeMap::new();
        for ((path, place), (meta, value)) in &found {
            let is_named_now = found.contains_key(&(path.clone(), 0));
            match values.get_mut(path) {
                // `disable_managed_bash = true` and `background_tasks.enabled = false` each turn it
                // off, whatever the other says.
                Some((_, Value::Boolean(kept))) if !is_named_now => {
                    *kept &= value.as_bool() == Some(true);
                }
                Some(_) => {
                    let older = meta.deprecated_aliases[place - 1].key;
                    let message = format!("`{older}` is set too, and doesn't count");
                    self.warn("deprecated_key", path, &layer.source, message);
                }
                None => {
                    values.insert(path.clone(), (meta, value.clone()));
                }
            }
        }
        values
    }

    fn walk(
        &mut self,
        source: &FileSource,
        table: &Table,
        above: &mut KeyPath,
        found: &mut BTreeMap<(KeyPath, usize), (&'static ConfigKeyMeta, Value)>,
    ) {
        for (name, value) in table {
            above.push(name.clone());
            match find(above) {
                Found::Key(meta, alias) => {
                    let path = canonical(meta, above);
                    if let Some(value) = self.take(source, meta, alias, above, &path, value) {
                        let place = alias.map_or(0, |(place, _)| place + 1);
                        found.insert((path, place), (meta, value));
                    }
                }
                Found::Removed => {
                    let message = "has no effect any more; delete it";
                    self.warn("deprecated_removed", above, source, message);
                }
                Found::Section => match value {
                    Value::Table(section) => self.walk(source, section, above, found),
                    other => {
                        let message = format!("expected a table, got {}", other.type_str());
                        self.problem(above, source, message);
                    }
                },
                Found::Unknown => {
                    self.warn("unknown_key", above, source, "is no setting; ignored");
                }
            }
            above.pop();
        }
    }

    /// The value to use, unless this file may not set it or it is wrong.
    fn take(
        &mut self,
        source: &FileSource,
        meta: &'static ConfigKeyMeta,
        alias: Option<(usize, &'static Alias)>,
        written: &[String],
        path: &[String],
        value: &Value,
    ) -> Option<Value> {
        let layer = source.layer;
        if meta.scope == UserOnly && layer != Layer::User {
            let message = "is read only from your own config.toml; ignored here";
            self.warn("ignored_user_only", written, source, message);
            return None;
        }
        let may_be_here = match meta.scope {
            Agreed => layer != Layer::Request,
            UserOnly | Project => true,
        };
        if !may_be_here {
            let message = "is read only from meridian.local.toml and your own config.toml; ignored here, since an agent can \
                           change this file. Move it to one of those";
            let code = match path[0].as_str() {
                "env" => "ignored_env",
                _ => "ignored_workspace",
            };
            self.warn(code, written, source, message);
            return None;
        }
        // Anywhere else it would give one ID to many projects.
        if meta.kind == Id && layer != Layer::Project {
            let message = "is read only from the project's meridian.toml; ignored here";
            self.warn("ignored_project_id", written, source, message);
            return None;
        }
        if path[0] == "env" && is_meridians(&path[1]) {
            let message = "is one of Meridian's own variables, which no agent gets from here; set it where you start \
                           meridian-next";
            self.warn("ignored_env", written, source, message);
            return None;
        }
        // Older builds passed over these without a word.
        if path[0] == "env" && !value.is_str() {
            self.warn(
                "ignored_env",
                written,
                source,
                "isn't text; put it in quotes",
            );
            return None;
        }
        if let Some((_, alias)) = alias {
            let message = format!(
                "is now `{}`{}",
                render_key(path),
                match alias.convert {
                    Convert::Same | Convert::Seconds => "",
                    Convert::MinutesToSeconds => ", in seconds",
                    Convert::Not => ", with the opposite value",
                }
            );
            self.warn("deprecated_key", written, source, message);
        }
        if MOVED_TO_MARS.contains(&meta.key) {
            let message =
                "belongs in mars.toml, under [models.<alias>]; used only where Mars has none";
            self.warn("moved_to_mars", written, source, message);
        }
        let convert = alias.map_or(Convert::Same, |(_, alias)| alias.convert);
        let read = converted(convert, value).and_then(|value| {
            if meta.kind == ValueKind::Hooks {
                self.hooks(source, &value)
            } else {
                checked(meta.kind, &value, |path| self.absolute(source, path))
            }
        });
        match read {
            Ok(value) => Some(value),
            Err(message) => {
                self.problem(written, source, message);
                None
            }
        }
    }

    fn absolute(&self, source: &FileSource, path: &str) -> Result<Value, String> {
        let written = Path::new(path);
        let absolute = match (written.strip_prefix("~"), self.places.os_home) {
            (Ok(rest), Some(home)) => home.join(rest),
            (Ok(_), None) => return Err("starts with `~`, but there is no home directory".into()),
            (Err(_), _) => match source.path.as_deref().and_then(Path::parent) {
                Some(directory) => directory.join(written),
                None => written.to_owned(),
            },
        };
        let text = absolute.into_os_string().into_string();
        text.map(Value::from)
            .map_err(|_| "is in a directory whose name isn't Unicode".into())
    }

    /// Each row, once for each event it is for.
    fn hooks(&mut self, source: &FileSource, value: &Value) -> Result<Value, String> {
        let Some(written) = value.as_array() else {
            return Err("expected rows of [[hooks]]".into());
        };
        let mut rows = Value::Array(Vec::new());
        for (index, row) in written.iter().enumerate() {
            let path = vec!["hooks".to_owned(), (index + 1).to_string()];
            let wrong = |message: String| format!("row {}: {message}", index + 1);
            let row: WrittenHook = row
                .clone()
                .try_into()
                .map_err(|error: toml::de::Error| wrong(error.message().to_owned()))?;
            if row.builtin.as_deref() == Some("git-autosync") {
                let message = "`git-autosync` was removed; delete this row";
                self.warn("deprecated_removed", &path, source, message);
                continue;
            }
            for name in row.unknown.keys() {
                let mut path = path.clone();
                path.push(name.clone());
                self.warn("unknown_key", &path, source, "is no setting; ignored");
            }
            let resolved = row.resolved().map_err(wrong)?;
            rows = merge_hooks(&rows, resolved);
        }
        Ok(rows)
    }
}

fn checked(
    kind: ValueKind,
    value: &Value,
    absolute: impl Fn(&str) -> Result<Value, String>,
) -> Result<Value, String> {
    let expected = |what: &str| Err(format!("expected {what}, got {}", value.type_str()));
    let words = |value: &Value| {
        let word = value
            .as_str()
            .map(str::trim)
            .filter(|word| !word.is_empty());
        word.map(str::to_owned)
    };
    match kind {
        Bool if value.is_bool() => Ok(value.clone()),
        Bool => expected("true or false"),
        Integer { min, max } => match value.as_integer() {
            Some(number) if (min..=max).contains(&number) => Ok(number.into()),
            Some(number) => Err(format!("expected {min} to {max}, got {number}")),
            None => expected("a whole number"),
        },
        FlooredCount => match value.as_integer() {
            Some(number) => Ok(number.clamp(0, LONGEST).into()),
            None => expected("a whole number"),
        },
        RawText if value.is_str() => Ok(value.clone()),
        RawText => expected("text"),
        Text => words(value).map_or_else(|| expected("text that isn't empty"), |s| Ok(s.into())),
        Id => match words(value) {
            Some(id) if id.starts_with(RESERVED) => Err(format!(
                "`{RESERVED}` starts the IDs of folders that have none of their own: choose another one"
            )),
            Some(id) if is_file_name(&id) => Ok(id.into()),
            _ => Err("expected letters, digits, `-`, `_` and `.`, not starting with `.`".into()),
        },
        Choice(known) => {
            let word = words(value).unwrap_or_default();
            let word = match word.as_str() {
                // As the design and as older builds spell them.
                "full-access" if known.contains(&"danger-full-access") => "danger-full-access",
                "yolo" if known.contains(&"never") && known.contains(&"confirm") => "never",
                word => word,
            };
            if known.contains(&word) {
                Ok(word.into())
            } else {
                Err(format!("expected one of {}", known.join(", ")))
            }
        }
        TextList | PathList => {
            let items = value.as_array().map(|items| items.iter().map(words));
            let Some(items) = items.and_then(|items| items.collect::<Option<Vec<_>>>()) else {
                return expected("a list of texts that aren't empty");
            };
            let items = items.into_iter().map(|item| match kind {
                PathList => absolute(&item),
                _ => Ok(item.into()),
            });
            items.collect::<Result<Vec<Value>, _>>().map(Value::Array)
        }
        ValueKind::Path => match words(value) {
            Some(path) => absolute(&path),
            None => expected("a path"),
        },
        ValueKind::Hooks => expected("rows of [[hooks]]"),
    }
}

/// A row as a person writes it.
#[derive(Deserialize)]
struct WrittenHook {
    name: Option<String>,
    event: Option<String>,
    command: Option<String>,
    builtin: Option<String>,
    timeout_secs: Option<u32>,
    interval: Option<String>,
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default)]
    priority: i64,
    #[serde(default)]
    require_serial: bool,
    when: Option<HookWhen>,
    #[serde(default)]
    options: Table,
    #[serde(flatten)]
    unknown: Table,
}

fn yes() -> bool {
    true
}

impl WrittenHook {
    fn resolved(self) -> Result<Value, String> {
        let (name, action) = match (self.command, self.builtin) {
            (Some(command), None) if !command.trim().is_empty() => {
                let name = self.name.ok_or("a command needs a `name`")?;
                (name, HookAction::Command(command))
            }
            (None, Some(builtin)) if builtin == "notify" => {
                let name = self.name.unwrap_or_else(|| builtin.clone());
                (name, HookAction::Builtin(builtin))
            }
            (None, Some(_)) => return Err("the only `builtin` is `notify`".into()),
            _ => return Err("expected either a `command` or a `builtin`".into()),
        };
        let is_builtin = matches!(action, HookAction::Builtin(_));
        let events = match &self.event {
            Some(event) => vec![event.as_str()],
            None if is_builtin => NOTIFICATION_EVENTS.to_vec(),
            None => return Err("a command needs an `event`".into()),
        };
        let known = if is_builtin {
            NOTIFICATION_EVENTS
        } else {
            HOOK_EVENTS
        };
        if !events.iter().all(|event| known.contains(event)) {
            return Err(format!("`event`: expected one of {}", known.join(", ")));
        }
        if self.timeout_secs == Some(0) {
            return Err("`timeout_secs`: expected at least 1".into());
        }
        if let Some(interval) = &self.interval {
            let number = interval.strip_suffix(['s', 'm', 'h', 'd']);
            if number.is_none_or(|number| number.parse::<u32>().is_err()) {
                return Err("`interval`: expected a number and one of s, m, h, d".into());
            }
        }
        let rows = events.into_iter().map(|event| {
            Value::try_from(HookRow {
                name: name.clone(),
                event: event.to_owned(),
                action: action.clone(),
                timeout_secs: self.timeout_secs,
                interval: self.interval.clone(),
                enabled: self.enabled,
                priority: self.priority,
                require_serial: self.require_serial,
                when: self.when.clone(),
                options: self.options.clone(),
            })
        });
        let rows = rows.collect::<Result<Vec<_>, _>>();
        rows.map(Value::Array).map_err(|error| error.to_string())
    }
}

fn converted(convert: Convert, value: &Value) -> Result<Value, String> {
    match convert {
        Convert::Same => Ok(value.clone()),
        Convert::Not => match value.as_bool() {
            Some(value) => Ok((!value).into()),
            None => Err(format!("expected true or false, got {}", value.type_str())),
        },
        Convert::Seconds | Convert::MinutesToSeconds => {
            let time = match value {
                Value::Integer(time) => *time as f64,
                Value::Float(time) => *time,
                other => return Err(format!("expected a number, got {}", other.type_str())),
            };
            if !time.is_finite() || time < 0.0 {
                return Err("expected a number from 0".into());
            }
            let unit = if convert == Convert::Seconds {
                1.0
            } else {
                60.0
            };
            // A fraction of a minute rarely has an exact form: 3.0000000000000004 s are 3.
            let seconds = (time * unit - 1e-6).ceil().max(1.0);
            Ok((seconds as i64).into())
        }
    }
}

/// A project that could give itself such an ID would be taken for a folder of the user's.
pub(super) const RESERVED: &str = "adhoc.";

fn is_file_name(id: &str) -> bool {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    !id.starts_with('.') && id.chars().all(is_plain)
}

/// Whether a context's directory, as a file other than the user's gives it, is outside its project
/// or its clone. What decides is the source it ends up with, which another layer may set.
fn leads_outside(
    path: &[String],
    value: &Value,
    layers: &[(&FileSource, LayerValues)],
    places: &Places,
) -> bool {
    let [section, name, field] = path else {
        return false;
    };
    if section != "context" || !matches!(field.as_str(), "path" | "archive") {
        return false;
    }
    let last = |field: &str| {
        let path = vec![section.clone(), name.clone(), field.to_owned()];
        let mut from_last = layers.iter().rev();
        from_last.find_map(|(_, values)| values.get(&path)?.1.as_str())
    };
    let written = value.as_str().unwrap_or_default();
    let is_in_clone = is_in_clone(last("source") == Some("git"), last("remote"));
    let root = places.project_root;
    match place_context(written, is_in_clone, false, root, &PathWords::default()) {
        Ok(ContextPlace::InProject(path)) => {
            let real = (places.real_path)(&path);
            !root.is_some_and(|root| real.is_some_and(|real| real.starts_with(root)))
        }
        Ok(ContextPlace::InClone(_)) => false,
        Ok(ContextPlace::Anywhere(_)) | Err(_) => true,
    }
}

/// Without a remote there is no clone, and its paths are the project's after all.
fn is_in_clone(is_git: bool, remote: Option<&str>) -> bool {
    is_git && remote.is_some()
}

impl ContextConfig {
    /// Of the clone that its paths are in.
    pub fn clone_remote(&self) -> Option<&str> {
        let remote = self.remote.as_deref();
        remote.filter(|_| is_in_clone(self.source == ContextSource::Git, remote))
    }
}

/// What the words in a context's path stand for: `{project}`, `{user_home}` and `~`. One that isn't known
/// stays as it is.
#[derive(Default)]
pub struct PathWords<'a> {
    pub project_id: Option<&'a str>,
    pub meridian_home: Option<&'a Path>,
    pub os_home: Option<&'a Path>,
}

/// Where a context's path leads, by its text alone. Links can lead elsewhere, so the real path has to be
/// looked at again each time before anything there is read.
#[derive(Debug, PartialEq, Eq)]
pub enum ContextPlace {
    /// Below the clone's own directory, and its real path has to be too.
    InClone(PathBuf),
    /// In the project, and its real path has to be too.
    InProject(PathBuf),
    /// The user wrote down that it is there.
    Anywhere(PathBuf),
}

/// The one rule for where a context may be. Only the user's own file (`is_users`) may name a place outside of
/// the project, and nobody one outside of a clone.
pub fn place_context(
    written: &str,
    is_in_clone: bool,
    is_users: bool,
    project_root: Option<&Path>,
    words: &PathWords,
) -> Result<ContextPlace, String> {
    if !is_users && (written.contains("{user_home}") || Path::new(written).starts_with("~")) {
        return Err(format!(
            "{written} is in your home, which only your own config may name"
        ));
    }
    let mut path = written.to_owned();
    if let Some(id) = words.project_id {
        path = path.replace("{project}", id);
    }
    if let Some(home) = words.meridian_home {
        let home = home.to_str();
        let home = home.ok_or("Meridian's home has a name that isn't Unicode")?;
        path = path.replace("{user_home}", home);
    }
    let path = match (Path::new(&path).strip_prefix("~"), words.os_home) {
        (Ok(rest), Some(home)) => home.join(rest),
        (Ok(_), None) => return Err("starts with `~`, but there is no home directory".into()),
        (Err(_), _) => PathBuf::from(path),
    };
    let path = normalize_verbatim_separators(path);
    if is_in_clone {
        let is_below = |path: &PathBuf| {
            let mut parts = path.components();
            parts.all(|part| matches!(part, Component::Normal(_)))
        };
        let below = normal(&path).filter(is_below);
        let below = below.ok_or_else(|| format!("{written} leads out of its clone"))?;
        return Ok(ContextPlace::InClone(below));
    }
    if is_users && path.has_root() {
        return Ok(ContextPlace::Anywhere(path));
    }
    let root = project_root.ok_or("there is no project here")?;
    match normal(&normalize_verbatim_separators(root.join(path))) {
        Some(path) if path.starts_with(root) => Ok(ContextPlace::InProject(path)),
        Some(path) if is_users => Ok(ContextPlace::Anywhere(path)),
        _ => Err(format!("{written} leads out of {}", root.display())),
    }
}

/// Windows verbatim paths (`\\?\...`) reject forward slashes (`os error 123`); normalize any `/`
/// introduced by config strings (e.g. `{user_home}/context/{project}/work`) after expansion.
fn normalize_verbatim_separators(path: PathBuf) -> PathBuf {
    match path.to_str() {
        Some(s) if s.starts_with(r"\\?\") && s.contains('/') => PathBuf::from(s.replace('/', r"\")),
        _ => path,
    }
}

/// Without `.` and `..`, or `None` when it goes above where it starts.
fn normal(path: &Path) -> Option<PathBuf> {
    let mut normal = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if !normal.pop() => return None,
            Component::ParentDir => {}
            part => normal.push(part),
        }
    }
    Some(normal)
}

// ---- Keys ----

enum Found {
    /// With the older name that was used, and its place among them.
    Key(&'static ConfigKeyMeta, Option<(usize, &'static Alias)>),
    Removed,
    Section,
    Unknown,
}

fn find(path: &[String]) -> Found {
    if REMOVED_KEYS.iter().any(|key| is_key(key, path)) {
        return Found::Removed;
    }
    let mut is_section = REMOVED_KEYS.iter().any(|key| is_above(path, key));
    for meta in KEY_CATALOG {
        if is_key(meta.key, path) {
            return Found::Key(meta, None);
        }
        is_section |= is_above(path, meta.key);
        for (place, alias) in meta.deprecated_aliases.iter().enumerate() {
            if is_key(alias.key, path) {
                return Found::Key(meta, Some((place, alias)));
            }
            is_section |= is_above(path, alias.key);
        }
    }
    if is_section {
        Found::Section
    } else {
        Found::Unknown
    }
}

fn is_name(part: &str) -> bool {
    part.starts_with('<')
}

fn starts_like(key: &str, path: &[String]) -> bool {
    let mut parts = key.split('.');
    path.iter().all(|given| {
        let part = parts.next();
        part.is_some_and(|part| is_name(part) || part == given)
    })
}

fn is_key(key: &str, path: &[String]) -> bool {
    key.split('.').count() == path.len() && starts_like(key, path)
}

fn is_above(path: &[String], key: &str) -> bool {
    path.len() < key.split('.').count() && starts_like(key, path)
}

/// The key's present path. An older one has its names in the same places.
fn canonical(meta: &ConfigKeyMeta, path: &[String]) -> KeyPath {
    let parts = meta.key.split('.').enumerate();
    parts
        .map(|(at, part)| match path.get(at) {
            Some(name) if is_name(part) => name.clone(),
            _ => part.to_owned(),
        })
        .collect()
}

/// The key as it is written in TOML.
pub(crate) fn render_key(path: &[String]) -> String {
    let is_bare = |part: &str| {
        let is_plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
        !part.is_empty() && part.chars().all(is_plain)
    };
    let parts = path.iter().map(|part| {
        if is_bare(part) {
            part.clone()
        } else {
            Value::from(part.as_str()).to_string()
        }
    });
    parts.collect::<Vec<_>>().join(".")
}

fn parse_key(written: &str) -> Option<KeyPath> {
    let mut path = Vec::new();
    let mut value = Value::Table(format!("{written} = 0").parse().ok()?);
    while let Value::Table(table) = value {
        // A second one would be a second line.
        if table.len() != 1 {
            return None;
        }
        let (name, below) = table.into_iter().next()?;
        path.push(name);
        value = below;
    }
    Some(path)
}

/// What is known about a key as a person or a file writes it, and the name it has now.
pub fn key_meta(written: &str) -> Option<(String, &'static ConfigKeyMeta)> {
    let path = parse_key(written)?;
    match find(&path) {
        Found::Key(meta, _) => Some((render_key(&canonical(meta, &path)), meta)),
        _ => None,
    }
}
