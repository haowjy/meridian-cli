"""Registry for Meridian-owned environment variable contracts.

``MERIDIAN_*`` names are public contracts. ``_MERIDIAN_*`` names are
repo-internal transport. Add new names here before using them in Python or the
Pi runtime so their ownership and propagation rules stay explicit.
"""

from __future__ import annotations

import os
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path


class EnvTier(StrEnum):
    """Name-stability tier for a Meridian environment variable."""

    PUBLIC = "public"
    INTERNAL = "internal"


class EnvSubtype(StrEnum):
    """Direction and use of a Meridian environment variable."""

    CONFIG_INPUT = "config-input"
    INJECTED_HANDLE = "injected-handle"
    HOOK_PAYLOAD = "hook-payload"
    INTER_TOOL = "inter-tool"


@dataclass(frozen=True)
class CallerLimit:
    """How a variable that bounds a session travels with a command sent to another machine:
    the caller block carries what ``send`` gives here (``None`` for nothing), and ``machine
    run`` sets on the command there what ``receive`` returns, which raises ``ValueError`` with
    the reason for a value it can't read."""

    receive: Callable[[str], str]
    send: Callable[[str], str | None] = os.environ.get


@dataclass(frozen=True)
class EnvVar:
    """One concrete Meridian environment variable contract."""

    name: str
    tier: EnvTier
    subtype: EnvSubtype
    purpose: str
    child: bool = False
    hook_field: str | None = None
    # Names something inside one project (an ID, or a path under its state or
    # checkout), so the value means nothing in another project.
    project_scoped: bool = False
    # Bounds what the session it is set in may do, also on another machine it calls.
    caller_limit: CallerLimit | None = None


@dataclass(frozen=True)
class EnvFamily:
    """A validated dynamic family whose middle component is data-derived."""

    prefix: str
    suffix: str
    tier: EnvTier
    subtype: EnvSubtype
    purpose: str
    child: bool = False
    project_scoped: bool = False

    def contains(self, name: str) -> bool:
        if not name.startswith(self.prefix) or not name.endswith(self.suffix):
            return False
        middle_end = len(name) - len(self.suffix) if self.suffix else len(name)
        middle = name[len(self.prefix) : middle_end]
        return (
            bool(middle)
            and middle[0].isalpha()
            and all(char.isupper() or char.isdigit() or char == "_" for char in middle)
        )


def _public_config(name: str, purpose: str) -> EnvVar:
    return EnvVar(name, EnvTier.PUBLIC, EnvSubtype.CONFIG_INPUT, purpose)


def _public_handle(
    name: str,
    purpose: str,
    *,
    hook_field: str | None = None,
    project_scoped: bool = False,
) -> EnvVar:
    return EnvVar(
        name,
        EnvTier.PUBLIC,
        EnvSubtype.INJECTED_HANDLE,
        purpose,
        child=True,
        hook_field=hook_field,
        project_scoped=project_scoped,
    )


def _hook_payload(name: str, purpose: str, hook_field: str) -> EnvVar:
    return EnvVar(
        name,
        EnvTier.PUBLIC,
        EnvSubtype.HOOK_PAYLOAD,
        purpose,
        hook_field=hook_field,
    )


def _internal_handle(
    name: str,
    purpose: str,
    *,
    child: bool = True,
    project_scoped: bool = False,
    caller_limit: CallerLimit | None = None,
) -> EnvVar:
    return EnvVar(
        name,
        EnvTier.INTERNAL,
        EnvSubtype.INJECTED_HANDLE,
        purpose,
        child=child,
        project_scoped=project_scoped,
        caller_limit=caller_limit,
    )


def _depth_from_caller(value: str) -> str:
    from meridian.lib.core.depth import depth_from_caller

    return depth_from_caller(value)


def _max_depth_from_caller(value: str) -> str:
    from meridian.lib.core.depth import max_depth_from_caller

    return max_depth_from_caller(value)


def _max_depth_to_send(_name: str) -> str:
    from meridian.lib.machines.caller import max_depth_to_send

    return max_depth_to_send()


def _boundary_from_caller(value: str) -> str:
    from meridian.lib.core.caller_boundary import boundary_from_caller

    return boundary_from_caller(value)


# One per ``[harness.<h>.idle]`` key and harness: the names ``harness_idle_model`` generates.
_HARNESS_IDLE_VARS = tuple(
    _public_config(f"MERIDIAN_HARNESS_IDLE_{key}_{harness.upper()}", f"{name} idle {purpose}.")
    for harness, name in (
        ("claude", "Claude"),
        ("codex", "Codex"),
        ("opencode", "OpenCode"),
        ("pi", "Pi"),
        ("agy", "Antigravity"),
    )
    for key, purpose in (
        ("ENABLED", "behavior toggle"),
        ("TTL_SECONDS", "cache TTL"),
        ("WAKE", "rule for messages that would wake a session"),
        ("WARN_MINUTES", "cache warning lead, in minutes"),
        ("KEEPWARM", "keepwarm toggle"),
        ("KEEPWARM_PINGS", "keepwarm pings per stretch"),
        ("STATE_REMINDER", "state reminder toggle"),
        ("COMPACT_MIN_TOKENS", "minimum context size for the state reminder to offer compaction"),
        ("MIN_WARM_TOKENS", "context size below which a session may go cold"),
    )
)

ENV_VARS: tuple[EnvVar, ...] = (
    EnvVar(
        "MERIDIAN_IGNORE_DIRENV",
        EnvTier.PUBLIC,
        EnvSubtype.CONFIG_INPUT,
        "Undo direnv changes before harness launch; propagate resolved launch policy.",
        child=True,
    ),
    # Public configuration inputs.
    _public_config("MERIDIAN_AGENT", "Default agent selection."),
    _public_config("MERIDIAN_APPROVAL", "Harness approval policy override."),
    _public_config("MERIDIAN_AUTOCOMPACT", "Token count that triggers automatic compaction."),
    _public_config("MERIDIAN_AUTOCOMPACT_PCT", "Context fill percent that triggers compaction."),
    _public_config("MERIDIAN_CONFIG", "Explicit Meridian configuration file."),
    _public_config("MERIDIAN_DEBUG", "Debug telemetry output toggle."),
    _public_config("MERIDIAN_DEFAULT_WAIT_YIELD_SECONDS", "Default wait yield interval."),
    _public_config("MERIDIAN_EFFORT", "Harness reasoning effort override."),
    _public_config(
        "MERIDIAN_EXPERIMENTAL_SKILL_DELIVERY", "Loaded-skill delivery experiment mode."
    ),
    _public_config("MERIDIAN_FORMAT", "CLI output format override."),
    _public_config("MERIDIAN_GUARDRAIL_TIMEOUT_MINUTES", "Guardrail execution timeout."),
    *_HARNESS_IDLE_VARS,
    EnvVar(
        "MERIDIAN_HARNESS_AGY_CUSTOM_AGENT",
        EnvTier.PUBLIC,
        EnvSubtype.CONFIG_INPUT,
        "Run a `meridian agy` launch's profile as an agy custom agent (`--agent`); "
        "on by default. Turn off if custom-agent billing changes.",
        child=True,
    ),
    _public_config("MERIDIAN_HARNESS_MODEL_CLAUDE", "Claude harness model mapping."),
    _public_config("MERIDIAN_HARNESS_MODEL_CODEX", "Codex harness model mapping."),
    _public_config("MERIDIAN_HARNESS_MODEL_OPENCODE", "OpenCode harness model mapping."),
    EnvVar(
        "MERIDIAN_HARNESS_OPENCODE_VERSION",
        EnvTier.PUBLIC,
        EnvSubtype.CONFIG_INPUT,
        "OpenCode backend version selection.",
        child=True,
    ),
    _public_config("MERIDIAN_HARNESS_WAIT_YIELD_SECONDS_CLAUDE", "Claude wait yield interval."),
    _public_config("MERIDIAN_HARNESS_WAIT_YIELD_SECONDS_CODEX", "Codex wait yield interval."),
    _public_config("MERIDIAN_HARNESS_WAIT_YIELD_SECONDS_OPENCODE", "OpenCode wait yield interval."),
    _public_config("MERIDIAN_HARNESS_WAIT_YIELD_SECONDS_PI", "Pi wait yield interval."),
    _public_config("MERIDIAN_HOME", "Meridian user-state root override."),
    _public_config("MERIDIAN_HOOKS_ENABLED", "Hook dispatch toggle."),
    _public_config("MERIDIAN_KILL_GRACE_MINUTES", "Child termination grace period."),
    _public_config("MERIDIAN_MAX_DEPTH", "Maximum delegated spawn depth."),
    _public_config("MERIDIAN_MIN_WAIT_YIELD_SECONDS", "Minimum wait yield interval."),
    _public_config("MERIDIAN_MODEL", "Default model selection."),
    _public_config("MERIDIAN_NOTIFY_EMAIL_BACKEND", "Email notification backend."),
    _public_config("MERIDIAN_NOTIFY_EMAIL_FROM", "Notification sender address."),
    _public_config("MERIDIAN_NOTIFY_EMAIL_TO", "Notification recipient address."),
    _public_config("MERIDIAN_NOTIFY_INCLUDE_MESSAGES", "Include turn excerpts in notifications."),
    _public_config("MERIDIAN_NOTIFY_NTFY_SERVER", "ntfy server URL."),
    _public_config("MERIDIAN_NOTIFY_NTFY_TOPIC", "ntfy topic name."),
    _public_config("MERIDIAN_NOTIFY_PUSH_BACKEND", "Push notification backend."),
    _public_config("MERIDIAN_NOTIFY_SMTP_HOST", "SMTP server host."),
    _public_config("MERIDIAN_NOTIFY_SMTP_PASSWORD", "SMTP password fallback."),
    _public_config("MERIDIAN_NOTIFY_SMTP_PASSWORD_FILE", "SMTP password file."),
    _public_config("MERIDIAN_NOTIFY_SMTP_PORT", "SMTP server port."),
    _public_config("MERIDIAN_NOTIFY_SMTP_USER", "SMTP account user."),
    _public_config("MERIDIAN_PI_BINARY", "Pi executable override."),
    _public_config(
        "MERIDIAN_PI_CHILD_WAVE_TIMEOUT_SECONDS", "Pi child-wave timeout configuration."
    ),
    _public_config("MERIDIAN_PI_DISABLE_MANAGED_BASH", "Disable Pi managed-bash extension."),
    _public_config("MERIDIAN_PI_EXTENSION_INSTALL_ROOT", "Installed Pi extension root override."),
    _public_config("MERIDIAN_PI_EXTENSION_SOURCE_ROOT", "Pi extension source root override."),
    _public_config("MERIDIAN_PI_LOAD_ALL_EXTENSIONS", "Load all Pi extension bundles."),
    _public_config("MERIDIAN_PI_MANAGED_BASH", "Pi managed-bash compatibility setting."),
    _public_config("MERIDIAN_PI_TASK_PING_INTERVAL_SECONDS", "Pi managed-task ping interval."),
    _public_config("MERIDIAN_RESIDENT_DEADLINE_SECONDS", "Resident spawn deadline."),
    _public_config("MERIDIAN_RESIDENT_POLL_SECONDS", "Resident spawn poll interval."),
    _public_config("MERIDIAN_RESIDENT_REARM_BUDGET", "Resident spawn rearm budget."),
    _public_config("MERIDIAN_SANDBOX", "Harness sandbox policy override."),
    _public_config("MERIDIAN_SPAWN_AUTO_BG", "Detach spawn launches by default."),
    _public_config(
        "MERIDIAN_SPAWN_BUILTIN_AGENTS",
        "Offer the built-in session-miner.",
    ),
    _public_config("MERIDIAN_STARTUP_TIMEOUT_MINUTES", "Harness startup timeout."),
    _public_config("MERIDIAN_IDLE_ENABLED", "Cross-harness idle behavior toggle."),
    _public_config("MERIDIAN_IDLE_LATE_FIRE_TOLERANCE_SECONDS", "Idle timer late-fire tolerance."),
    _public_config("MERIDIAN_IDLE_LONG_TURN_SECONDS", "Idle long-turn threshold."),
    _public_config("MERIDIAN_IDLE_KEEPWARM", "Idle keepwarm default."),
    _public_config("MERIDIAN_IDLE_KEEPWARM_PINGS", "Idle keepwarm ping count."),
    _public_config("MERIDIAN_IDLE_PUSH_SECONDS", "Idle push delay."),
    _public_config("MERIDIAN_IDLE_STATE_REMINDER", "Idle state-reminder default."),
    _public_config("MERIDIAN_IDLE_COMPACT_MIN_TOKENS", "Minimum context size for idle compaction."),
    _public_config(
        "MERIDIAN_IDLE_MIN_WARM_TOKENS", "Context size below which a session may go cold."
    ),
    _public_config("MERIDIAN_IDLE_QUICK_TURN_PUSH_SECONDS", "Idle quick-turn push delay."),
    _public_config(
        "MERIDIAN_IDLE_WAKE", "Whether a message wakes a session: warm, always or never."
    ),
    _public_config("MERIDIAN_IDLE_WARN_EMAIL", "Idle warning email toggle."),
    _public_config("MERIDIAN_IDLE_WARN_MINUTES", "Idle cache warning lead time."),
    _public_config(
        "MERIDIAN_STATE_ADHOC_RETENTION_DAYS",
        "User-scope ad-hoc project retention period.",
    ),
    _public_config("MERIDIAN_STATE_RETENTION_DAYS", "Runtime-state retention period."),
    _public_config("MERIDIAN_TIMEOUT", "Spawn timeout override."),
    _public_config("MERIDIAN_WAIT_TIMEOUT_MINUTES", "Wait operation timeout."),
    # Public handles injected for agents, prompts, and tools.
    _public_handle(
        "MERIDIAN_ACTIVE_WORK_DIR",
        "Active work artifact directory.",
        hook_field="work_dir",
        project_scoped=True,
    ),
    _public_handle(
        "MERIDIAN_ACTIVE_WORK_ID",
        "Active work identifier.",
        hook_field="work_id",
        project_scoped=True,
    ),
    _public_handle(
        "MERIDIAN_CHAT_ID",
        "Chat of the conversation that launched this run (a primary's own chat; for a "
        "spawn, its launcher's chat); ambient commands resolve the run's current chat.",
        project_scoped=True,
    ),
    _public_handle(
        "MERIDIAN_PROJECT_DIR",
        "Current Meridian project directory.",
        hook_field="project_root",
    ),
    _public_handle(
        "MERIDIAN_PROJECT_ID",
        "ID of the session's project (`project_id` in `meridian context --json`), a launch "
        "snapshot; unset when the project has none.",
        project_scoped=True,
    ),
    _public_handle(
        "MERIDIAN_MACHINE_ID",
        "ID of this machine (`id` in `$MERIDIAN_HOME/machine.json`), a launch snapshot; "
        "unset when that file can't be read or created.",
    ),
    _internal_handle(
        "_MERIDIAN_AGY_RUNNER", "Runner-owned agy spawn; disables the plugin.", child=False
    ),
    _internal_handle(
        "_MERIDIAN_AGY_AGENT",
        "Agent a `meridian agy` launch names; the agy hook records it on the row.",
        child=False,
    ),
    _internal_handle(
        "_MERIDIAN_AGY_DELIVER_PROFILE",
        "Set by a `meridian agy` launch that runs agy's default agent: the agy hook "
        "injects the profile `_MERIDIAN_AGY_AGENT` names into a fresh conversation.",
        child=False,
    ),
    _internal_handle(
        "_MERIDIAN_AGY_PROJECT",
        "Directory a `meridian agy` launch launches from (the control root); the agy "
        "hook records it because agy's payload names only its sorted workspace paths.",
        child=False,
    ),
    _internal_handle(
        "_MERIDIAN_AGY_APPROVAL",
        "Approval a `meridian agy` launch names; the agy hook records it on the row.",
        child=False,
    ),
    _internal_handle(
        "_MERIDIAN_AGY_TOOL_HOOK",
        "Shell command of the tool-policy evaluator; the `!meridian-tool-rules` hook in agy's "
        "user hooks file runs it, and does nothing without it.",
        child=False,
    ),
    _internal_handle(
        "_MERIDIAN_AGY_ADOPT",
        "Primary spawn ID and launcher PID/birth (`<spawn_id>:<pid>:<birth>`) held by a "
        "`meridian agy` launcher; only an agy process whose parent matches that launcher "
        "adopts the row.",
        child=False,
    ),
    _public_handle("MERIDIAN_SESSION_ROLE", "Meridian launch role: primary or spawn."),
    _public_handle("MERIDIAN_SESSION_AGENT", "Resolved agent profile for this launch."),
    _public_handle(
        "MERIDIAN_SPAWN_ID",
        "Current spawn identifier.",
        hook_field="spawn_id",
        project_scoped=True,
    ),
    _public_handle("MERIDIAN_TASK_DIR", "Logical task checkout directory.", project_scoped=True),
    # Public hook payload fields.
    _hook_payload("MERIDIAN_HOOK_EVENT", "Hook event name.", "event_name"),
    _hook_payload("MERIDIAN_HOOK_EVENT_ID", "Hook event identifier.", "event_id"),
    _hook_payload("MERIDIAN_HOOK_SCHEMA_VERSION", "Hook payload schema version.", "schema_version"),
    _hook_payload("MERIDIAN_HOOK_TIMESTAMP", "Hook event timestamp.", "timestamp"),
    _hook_payload(
        "MERIDIAN_INBOX_MESSAGE_ID", "Hook inbox message identifier.", "inbox_message_id"
    ),
    _hook_payload(
        "MERIDIAN_INBOX_MESSAGE_PATH", "Hook inbox message file path.", "inbox_message_path"
    ),
    _hook_payload("MERIDIAN_NOTIFICATION_BODY", "Hook notification body.", "notification_body"),
    _hook_payload(
        "MERIDIAN_NOTIFICATION_PRIORITY", "Hook notification priority.", "notification_priority"
    ),
    _hook_payload("MERIDIAN_NOTIFICATION_TITLE", "Hook notification title.", "notification_title"),
    _hook_payload("MERIDIAN_SPAWN_AGENT", "Hook spawn agent.", "spawn_agent"),
    _hook_payload("MERIDIAN_SPAWN_COST_USD", "Hook spawn cost.", "spawn_cost_usd"),
    _hook_payload("MERIDIAN_SPAWN_DURATION_SECS", "Hook spawn duration.", "spawn_duration_secs"),
    _hook_payload("MERIDIAN_SPAWN_ERROR", "Hook spawn error.", "spawn_error"),
    _hook_payload("MERIDIAN_SPAWN_KIND", "Hook spawn kind.", "spawn_kind"),
    _hook_payload("MERIDIAN_SPAWN_MODEL", "Hook spawn model.", "spawn_model"),
    _hook_payload("MERIDIAN_SPAWN_STATUS", "Hook spawn status.", "spawn_status"),
    # Public inter-tool signal consumed by mars-agents.
    EnvVar(
        "MERIDIAN_MANAGED",
        EnvTier.PUBLIC,
        EnvSubtype.INTER_TOOL,
        "Marks invocation through Meridian for mars-agents.",
    ),
    EnvVar(
        "MERIDIAN_DELIVERS_AGENTS",
        EnvTier.PUBLIC,
        EnvSubtype.INTER_TOOL,
        "Harnesses whose agents Meridian delivers itself, for mars-agents: a sync writes no "
        "native agent files for them.",
    ),
    EnvVar(
        "MERIDIAN_VERSION",
        EnvTier.PUBLIC,
        EnvSubtype.INTER_TOOL,
        "Reports the invoking Meridian version to mars-agents.",
    ),
    # Internal handles.
    _internal_handle(
        "_MERIDIAN_WAKE_LAUNCH", "The launch a message agreed to continue.", child=False
    ),
    _internal_handle(
        "_MERIDIAN_LAUNCH_LOCK_FD", "Runner launch-lock handoff descriptor.", child=False
    ),
    _internal_handle("_MERIDIAN_GATE_FD", "Launch gate read descriptor.", child=False),
    _internal_handle("_MERIDIAN_GATE_SCOPE", "Launch guardian signal scope.", child=False),
    _internal_handle("_MERIDIAN_GATE_GRACE", "Launch guardian TERM grace period.", child=False),
    _internal_handle(
        "_MERIDIAN_MACHINE_CALL",
        "JSON `caller` block of a request from another machine; set only on the command "
        "`meridian machine run` starts.",
        child=False,
    ),
    _internal_handle(
        "_MERIDIAN_DEPTH",
        "Current delegated spawn depth.",
        caller_limit=CallerLimit(_depth_from_caller),
    ),
    _internal_handle(
        "_MERIDIAN_CALLER_MAX_DEPTH",
        "The `max_depth` of the session that launched this one; set at each spawn's launch, and "
        "by `machine run` for a caller on another machine.",
        caller_limit=CallerLimit(_max_depth_from_caller, send=_max_depth_to_send),
    ),
    _internal_handle("_MERIDIAN_PARENT_SPAWN_ID", "Parent spawn identifier.", project_scoped=True),
    _internal_handle(
        "_MERIDIAN_RUNTIME_DIR", "Resolved per-project runtime directory.", project_scoped=True
    ),
    _internal_handle("_MERIDIAN_HARNESS", "Harness identity propagated one level."),
    _internal_handle(
        "_MERIDIAN_CALLER_BOUNDARY",
        "Launcher-recorded PID namespace, sandbox, network, and spawn CLI guardrail.",
        caller_limit=CallerLimit(_boundary_from_caller),
    ),
    _internal_handle(
        "_MERIDIAN_GUARDRAIL_RUN_ID", "Guardrail run identifier.", project_scoped=True
    ),
    _internal_handle(
        "_MERIDIAN_GUARDRAIL_CHAT_ID", "Chat id for `meridian session log`.", project_scoped=True
    ),
    _internal_handle("_MERIDIAN_GUARDRAIL_REPORT", "Guardrail report path.", project_scoped=True),
    _internal_handle(
        "_MERIDIAN_PRIMARY_STDERR_LOG_PATH", "Primary subprocess stderr path.", child=False
    ),
    _internal_handle("_MERIDIAN_CLAUDE_SESSION_BOUNDARY_PATH", "Claude boundary observation path."),
    _internal_handle("_MERIDIAN_CLAUDE_SESSION_BOUNDARY_NONCE", "Claude boundary launch nonce."),
    _internal_handle(
        "_MERIDIAN_CLAUDE_SESSION_BOUNDARY_PYTHON", "Claude boundary hook interpreter."
    ),
    _internal_handle(
        "_MERIDIAN_CLAUDE_FIRST_TURN_PATH",
        "File holding the Claude primary's first user turn.",
        project_scoped=True,
    ),
    _internal_handle("_MERIDIAN_PI_SESSION_BOUNDARY_PATH", "Pi boundary observation path."),
    _internal_handle("_MERIDIAN_PI_SESSION_BOUNDARY_NONCE", "Pi boundary launch nonce."),
    _internal_handle(
        "_MERIDIAN_PI_STATE_DIR", "Pi extension runtime-state root.", project_scoped=True
    ),
    _internal_handle(
        "_MERIDIAN_PI_CONTROL_SOCKET",
        "Control socket path the meridian-message extension serves for a Pi primary.",
        project_scoped=True,
    ),
    _internal_handle(
        "_MERIDIAN_PI_LAUNCH_PROMPT",
        "Set when a Pi primary's launch passes a prompt; meridian-message binds after it starts.",
    ),
    _internal_handle(
        "_MERIDIAN_PI_OWED_PARENT_IDS",
        "Resolved Pi result-delivery parent scope for the launch's spawn watcher.",
        project_scoped=True,
    ),
    _internal_handle(
        "_MERIDIAN_PI_BASH_ID", "Originating managed-bash task identifier.", project_scoped=True
    ),
    _internal_handle(
        "_MERIDIAN_PI_BASH_HOLD_DIR",
        "Directory where this managed-bash task's Meridian commands record a hold.",
    ),
    _internal_handle(
        "_MERIDIAN_PI_SESSION_STORE",
        "The Pi session folder a resume keeps; never inherited by a nested launch.",
    ),
    _internal_handle("_MERIDIAN_PI_CHILD_WAVE_TIMEOUT_MS", "Resolved Pi child-wave timeout."),
    _internal_handle("_MERIDIAN_PI_TASK_PING_INTERVAL_MS", "Resolved Pi task-ping interval."),
    _internal_handle(
        "_MERIDIAN_PI_TASK_PING_RESET_ON_ACTIVITY", "Resolved Pi task-ping reset policy."
    ),
    _internal_handle(
        "_MERIDIAN_PI_BACKGROUND_TASKS_ENABLED", "Resolved Pi background-task bundle toggle."
    ),
    _internal_handle("_MERIDIAN_PI_SPAWN_WATCH_ENABLED", "Resolved Pi spawn-watch bundle toggle."),
    _internal_handle(
        "_MERIDIAN_TOOL_POLICY",
        "Launch-local scoped-tool policy read by the tool-policy evaluator.",
        child=False,
    ),
    _internal_handle(
        "_MERIDIAN_TOOL_EVALUATOR",
        "JSON argv of the tool-policy evaluator, run by the Pi permissions extension per call.",
        child=False,
    ),
    _internal_handle(
        "_MERIDIAN_PI_PERMISSION_POLICY",
        "Pre-rename name of _MERIDIAN_TOOL_POLICY, still set for older Pi bundles.",
        child=False,
    ),
)

ENV_FAMILIES: tuple[EnvFamily, ...] = (
    EnvFamily(
        prefix="MERIDIAN_CONTEXT_",
        suffix="_DIR",
        tier=EnvTier.PUBLIC,
        subtype=EnvSubtype.INJECTED_HANDLE,
        purpose="Named context directory exposed to agents and prompts.",
        child=True,
        project_scoped=True,
    ),
    EnvFamily(
        prefix="MERIDIAN_SECRET_",
        suffix="",
        tier=EnvTier.PUBLIC,
        subtype=EnvSubtype.CONFIG_INPUT,
        purpose="Explicit secret input removed at child boundaries by default.",
    ),
)

ENV_VAR_BY_NAME: dict[str, EnvVar] = {item.name: item for item in ENV_VARS}
if len(ENV_VAR_BY_NAME) != len(ENV_VARS):  # pragma: no cover - import-time invariant
    raise RuntimeError("Duplicate Meridian environment variable registry entry")

ALLOWED_CHILD_ENV_KEYS: frozenset[str] = frozenset(item.name for item in ENV_VARS if item.child)


def caller_limits() -> dict[str, str]:
    """What a command sent to another machine carries in its caller block's ``limits``."""

    return {
        item.name: value
        for item in ENV_VARS
        if item.caller_limit is not None
        and (value := item.caller_limit.send(item.name)) is not None
    }


HOOK_PAYLOAD_ENV_KEYS: dict[str, str] = {
    item.hook_field: item.name for item in ENV_VARS if item.hook_field is not None
}


def is_registered_env_name(name: str) -> bool:
    """Return whether *name* is an exact entry or a valid dynamic family member."""

    return name in ENV_VAR_BY_NAME or any(family.contains(name) for family in ENV_FAMILIES)


def is_project_scoped_env_name(name: str) -> bool:
    """Return whether *name* holds identity or a path that is valid only in its own project."""

    item = ENV_VAR_BY_NAME.get(name)
    if item is not None:
        return item.project_scoped
    return any(family.project_scoped and family.contains(name) for family in ENV_FAMILIES)


def project_scoped_env_names(environ: Mapping[str, str]) -> list[str]:
    """The names in *environ* that mean nothing in another project."""

    return [name for name in environ if is_project_scoped_env_name(name)]


def env_toward_project(environ: Mapping[str, str], project_root: Path) -> dict[str, str]:
    """*environ* as a command with ``-C <project_root>`` into another project would see it.

    ``-C`` into another project and a dispatch into another project (hooks) share this one
    definition of what stays behind.
    """

    scoped = set(project_scoped_env_names(environ))
    toward = {name: value for name, value in environ.items() if name not in scoped}
    toward["MERIDIAN_PROJECT_DIR"] = project_root.as_posix()
    return toward


_SESSION_SUBTYPES = frozenset((EnvSubtype.INJECTED_HANDLE, EnvSubtype.HOOK_PAYLOAD))
_SESSION_ENV_NAMES = frozenset(item.name for item in ENV_VARS if item.subtype in _SESSION_SUBTYPES)


def _is_session_env_name(name: str) -> bool:
    return name in _SESSION_ENV_NAMES or any(
        family.subtype in _SESSION_SUBTYPES and family.contains(name) for family in ENV_FAMILIES
    )


def has_session_env(environ: Mapping[str, str]) -> bool:
    """Whether *environ* holds anything a launch or a hook dispatch hands a session: the process
    runs for a session, an agent's or a hook's, not for a person at a terminal."""

    return any(_is_session_env_name(name) for name in environ)


def session_free_env(environ: Mapping[str, str]) -> dict[str, str]:
    """*environ* for a process that acts for no session.

    Drops what a launch injects into its session and what a hook dispatch hands a row;
    config inputs (``MERIDIAN_HOME``, ``MERIDIAN_CONFIG``, ``MERIDIAN_HOOKS_ENABLED``...)
    stay, so the process reads the state and config its starter did.
    """

    return {name: value for name, value in environ.items() if not _is_session_env_name(name)}


def env_for_child(environ: Mapping[str, str]) -> dict[str, str]:
    """Drop non-child session/transport handles; keep configuration and unrelated keys.

    A detached worker still needs its caller's limits. Harness launch applies its own
    blocked keys and binds fresh session handles after this common inheritance step.
    """

    blocked = {
        item.name for item in ENV_VARS if not item.child and item.subtype != EnvSubtype.CONFIG_INPUT
    }
    return {name: value for name, value in environ.items() if name.upper() not in blocked}


def is_allowed_child_env_name(name: str) -> bool:
    """Return whether the registry permits bind-time child injection of *name*."""

    if name in ALLOWED_CHILD_ENV_KEYS:
        return True
    return any(family.child and family.contains(name) for family in ENV_FAMILIES)


__all__ = [
    "ALLOWED_CHILD_ENV_KEYS",
    "ENV_FAMILIES",
    "ENV_VARS",
    "ENV_VAR_BY_NAME",
    "HOOK_PAYLOAD_ENV_KEYS",
    "CallerLimit",
    "EnvFamily",
    "EnvSubtype",
    "EnvTier",
    "EnvVar",
    "caller_limits",
    "env_for_child",
    "env_toward_project",
    "has_session_env",
    "is_allowed_child_env_name",
    "is_project_scoped_env_name",
    "is_registered_env_name",
    "project_scoped_env_names",
    "session_free_env",
]
