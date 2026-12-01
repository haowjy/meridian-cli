"""OpenCode CLI harness adapter.

Upstream moved from ``opencode-ai/opencode`` to ``anomalyco/opencode`` (opencode.ai).
The Meridian adapter targets current opencode.ai CLI releases.
"""

from __future__ import annotations

import logging
import re
import sqlite3
from collections.abc import Awaitable, Callable, Iterable, Iterator, Mapping, Sequence
from contextlib import AbstractContextManager
from pathlib import Path
from typing import TYPE_CHECKING, ClassVar, Literal, cast

from meridian.lib.core.domain import SpawnStatus
from meridian.lib.core.types import HarnessId, SpawnId, TransportId
from meridian.lib.harness.adapter import (
    BootstrapMode,
    HarnessCapabilities,
    HarnessContract,
    NativeRelocation,
    NativeRelocationResult,
    SpawnParams,
    TranscriptFileFacts,
    WorkspaceRoots,
)
from meridian.lib.harness.adapter_base import BaseHarnessAdapter
from meridian.lib.harness.bundle import (
    HarnessProjectionPorts,
    LaunchPorts,
    ManagedPrimaryProjectionPorts,
    ProcessPorts,
    register_harness,
)
from meridian.lib.harness.capture_qualify import (
    CaptureObserver,
    OpenCodeObserver,
    OpenCodeV2Observer,
)
from meridian.lib.harness.connections.base import (
    PrimaryRuntimeEventSurface,
    PrimaryRuntimeRequestPolicy,
    RawHarnessEvent,
    ServerRequestHandler,
)
from meridian.lib.harness.connections.opencode_connection import OpenCodeConnection
from meridian.lib.harness.extractors.opencode import OPENCODE_EXTRACTOR
from meridian.lib.harness.launch_types import ManagedPrimaryPreview, SessionSeed
from meridian.lib.harness.legacy_native_stores import opencode_session_evidence
from meridian.lib.harness.native_witness import Witness
from meridian.lib.harness.opencode_backend import (
    OPENCODE_VERSION_ENV,
    bound_opencode_version,
    resolve_opencode_version,
)
from meridian.lib.harness.opencode_idle import (
    detect_ttl,
    primary_idle_sensor,
)
from meridian.lib.harness.opencode_relocate import (
    apply_opencode_relocations,
    opencode_native_cwd,
    plan_opencode_relocate,
)
from meridian.lib.harness.opencode_report import extract_opencode_session_id
from meridian.lib.harness.opencode_snapshot import (
    opencode_session_witnesses,
    opencode_turn_since,
    read_opencode_snapshot,
)
from meridian.lib.harness.opencode_storage import (
    resolve_opencode_home_dir,
    resolve_opencode_storage_root,
    resolve_opencode_user_config_file,
)
from meridian.lib.harness.opencode_transcript import (
    detect_opencode_db_schema,
    iter_opencode_db_session_events,
    opencode_db_any_session_exists,
    resolve_opencode_db_path,
)
from meridian.lib.harness.opencode_transcript import (
    read_last_model as read_opencode_last_model,
)
from meridian.lib.harness.passthrough.opencode import (
    build_opencode_attach_command,
    build_opencode_server_attach_command,
)
from meridian.lib.harness.permission_broker import PermissionBroker
from meridian.lib.harness.projections.permissions_opencode import (
    compile_opencode_permissions,
    opencode_command_grants,
)
from meridian.lib.harness.projections.project_opencode_config import (
    OPENCODE_CONFIG_CONTENT_ENV,
    meridian_agent_id,
    opencode_model_parts,
    project_opencode_launch_config,
)
from meridian.lib.harness.projections.project_opencode_streaming import (
    project_opencode_spec_to_serve_command,
    project_opencode_spec_to_session_payload,
)
from meridian.lib.harness.projections.project_opencode_subprocess import (
    project_opencode_spec_to_cli_args,
)
from meridian.lib.harness.semantics import (
    MERIDIAN_CONNECTION_CLOSED_EVENT,
    EventSemantics,
    HarnessSemantics,
    TerminalEventOutcome,
    connection_closed_outcome,
    stringify_terminal_error,
)
from meridian.lib.harness.user_settings import ListEntries, UserSettings
from meridian.lib.launch.composition import (
    ComposedLaunchContent,
    ContentProjectionContext,
    ProjectedContent,
    ProjectionChannels,
    build_reference_routing,
    join_content_blocks,
    render_system_instruction_blocks,
    render_task_context,
)
from meridian.lib.launch.launch_types import ResolvedLaunchSpec, TerminalSurfaceMode
from meridian.lib.launch.permissions import shell_commands
from meridian.lib.state.native_identity import (
    NativeKey,
    NativeKeyFields,
    NativeSessionEvidence,
    NativeSessionUnavailable,
    Operation,
)
from meridian.lib.state.paths import LaunchPaths

if TYPE_CHECKING:
    from meridian.lib.config.models import MeridianConfig

logger = logging.getLogger(__name__)

_OPENCODE_V2_DIALECT = "opencode.transcript.v2"


def _opencode_db_is_v2(path: Path | None) -> bool:
    try:
        return detect_opencode_db_schema(path) == "sqlite_v2"
    except (OSError, sqlite3.Error):
        return False


# Older OpenCode installs emit this log shape; current installs store session
# metadata in opencode.db.
OPENCODE_SESSION_CREATED_RE = re.compile(
    r"^\w+\s+(?P<ts>\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})\s+\+\d+ms\s+"
    r"service=session\s+id=(?P<session_id>\S+)\s+.*?\bdirectory=(?P<directory>\S+)\b.*\bcreated\b"
)


def _normalize_opencode_model(model: str) -> str:
    """Normalize whitespace in a provider/model identifier.

    OpenCode accepts raw provider/model IDs (e.g. ``opencode-go/kimi-k2.6``).
    Meridian preserves harness-routing prefixes; use ``--harness``
    to force routing.
    """
    normalized = model.strip()
    if not normalized:
        return ""
    provider, model_name = opencode_model_parts(normalized)
    return f"{provider.strip()}/{model_name.strip()}"


def _opencode_db_path() -> Path:
    return resolve_opencode_home_dir() / "opencode.db"


def _opencode_session_diff_path(session_id: str) -> Path:
    return resolve_opencode_home_dir() / "storage" / "session_diff" / f"{session_id}.json"


def _directory_matches_project(directory: str, project_root: Path) -> bool:
    if not directory.strip():
        return False
    try:
        return Path(directory).expanduser().resolve() == project_root.resolve()
    except OSError:
        return False


def project_opencode_spec_to_session_payload_for_project(
    spec: ResolvedLaunchSpec,
    *,
    project_root: Path,
) -> dict[str, object]:

    _ = project_root
    return project_opencode_spec_to_session_payload(spec)


def bind_opencode_spec(
    spec: ResolvedLaunchSpec,
    env: Mapping[str, str],
    child_cwd: Path,
) -> ResolvedLaunchSpec:
    """Resolve the backend version once, at bind, from the launch environment.

    The preference is the ``[harness.opencode] version`` bind put in the env; ``auto``
    probes the binary on the env's ``PATH``, and an unprobeable one gets V2. The permission
    compile and its report, the config projection, the argv guards (resume with a model, the
    bare TUI's V2 flags), the managed-primary preview and the connection all read the
    result, so none of them can disagree with another.
    """

    _ = child_cwd
    return spec.model_copy(
        update={
            "opencode_version": resolve_opencode_version(env.get(OPENCODE_VERSION_ENV), env=env)
        }
    )


def _shell_rule_identity(entry: object) -> object:
    """A rule's target: the person's own rule for a resource, deny included, stands."""

    if isinstance(entry, dict):
        rule = cast("dict[str, object]", entry)
        return (rule.get("action"), rule.get("resource"))
    return entry


# Appended to the user's ``permissions`` list, where V2 applies the last matching rule, unless
# the list already has a rule for that resource.
_USER_GRANTS = ListEntries(
    ("permissions",),
    tuple(
        {"action": rule.action, "resource": rule.resource, "effect": rule.effect}
        for rule in opencode_command_grants(
            shell_commands(primary=True, spawner=True), version="v2"
        )
    ),
    identity=_shell_rule_identity,
)


def project_opencode_primary_preview(
    spec: ResolvedLaunchSpec,
    *,
    project_root: Path,
) -> ManagedPrimaryPreview:
    version = bound_opencode_version(spec.opencode_version)
    backend = project_opencode_spec_to_serve_command(spec, host="127.0.0.1", port=0)
    backend[backend.index("--port") + 1] = "<port>"
    continuing = bool(spec.continue_session_id)
    if version == "v2":
        probe_step = ("Create the session with the requested model.",)
        attach_command = build_opencode_server_attach_command(
            spec.continue_session_id or "<session>", "http://127.0.0.1:<port>"
        )
        bootstrap_path = (
            f"/api/session/{spec.continue_session_id}" if continuing else "/api/session"
        )
    else:
        probe_step = (
            "GET /config/providers and /config; validate availability and the effective model.",
        )
        attach_command = build_opencode_attach_command(
            spec.continue_session_id or "<session>", "http://127.0.0.1:<port>"
        )
        bootstrap_path = f"/session/{spec.continue_session_id}" if continuing else "/session"
    steps = (
        (
            "Keep the existing native session's committed model; "
            + (
                "select Meridian's agent on it." if spec.agent_name else "keep its committed agent."
            ),
        )
        if continuing
        else (*probe_step,)
        if spec.model
        else ("Use native model defaults.",)
    )
    return ManagedPrimaryPreview(
        backend_command=tuple(backend),
        bootstrap_method="GET" if continuing else "POST",
        bootstrap_path=bootstrap_path,
        bootstrap_payload={}
        if continuing
        else project_opencode_spec_to_session_payload_for_project(spec, project_root=project_root),
        attach_command=attach_command,
        steps=(
            *steps,
            "Preserve inherited configuration; the bound config selects Meridian's policy agent.",
            "Launch, inspections and bootstrap share one startup deadline.",
            "Native configuration and actual message model are unavailable in dry-run.",
            "Fail on rejected configuration; no black-box fallback.",
        ),
        model=spec.model if not continuing else None,
    )


def _legacy_owns_session(project_root: Path, session_ref: str) -> bool:
    opencode_logs = resolve_opencode_home_dir() / "log"
    if not opencode_logs.is_dir():
        return False

    for candidate in opencode_logs.glob("*.log"):
        try:
            lines = candidate.read_text(encoding="utf-8", errors="ignore").splitlines()
        except OSError:
            continue
        for line in lines:
            match = OPENCODE_SESSION_CREATED_RE.match(line)
            if match is None:
                continue
            if match.group("session_id").strip() != session_ref:
                continue
            if _directory_matches_project(match.group("directory"), project_root):
                return True

    return False


def _owns_session(project_root: Path, session_ref: str) -> bool:
    normalized = session_ref.strip()
    if not normalized:
        return False

    db_path = _opencode_db_path()
    if db_path.is_file():
        try:
            with sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=0.1) as connection:
                row = connection.execute(
                    "SELECT directory FROM session WHERE id = ?",
                    (normalized,),
                ).fetchone()
        except (OSError, sqlite3.Error):
            logger.debug("Failed to query OpenCode session database %s", db_path, exc_info=True)
        else:
            if row is not None:
                return _directory_matches_project(str(row[0] or ""), project_root)

    if _opencode_session_diff_path(normalized).is_file():
        return True

    return _legacy_owns_session(project_root, normalized)


class OpenCodeAdapter(BaseHarnessAdapter[ResolvedLaunchSpec]):
    """SubprocessHarness implementation for `opencode`."""

    native_identity = True
    refused_identity_flags = frozenset(
        ["--session", "--session-id", "-s", "--continue", "-c", "--fork"]
    )
    continues_in_source_store: ClassVar[frozenset[Operation]] = frozenset({"resume", "fork"})
    tui_recovers_directory: ClassVar[bool] = True

    BASE_COMMAND: ClassVar[tuple[str, ...]] = ("opencode", "run")
    PRIMARY_BASE_COMMAND: ClassVar[tuple[str, ...]] = ("opencode",)
    _CONSUMED_FIELDS: ClassVar[frozenset[str]] = frozenset(
        {
            "prompt",
            "model",
            "model_override_explicit",
            "effort",
            "autocompact",
            "autocompact_pct",
            "skills",
            "agent",
            "adhoc_agent_payload",
            "extra_args",
            "control_root",
            "interactive",
            "continue_harness_session_id",
            "continue_fork",
            "projected_roots",
            "appended_system_prompt",
            "user_turn_content",
        }
    )
    _EXPLICITLY_IGNORED_FIELDS: ClassVar[frozenset[str]] = frozenset(
        {
            "workspace_roots",
            "reference_items",
            "task_cwd",
            "pi_harness_profile",
        }
    )

    @property
    def id(self) -> HarnessId:
        return HarnessId.OPENCODE

    @property
    def contract(self) -> HarnessContract:
        return HarnessContract(
            capabilities=self.capabilities,
            transport_ids=(TransportId.STREAMING,),
            launch_spec_cls="ResolvedLaunchSpec",
            bootstrap_mode=BootstrapMode.MANAGED_PRIMARY_ATTACH,
            workspace_roots=WorkspaceRoots.ENV,
            primary_attach_failure_policy="fallback_to_blackbox",
            sends_server_requests=True,
            primary_session_runtime_request_policy=PrimaryRuntimeRequestPolicy.SURFACE_EVENTS,
            primary_session_runtime_event_surface=(
                PrimaryRuntimeEventSurface.CONNECTION_EVENT_STREAM
            ),
        )

    @property
    def consumed_fields(self) -> frozenset[str]:
        return self._CONSUMED_FIELDS

    @property
    def explicitly_ignored_fields(self) -> frozenset[str]:
        return self._EXPLICITLY_IGNORED_FIELDS

    @property
    def capabilities(self) -> HarnessCapabilities:
        return HarnessCapabilities(
            supports_stdin_prompt=True,
            supports_session_resume=True,
            # Both wired streaming transports reject ``continue_fork``
            # (``opencode_http.py`` / ``opencode_v2_http.py`` ``_create_session``),
            # so advertising fork here would let launch policy carry it forward
            # only to fail at the connection. The policy layer downgrades an
            # unsupported fork to in-place resume with a warning.
            supports_session_fork=False,
            # V2 applies an explicit model on resume via ``POST /api/session/{id}/model``.
            # V1 cannot switch the model on resume: the streaming transport fails
            # loudly in ``OpenCodeV1Connection._create_session``, and the
            # subprocess projector fails loudly for the same request rather
            # than forwarding ``--model``.
            supports_named_primary_resume=True,
            supports_native_file_injection=False,
            terminal_surface_mode=TerminalSurfaceMode.NATIVE_INHERIT,
        )

    def pin_native_store(self, child_env: dict[str, str], store: str) -> None:
        child_env["OPENCODE_DB"] = store

    def native_store_for_launch(
        self,
        *,
        child_env: Mapping[str, str],
        child_cwd: Path,
        spawn_id: SpawnId,
        operation: Operation,
        interactive: bool,
    ) -> str:
        database = resolve_opencode_db_path(child_env)
        if str(database) == ":memory:":
            raise NativeSessionUnavailable(":memory:", "unbound")
        if not database.is_absolute():
            database = child_cwd / database
        return str(database.resolve())

    def user_settings(
        self,
        *,
        spec: ResolvedLaunchSpec,
        child_env: Mapping[str, str],
        child_cwd: Path,
    ) -> UserSettings | None:
        """V2's user config; V1 is frozen and gets none."""

        _ = child_cwd
        if bound_opencode_version(spec.opencode_version) != "v2":
            return None
        return UserSettings(resolve_opencode_user_config_file(child_env), (_USER_GRANTS,))

    def resolve_launch_spec(self, run: SpawnParams) -> ResolvedLaunchSpec:
        continue_session_id = (run.continue_harness_session_id or "").strip() or None
        normalized_model: str | None = None
        if run.model:
            normalized_model = _normalize_opencode_model(str(run.model)) or None
        if (
            normalized_model is not None
            and continue_session_id is not None
            and not run.continue_fork
            and not run.model_override_explicit
        ):
            # Exact continue replays the session's own model, and OpenCode resume
            # keeps the committed model, so a replayed token is not a switch
            # request. Drop it: V1 cannot change the model on resume and would
            # otherwise fail loudly on a no-op. An explicit ``--model`` override
            # is kept and still reaches the V1 guards (the streaming
            # ``_create_session`` raise and the ``opencode run`` subprocess
            # projector); V2 applies it via ``POST /api/session/{id}/model``.
            normalized_model = None
        return ResolvedLaunchSpec(
            codex_runtime=None,
            harness=HarnessId.OPENCODE,
            model=normalized_model,
            effort=run.effort,
            autocompact=run.autocompact,
            autocompact_pct=run.autocompact_pct,
            prompt=run.user_turn_content or run.prompt,
            continue_session_id=continue_session_id,
            continue_fork=run.continue_fork and continue_session_id is not None,
            extra_args=run.extra_args,
            interactive=run.interactive,
            projected_roots=run.projected_roots,
            appended_system_prompt=run.appended_system_prompt,
            # Every surface selects the one config agent that owns this launch's
            # prompt (when present), permission policy and workspace grants.
            agent_name=meridian_agent_id(run.agent),
            skills=(),
        )

    def build_primary_runtime_request_handler(
        self,
        *,
        launch: LaunchPaths,
        event_sink: Callable[[RawHarnessEvent], Awaitable[None]],
    ) -> ServerRequestHandler | None:
        return PermissionBroker(
            launch=launch,
            event_sink=event_sink,
            auto_reject_runtime_requests=False,
            harness_id=HarnessId.OPENCODE.value,
        )

    def project_content(
        self, content: ComposedLaunchContent, *, context: ContentProjectionContext | None = None
    ) -> ProjectedContent:
        system_prompt = render_system_instruction_blocks(content)
        reference_routing = build_reference_routing(content.reference_items)
        task_context = render_task_context(
            content.reference_items,
            reference_routing,
            content.prior_output,
        )
        user_turn = join_content_blocks(task_context, content.user_task_prompt)

        return ProjectedContent(
            system_prompt=system_prompt,
            user_turn_content=user_turn,
            reference_routing=reference_routing,
            channels=ProjectionChannels(
                system_instruction="config-agent" if system_prompt.strip() else "none",
                user_task_prompt="user-turn",
                task_context="user-turn",
            ),
        )

    def launch_env_from_config(self, config: MeridianConfig) -> dict[str, str]:
        # Bind resolves the preference against the installed binary (``bind_launch_spec``).
        return {OPENCODE_VERSION_ENV: config.harness.opencode.version}

    def project_launch_env(
        self,
        *,
        spec: ResolvedLaunchSpec,
        system_prompt_path: Path,
        env: Mapping[str, str],
        primary_mode: bool,
    ) -> dict[str, str]:
        _ = primary_mode
        permissions, _ = compile_opencode_permissions(spec)
        config = project_opencode_launch_config(
            env.get(OPENCODE_CONFIG_CONTENT_ENV),
            version=bound_opencode_version(spec.opencode_version),
            roots=spec.projected_roots,
            agent_id=spec.agent_name or meridian_agent_id(None),
            prompt_file=(
                system_prompt_path if (spec.appended_system_prompt or "").strip() else None
            ),
            permissions=permissions,
            model=None if spec.continue_session_id else spec.model,
        )
        return {OPENCODE_CONFIG_CONTENT_ENV: config}

    def seed_session(
        self,
        *,
        is_resume: bool,
        harness_session_id: str,
        passthrough_args: tuple[str, ...],
    ) -> SessionSeed:
        _ = is_resume, passthrough_args
        normalized_harness_session_id = harness_session_id.strip()
        if not normalized_harness_session_id:
            return SessionSeed()
        # Resume and fork both seed from an existing harness session id.
        return SessionSeed(session_id=normalized_harness_session_id)

    def transcript_file_facts(
        self, path: Path, *, prefix: bytes, header: Mapping[str, object] | None
    ) -> TranscriptFileFacts:
        _ = path, header
        if prefix != b"SQLite format 3\x00":
            return TranscriptFileFacts()
        return TranscriptFileFacts(
            refusal="OpenCode native history is stored in its database; "
            "use `meridian session log cN`."
        )

    def capture_dialect(self, *, kind: str, path: Path | None) -> str | None:
        if kind == "native_db" and _opencode_db_is_v2(path):
            return _OPENCODE_V2_DIALECT
        return "opencode.transcript.v1"

    def capture_observer(self, *, session_id: str, dialect: str) -> CaptureObserver:
        _ = session_id
        return OpenCodeV2Observer() if dialect == _OPENCODE_V2_DIALECT else OpenCodeObserver()

    native_store_shared: ClassVar[bool] = True

    def native_transcript_kind(self, path: Path) -> Literal["native_file", "native_db"]:
        return "native_db" if detect_opencode_db_schema(path) is not None else "native_file"

    def session_witnesses(
        self, native_store: Path, session_ids: Iterable[str]
    ) -> Mapping[str, Witness]:
        return opencode_session_witnesses(native_store, session_ids)

    def open_session_snapshot(
        self, path: Path, session_id: str
    ) -> AbstractContextManager[tuple[Witness, Iterator[dict[str, object]]]]:
        return read_opencode_snapshot(path, session_id)

    def iter_session_events(
        self, path: Path | None, session_id: str
    ) -> Iterator[dict[str, object]]:
        return iter_opencode_db_session_events(session_id=session_id, db_path=path)

    def turn_since(self, key: NativeKey, *, started_at_epoch: float) -> bool | None:
        store = Path(key.native_store)
        if not store.is_file():
            return None
        return opencode_turn_since(store, started_at_epoch)

    def resolve_native_session_file(
        self,
        *,
        session_id: str,
        native_store: Path,
    ) -> Path | None:
        return (
            native_store
            if opencode_db_any_session_exists(
                session_id=session_id,
                db_path=native_store,
            )
            else None
        )

    def read_last_model(
        self, *, session_id: str, native: Path, tail_bytes: int | None
    ) -> str | None:
        _ = tail_bytes
        return read_opencode_last_model(session_id, launch_env={"OPENCODE_DB": str(native)})

    def native_session_evidence(
        self, path: Path, *, recorded_session_id: str | None
    ) -> NativeSessionEvidence:
        return opencode_session_evidence(path, recorded_session_id)

    def resolve_session_file(
        self,
        *,
        project_root: Path,
        session_id: str,
        config_root_hint: Path | None = None,
    ) -> Path | None:
        _ = project_root
        normalized = session_id.strip()
        if not normalized:
            return None
        storage_root = config_root_hint or resolve_opencode_storage_root()
        database = (
            storage_root.parent / "opencode.db"
            if config_root_hint is not None
            else resolve_opencode_db_path()
        )
        if opencode_db_any_session_exists(session_id=normalized, db_path=database):
            return database
        matches = [
            storage_root / folder / f"{normalized}.json"
            for folder in ("session_diff", "session")
            if (storage_root / folder / f"{normalized}.json").is_file()
        ]
        if len(matches) > 1:
            raise NativeSessionUnavailable(normalized, "ambiguous_native_file")
        if not matches:
            return None
        return matches[0]

    def native_cwd(
        self,
        identity: NativeKeyFields,
        *,
        recorded_roots: Sequence[Path] = (),
    ) -> Path | None:
        _ = recorded_roots
        return opencode_native_cwd(identity)

    def _plan_native_relocate(
        self,
        identity: NativeKeyFields,
        *,
        cwd_from: Path,
        cwd_to: Path,
        native: Path | None,
    ) -> NativeRelocation | None:
        _ = native  # refused by plan_native_relocate: no transcript choice here
        return plan_opencode_relocate(identity, cwd_from=cwd_from, cwd_to=cwd_to)

    def apply_native_relocations(
        self,
        plans: Sequence[NativeRelocation],
    ) -> tuple[NativeRelocationResult, ...]:
        return apply_opencode_relocations(plans)

    def owns_untracked_session(self, *, project_root: Path, session_ref: str) -> bool:
        return _owns_session(project_root, session_ref)


def _resolve_opencode_terminal(event: RawHarnessEvent) -> TerminalEventOutcome | None:
    if event.event_type == MERIDIAN_CONNECTION_CLOSED_EVENT:
        return connection_closed_outcome(event)
    if event.event_type == "session.execution.failed":
        detail = event.payload.get("error") or event.payload.get("message")
        return TerminalEventOutcome(
            status=SpawnStatus.FAILED,
            exit_code=1,
            error=str(detail) if detail else "opencode_session_failed",
        )
    if event.event_type != "session.error":
        return None
    properties = event.payload.get("properties")
    error = (
        stringify_terminal_error(cast("dict[str, object]", properties))
        if isinstance(properties, dict)
        else stringify_terminal_error(event.payload.get("error"))
    )
    return TerminalEventOutcome(
        status=SpawnStatus.FAILED,
        exit_code=1,
        error=error or "opencode_session_error",
    )


_OPENCODE_V2_ACTIVITY_EVENTS: tuple[str, ...] = (
    "session.text.started",
    "session.text.delta",
    "session.text.ended",
    "session.reasoning.started",
    "session.reasoning.delta",
    "session.reasoning.ended",
    "session.step.started",
    "session.step.ended",
    "session.tool.input.started",
    "session.tool.called",
    "session.tool.failed",
)

# Tool and shell progress is work but not a turn start: a long tool must not look
# idle. Heartbeat-like events (usage, rename, inbox, execution.started) stay unmarked.
_OPENCODE_V2_WORK_ONLY_EVENTS: tuple[str, ...] = (
    "session.step.streamed",
    "session.tool.progress",
    "session.tool.success",
    "shell.created",
    "shell.exited",
)

# OpenCode 2 emits ``session.execution.*`` instead of ``session.idle``; the
# version dispatcher only routes 2.x streams here, so both tables can coexist.
_OPENCODE_V2_EVENT_SEMANTICS: dict[str, EventSemantics] = {
    **{
        name: EventSemantics(activity="turn_active", work=True)
        for name in _OPENCODE_V2_ACTIVITY_EVENTS
    },
    **{name: EventSemantics(work=True) for name in _OPENCODE_V2_WORK_ONLY_EVENTS},
    "session.execution.succeeded": EventSemantics(
        activity="idle",
        clears_signal=True,
        terminal=TerminalEventOutcome(status=SpawnStatus.SUCCEEDED, exit_code=0),
    ),
    "session.execution.failed": EventSemantics(activity="idle", clears_signal=True),
    # A user-initiated cancel already transitions the connection to ``stopping``
    # (via ``send_cancel``) before the server emits ``interrupted``, so the normal
    # Meridian stop path ends the drain on state — not on this event. An *unpaired*
    # interrupt (guardrail stop, internal abort) arrives with the connection still
    # ``connected``; give it a terminal so the spawn fails fast instead of idling
    # ~120s into a liveness ``connectionClosed``.
    "session.execution.interrupted": EventSemantics(
        activity="idle",
        clears_signal=True,
        terminal=TerminalEventOutcome(
            status=SpawnStatus.FAILED,
            exit_code=1,
            error="opencode_session_interrupted",
        ),
    ),
}

OPENCODE_SEMANTICS = HarnessSemantics(
    events={
        "agent_message_chunk": EventSemantics(activity="turn_active", work=True),
        "agent_thought_chunk": EventSemantics(activity="turn_active", work=True),
        "tool_call": EventSemantics(activity="turn_active", work=True),
        "tool_call_update": EventSemantics(activity="turn_active", work=True),
        "session.idle": EventSemantics(
            activity="idle",
            clears_signal=True,
            terminal=TerminalEventOutcome(status=SpawnStatus.SUCCEEDED, exit_code=0),
        ),
        "session.error": EventSemantics(clears_signal=True),
        **_OPENCODE_V2_EVENT_SEMANTICS,
        MERIDIAN_CONNECTION_CLOSED_EVENT: EventSemantics(),
    },
    payload_resolvers={
        "session.error": _resolve_opencode_terminal,
        "session.execution.failed": _resolve_opencode_terminal,
        MERIDIAN_CONNECTION_CLOSED_EVENT: _resolve_opencode_terminal,
    },
    scoped_events=frozenset(
        {
            "agent_message_chunk",
            "agent_thought_chunk",
            "tool_call",
            "tool_call_update",
            "session.idle",
            "session.error",
            *_OPENCODE_V2_ACTIVITY_EVENTS,
            "session.step.streamed",
            "session.tool.progress",
            "session.tool.success",
            "session.execution.succeeded",
            "session.execution.failed",
            "session.execution.interrupted",
        }
    ),
    scope_id_resolver=extract_opencode_session_id,
)

register_harness(
    LaunchPorts(
        harness_id=HarnessId.OPENCODE,
        adapter=OpenCodeAdapter(),
        spec_cls=ResolvedLaunchSpec,
        projections=HarnessProjectionPorts(
            subprocess_cli_args=project_opencode_spec_to_cli_args,
            permission_report=lambda spec: compile_opencode_permissions(spec)[1],
            bind_spec=bind_opencode_spec,
            managed_primary=ManagedPrimaryProjectionPorts(
                backend_command=project_opencode_spec_to_serve_command,
                bootstrap_payload=project_opencode_spec_to_session_payload_for_project,
                preview=project_opencode_primary_preview,
            ),
        ),
        semantics=OPENCODE_SEMANTICS,
    ),
    ProcessPorts(
        extractor=OPENCODE_EXTRACTOR,
        connections={TransportId.STREAMING: OpenCodeConnection},
        primary_idle_sensor=primary_idle_sensor,
        detect_ttl=detect_ttl,
    ),
)
