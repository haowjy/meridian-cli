from __future__ import annotations

import json
import secrets
import uuid
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path
from typing import ClassVar, cast

import structlog

from meridian.lib.config.loader import resolve_pi_harness_profile
from meridian.lib.core.domain import SpawnStatus
from meridian.lib.core.types import HarnessId, SpawnId, TransportId
from meridian.lib.harness.adapter import (
    BootstrapMode,
    HarnessCapabilities,
    HarnessContract,
    HarnessPrelaunchState,
    NativePrimaryRuntimeMetadata,
    NativeRelocation,
    NativeRelocationResult,
    RecordConfigDirFn,
    SpawnParams,
    TranscriptFileFacts,
    TranscriptView,
    WorkspaceRoots,
)
from meridian.lib.harness.adapter_base import BaseHarnessAdapter
from meridian.lib.harness.bundle import (
    HarnessProjectionPorts,
    LaunchPorts,
    ProcessPorts,
    register_harness,
)
from meridian.lib.harness.common import summed_tokens
from meridian.lib.harness.connections.base import RawHarnessEvent
from meridian.lib.harness.connections.pi_rpc import BASE_COMMAND_PI, PiRpcConnection
from meridian.lib.harness.extractors.pi import PI_EXTRACTOR
from meridian.lib.harness.legacy_native_stores import pi_session_evidence
from meridian.lib.harness.model_observation import iter_json_objects, nested_str
from meridian.lib.harness.pi_boundary import read_boundary
from meridian.lib.harness.pi_identity import resolve_session_file, verify_identity
from meridian.lib.harness.pi_idle import CACHE_RETENTION_ENV, detect_ttl
from meridian.lib.harness.pi_journal import project_pi_reopen_default
from meridian.lib.harness.pi_lifecycle_events import (
    PI_PHASE_EVENT_TYPE,
    redact_pi_command_for_history,
)
from meridian.lib.harness.pi_paths import (
    pi_meridian_state_dir_env_override,
    resolve_pi_agent_dir,
    resolve_pi_session_dir,
)
from meridian.lib.harness.pi_relocate import (
    apply_pi_relocations,
    pi_native_cwd,
    plan_pi_relocate,
)
from meridian.lib.harness.pi_runtime_resolver import (
    PiRuntimeResolutionError,
    resolve_pi_runtime,
)
from meridian.lib.harness.projections.permissions_pi import compile_pi_permissions
from meridian.lib.harness.projections.pi_extension_projection import (
    PiExtensionLaunchProfile,
    default_extra_extension_path,
    resolve_extra_pi_extension_entrypoints,
    resolve_pi_extension_entrypoints,
)
from meridian.lib.harness.projections.project_pi_native_tui import (
    project_pi_native_tui_spec_to_cli_args,
)
from meridian.lib.harness.projections.project_pi_rpc import (
    project_pi_spec_to_cli_args,
)
from meridian.lib.harness.projections.tool_extension_policy import (
    LEGACY_PI_POLICY_ENV,
    TOOL_EVALUATOR_ENV,
    TOOL_POLICY_ENV,
    evaluator_argv,
)
from meridian.lib.harness.semantics import (
    MERIDIAN_CONNECTION_CLOSED_EVENT,
    PI_CANCELLED_STOP_REASONS,
    EventSemantics,
    HarnessSemantics,
    TerminalEventOutcome,
    connection_closed_outcome,
    stringify_terminal_error,
)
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
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text
from meridian.lib.state import pi_lifecycle
from meridian.lib.state.history_index import HistoryIndexIncomplete
from meridian.lib.state.native_identity import (
    LaunchIntent,
    NativeIdentity,
    NativeIdentityError,
    NativeKeyFields,
    NativeSessionEvidence,
    Operation,
    PostExit,
)
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.spawn.repository import SpawnStateQuarantined
from meridian.lib.state.spawn_aggregate import mutate_published_spawn_artifact
from meridian.lib.state.spawn_ownership import owned_parent_ids
from meridian.lib.state.spawn_status import read_derived
from meridian.lib.streaming.control_socket import control_socket_path
from meridian.lib.utils.json_shapes import json_object
from meridian.lib.utils.jsonl import reverse_json_objects

logger = structlog.get_logger(__name__)

PI_OWED_PARENT_IDS_ENV = "_MERIDIAN_PI_OWED_PARENT_IDS"
PI_CONTROL_SOCKET_ENV = "_MERIDIAN_PI_CONTROL_SOCKET"
PI_LAUNCH_PROMPT_ENV = "_MERIDIAN_PI_LAUNCH_PROMPT"
# Carries a resume's recorded store between Meridian's own calls; Pi gets it as --session-dir.
_PI_PINNED_STORE_ENV = "_MERIDIAN_PI_SESSION_STORE"
# A nested launch derives its own scope, endpoint, prompt and store; the managed-bash task
# that ran this launcher is not its child's.
_PI_FORBIDDEN_CHILD_ENV = frozenset(
    {
        LEGACY_PI_POLICY_ENV,
        PI_OWED_PARENT_IDS_ENV,
        PI_CONTROL_SOCKET_ENV,
        PI_LAUNCH_PROMPT_ENV,
        _PI_PINNED_STORE_ENV,
        "_MERIDIAN_PI_BASH_ID",
        "_MERIDIAN_PI_BASH_HOLD_DIR",
    }
)


def _pi_owed_parent_ids(
    *,
    runtime_root: Path,
    spawn_id: SpawnId,
) -> tuple[str, ...]:
    """Resolve the delivery parents this Pi session's watcher must honor.

    A resumed primary owns the results its crashed generation's children produce,
    so the launch hands the extension the same parent set ``spawn collect``
    computes instead of re-deriving generations in TypeScript. A failed read
    leaves the extension its own direct children, as before the scope existed.
    """

    try:
        return owned_parent_ids(runtime_root, read_derived(runtime_root, str(spawn_id)))
    except (
        HistoryIndexIncomplete,
        OSError,
        SpawnStateQuarantined,
    ) as exc:
        logger.warning(
            "pi_owed_parent_scope_unavailable",
            spawn_id=str(spawn_id),
            error=str(exc),
        )
        return ()


def _write_pi_runtime_metadata_sidecar(
    *,
    launch: LaunchPaths,
    payload: dict[str, str | None],
) -> None:

    if payload.get("runtime_path") is None:
        return
    mutate_published_spawn_artifact(
        launch.runtime_root,
        launch.spawn_id,
        lambda: atomic_write_text(
            launch.pi_runtime_meta,
            json.dumps(payload, separators=(",", ":")) + "\n",
            permissions=PRIVATE_FILE_MODE,
        ),
    )


def _project_pi_subprocess_cli_args(
    spec: ResolvedLaunchSpec,
    *,
    base_command: tuple[str, ...],
) -> list[str]:
    if spec.interactive:
        return project_pi_native_tui_spec_to_cli_args(spec, base_command=base_command)
    return project_pi_spec_to_cli_args(spec, base_command=base_command)


class PiAdapter(BaseHarnessAdapter[ResolvedLaunchSpec]):
    """Pi harness implementation for native installed ``pi`` launches."""

    native_identity = True
    refused_identity_flags = frozenset(
        [
            "--session",
            "-c",
            "--continue",
            "-r",
            "--resume",
            "--session-dir",
            "--session-id",
            "--fork",
            "--no-session",
        ]
    )
    continues_in_source_store: ClassVar[frozenset[Operation]] = frozenset({"resume"})
    tui_recovers_directory: ClassVar[bool] = True
    resolves_untracked_source = True

    BASE_COMMAND: ClassVar[tuple[str, ...]] = BASE_COMMAND_PI
    PRIMARY_BASE_COMMAND: ClassVar[tuple[str, ...]] = ("pi",)
    _CONSUMED_FIELDS: ClassVar[frozenset[str]] = frozenset(
        {
            "prompt",
            "model",
            "effort",
            "autocompact",
            "autocompact_pct",
            "extra_args",
            "control_root",
            "interactive",
            "continue_harness_session_id",
            "continue_fork",
            "agent",
            "appended_system_prompt",
            "user_turn_content",
            "projected_roots",
            "pi_harness_profile",
        }
    )
    _EXPLICITLY_IGNORED_FIELDS: ClassVar[frozenset[str]] = frozenset(
        {
            "workspace_roots",
            "skills",
            "adhoc_agent_payload",
            "model_override_explicit",
            "reference_items",
            "task_cwd",
        }
    )

    @property
    def id(self) -> HarnessId:
        return HarnessId.PI

    @property
    def contract(self) -> HarnessContract:
        return HarnessContract(
            capabilities=self.capabilities,
            transport_ids=(TransportId.STREAMING,),
            launch_spec_cls="ResolvedLaunchSpec",
            bootstrap_mode=BootstrapMode.SUBPROCESS_ONLY,
            workspace_roots=WorkspaceRoots.UNRESTRICTED,
            primary_stderr_log=True,
            forbidden_child_env_keys=_PI_FORBIDDEN_CHILD_ENV,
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
            supports_session_fork=True,
            supports_named_primary_resume=True,
            supports_native_file_injection=False,
            terminal_surface_mode=TerminalSurfaceMode.PTY_MEDIATED,
        )

    def native_store_for_launch(
        self,
        *,
        child_env: Mapping[str, str],
        child_cwd: Path,
        spawn_id: SpawnId,
        operation: Operation,
        interactive: bool,
    ) -> str:
        _ = spawn_id, operation, interactive
        pinned = child_env.get(_PI_PINNED_STORE_ENV, "").strip()
        return pinned or str(resolve_pi_session_dir(env=child_env, cwd=child_cwd))

    def pin_native_store(self, child_env: dict[str, str], store: str) -> None:
        child_env[_PI_PINNED_STORE_ENV] = store

    def assign_session_id(self, intent: LaunchIntent, *, store: Path) -> str | None:
        _ = store
        return intent.source_session_id if intent.operation == "resume" else str(uuid.uuid4())

    def transcript_file_facts(
        self, path: Path, *, prefix: bytes, header: Mapping[str, object] | None
    ) -> TranscriptFileFacts:
        _ = path, prefix
        return TranscriptFileFacts(
            header=header is not None and header.get("type") == "session" and bool(header.get("id"))
        )

    def reopen_projector(self) -> Callable[[str], TranscriptView] | None:
        return project_pi_reopen_default

    def resolve_native_session_file(self, *, session_id: str, native_store: Path) -> Path | None:
        return resolve_session_file(native_store, session_id, pending=True)

    def read_last_model(
        self, *, session_id: str, native: Path, tail_bytes: int | None
    ) -> str | None:
        _ = session_id
        last: str | None = None
        fallback: str | None = None
        for payload in iter_json_objects(native, tail_bytes):
            event_type = payload.get("type")
            if event_type == "model_change":
                last = nested_str(payload, "modelId") or last
            elif event_type == "session":
                fallback = (
                    nested_str(payload, "model")
                    or nested_str(payload, "model", "modelId")
                    or fallback
                )
        return last or fallback

    def read_context_tokens(self, *, session_id: str, native: Path) -> int | None:
        _ = session_id
        with native.open("rb") as handle:
            for row in reverse_json_objects(handle):
                # Pi records only the size before a compaction.
                if row.get("type") == "compaction":
                    return None
                message = json_object(row.get("message")) or {}
                usage = json_object(message.get("usage")) or {}
                tokens = summed_tokens(usage, "input", "cacheRead", "cacheWrite")
                if message.get("role") == "assistant" and tokens is not None:
                    return tokens
        return None

    def native_session_evidence(
        self, path: Path, *, recorded_session_id: str | None
    ) -> NativeSessionEvidence:
        _ = recorded_session_id
        return pi_session_evidence(path)

    def native_cwd(
        self,
        identity: NativeKeyFields,
        *,
        recorded_roots: Sequence[Path] = (),
    ) -> Path | None:
        return pi_native_cwd(identity, recorded_roots=recorded_roots)

    def _plan_native_relocate(
        self,
        identity: NativeKeyFields,
        *,
        cwd_from: Path,
        cwd_to: Path,
        native: Path | None,
    ) -> NativeRelocation | None:
        _ = native  # refused by plan_native_relocate: no transcript choice here
        return plan_pi_relocate(identity, cwd_from=cwd_from, cwd_to=cwd_to)

    def apply_native_relocations(
        self,
        plans: Sequence[NativeRelocation],
    ) -> tuple[NativeRelocationResult, ...]:
        return apply_pi_relocations(plans)

    def bind_launch_paths(
        self, spec: ResolvedLaunchSpec, *, launch: LaunchPaths
    ) -> ResolvedLaunchSpec:
        return spec.model_copy(update={"prompt_file_path": launch.system_prompt.as_posix()})

    def resolve_launch_spec(self, run: SpawnParams) -> ResolvedLaunchSpec:
        continue_session_id = (run.continue_harness_session_id or "").strip() or None
        agent_name = (run.agent or "").strip() or None
        if run.pi_harness_profile is not None:
            pi_profile = run.pi_harness_profile
        else:
            pi_profile = resolve_pi_harness_profile(project_root=run.control_root)
        prompt_mode = (
            ("replace" if agent_name else "append") if run.appended_system_prompt else "none"
        )
        meridian_entrypoints = resolve_pi_extension_entrypoints(
            PiExtensionLaunchProfile(
                background_tasks_enabled=pi_profile.background_tasks_enabled(),
                spawn_watch_enabled=pi_profile.spawn_watch.enabled,
                interactive=run.interactive,
                prompt_mode=prompt_mode,
            ),
        )
        extra_entrypoints: tuple[str, ...] = ()
        if pi_profile.load_all_pi_extensions:
            extra_roots = (
                tuple(Path(path).expanduser() for path in pi_profile.extra_extension_paths)
                if pi_profile.extra_extension_paths
                else (default_extra_extension_path(),)
            )
            extra_entrypoints = resolve_extra_pi_extension_entrypoints(extra_roots)
        entrypoints = meridian_entrypoints + extra_entrypoints
        return ResolvedLaunchSpec(
            harness=HarnessId.PI,
            model=str(run.model).strip() if run.model else None,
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
            pi_extension_entrypoints=entrypoints,
            load_all_pi_extensions=pi_profile.load_all_pi_extensions,
            agent_name=agent_name,
            skills=(),
        )

    def prepare_prelaunch(
        self,
        *,
        launch: LaunchPaths,
        identity: NativeIdentity | None,
        child_cwd: Path,
        child_env: dict[str, str],
        resolved_harness_session_id: str,
        record_effective_config_dir: RecordConfigDirFn | None = None,
    ) -> HarnessPrelaunchState:
        _ = identity, resolved_harness_session_id, record_effective_config_dir
        runtime_root = launch.runtime_root
        spawn_id = launch.spawn_id
        role = child_env.get("MERIDIAN_SESSION_ROLE", "").strip().lower()
        launch_role = "primary" if role == "primary" else "spawned"
        try:
            resolved_runtime = resolve_pi_runtime(env=child_env, role=launch_role)
        except PiRuntimeResolutionError:
            raise
        except Exception as exc:
            raise PiRuntimeResolutionError(str(exc)) from exc

        # Only finalize_native_identity reads the pin; Pi has its store as --session-dir.
        child_env.pop(_PI_PINNED_STORE_ENV, None)
        agent_dir = child_env.get("PI_CODING_AGENT_DIR", "").strip()
        state_dir_overrides = pi_meridian_state_dir_env_override(
            env=child_env,
            runtime_root=runtime_root,
        )
        child_env.update(state_dir_overrides)
        env_overrides: dict[str, str] = {
            "MERIDIAN_PI_BINARY": resolved_runtime.binary_path,
            "_MERIDIAN_PI_SESSION_BOUNDARY_PATH": str(launch.pi_session_boundary.resolve()),
            "_MERIDIAN_PI_SESSION_BOUNDARY_NONCE": secrets.token_hex(32),
        }
        if launch_role == "primary":
            owed_parents = _pi_owed_parent_ids(
                runtime_root=runtime_root,
                spawn_id=spawn_id,
            )
            if owed_parents:
                env_overrides[PI_OWED_PARENT_IDS_ENV] = ",".join(owed_parents)
            env_overrides[PI_CONTROL_SOCKET_ENV] = str(control_socket_path(runtime_root, spawn_id))

        _write_pi_runtime_metadata_sidecar(
            launch=launch,
            payload={
                "runtime_kind": resolved_runtime.runtime_kind,
                "runtime_path": resolved_runtime.binary_path,
                "runtime_version": resolved_runtime.runtime_version,
                "auth_policy": "shared-pi-agent-dir",
            },
        )
        return HarnessPrelaunchState(
            env_overrides=env_overrides,
            metadata={
                "pi_runtime_kind": resolved_runtime.runtime_kind,
                "pi_runtime_path": resolved_runtime.binary_path,
                "pi_runtime_version": resolved_runtime.runtime_version,
                "pi_runtime_agent_dir": agent_dir,
                "pi_runtime_auth_policy": "shared-pi-agent-dir",
            },
        )

    def observe_after_exit(
        self,
        identity: NativeIdentity,
        entry: NativeKeyFields,
        *,
        child_env: Mapping[str, str],
        child_cwd: Path,
        pid: int | None,
        started_at_epoch: float | None,
    ) -> PostExit:
        try:
            verify_identity(identity)
        except NativeIdentityError as exc:
            return PostExit(entry_error=exc)
        path = child_env.get("_MERIDIAN_PI_SESSION_BOUNDARY_PATH")
        nonce = child_env.get("_MERIDIAN_PI_SESSION_BOUNDARY_NONCE")
        return read_boundary(Path(path), nonce=nonce, pid=pid) if path and nonce else PostExit()

    def uses_native_primary_metadata(self) -> bool:
        return self.contract.bootstrap_mode is BootstrapMode.SUBPROCESS_ONLY

    def native_primary_runtime_metadata(
        self,
        state: HarnessPrelaunchState,
    ) -> NativePrimaryRuntimeMetadata:
        def _text(field: str) -> str | None:
            raw = state.metadata.get(field)
            if not isinstance(raw, str):
                return None
            return raw.strip() or None

        return NativePrimaryRuntimeMetadata(
            runtime_kind=_text("pi_runtime_kind"),
            runtime_path=_text("pi_runtime_path"),
            runtime_version=_text("pi_runtime_version"),
            auth_policy=_text("pi_runtime_auth_policy"),
        )

    def resolve_primary_command(
        self,
        command: tuple[str, ...],
        *,
        state: HarnessPrelaunchState,
    ) -> tuple[str, ...]:
        if not command:
            return command
        runtime_path = (state.metadata.get("pi_runtime_path") or "").strip()
        if not runtime_path:
            return command
        return (runtime_path, *command[1:])

    def redact_primary_command(self, command: tuple[str, ...]) -> tuple[str, ...]:
        return tuple(redact_pi_command_for_history(command))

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
                system_instruction="system-field" if system_prompt.strip() else "none",
                user_task_prompt="user-turn",
                task_context="user-turn",
            ),
        )

    def cache_env(self, *, interactive: bool, primary_mode: bool) -> dict[str, str]:
        _ = primary_mode
        return {CACHE_RETENTION_ENV: "long"} if interactive else {}

    def env_defaults(self, *, run: SpawnParams, env: Mapping[str, str]) -> dict[str, str]:
        return {
            "PI_CODING_AGENT_DIR": str(resolve_pi_agent_dir(env=env)),
            **self.cache_env(interactive=run.interactive, primary_mode=False),
        }

    def project_launch_env(
        self,
        *,
        spec: ResolvedLaunchSpec,
        system_prompt_path: Path,
        env: Mapping[str, str],
        primary_mode: bool,
    ) -> dict[str, str]:
        """Pass the bound policy, the evaluator that reads it, and the launch-prompt flag to
        Pi's extensions.

        A bundle built before the rename still reads the old policy name, and now fails open
        when its variable is unset; both names carry the policy.
        """

        _ = system_prompt_path, env, primary_mode
        permissions, _ = compile_pi_permissions(spec)
        policy = permissions.extension_policy
        overrides: dict[str, str] = {}
        if policy is not None:
            encoded = policy.model_dump_json()
            overrides = {
                TOOL_POLICY_ENV: encoded,
                LEGACY_PI_POLICY_ENV: encoded,
                TOOL_EVALUATOR_ENV: json.dumps(evaluator_argv()),
            }
        if spec.interactive and spec.prompt:
            # Same condition as the prompt argument in project_pi_native_tui: the
            # meridian-message extension binds only after that prompt has started.
            overrides[PI_LAUNCH_PROMPT_ENV] = "1"
        return overrides

    def resolve_session_file(
        self,
        *,
        project_root: Path,
        session_id: str,
        config_root_hint: Path | None = None,
    ) -> Path | None:
        if config_root_hint is None:
            return None
        return resolve_session_file(config_root_hint, session_id, pending=True)


def _latest_pi_assistant_candidate(
    messages: list[object],
) -> dict[str, object] | None:
    for message_obj in reversed(messages):
        if not isinstance(message_obj, dict):
            continue
        message = cast("dict[str, object]", message_obj)
        # Pi emits the native role literally.  Do not accept a visually similar
        # role here: validation and classification must select the same message.
        if message.get("role") == "assistant":
            return message
    return None


def _decode_pi_assistant_candidate(
    candidate: dict[str, object],
) -> TerminalEventOutcome | None:
    reason_obj = candidate.get("stopReason")
    if not isinstance(reason_obj, str):
        return None
    stop_reason = reason_obj.strip().lower()
    if stop_reason == "error":
        return TerminalEventOutcome(
            status=SpawnStatus.FAILED,
            exit_code=1,
            error=stringify_terminal_error(candidate.get("errorMessage")) or "pi_stop_error",
        )
    if stop_reason in PI_CANCELLED_STOP_REASONS:
        return TerminalEventOutcome(status=SpawnStatus.CANCELLED, exit_code=130, error="cancelled")
    if stop_reason in {"stop", "tooluse", "length"}:
        return TerminalEventOutcome(status=SpawnStatus.SUCCEEDED, exit_code=0)
    return None


def _resolve_pi_terminal(event: RawHarnessEvent) -> TerminalEventOutcome | None:
    if event.event_type == MERIDIAN_CONNECTION_CLOSED_EVENT:
        return connection_closed_outcome(event)
    if event.event_type == "response":
        command = str(event.payload.get("command", "")).strip().lower()
        is_inject_response = event.payload.get("meridian_control_action") == "inject"
        if command == "prompt" and event.payload.get("success") is False and not is_inject_response:
            error = stringify_terminal_error(event.payload.get("error")) or "pi_prompt_rejected"
            return TerminalEventOutcome(status=SpawnStatus.FAILED, exit_code=1, error=error)
        return None

    return None


def _resolve_pi_agent_end(event: RawHarnessEvent) -> TerminalEventOutcome | None:
    """Resolve one low-level attempt without treating it as session completion."""

    messages = event.payload.get("messages")
    if not isinstance(messages, list):
        return TerminalEventOutcome(
            status=SpawnStatus.FAILED,
            exit_code=1,
            error="pi_agent_end_missing_messages",
        )
    candidate = _latest_pi_assistant_candidate(cast("list[object]", messages))
    if candidate is None:
        return TerminalEventOutcome(
            status=SpawnStatus.FAILED,
            exit_code=1,
            error="pi_agent_end_missing_outcome",
        )
    outcome = _decode_pi_assistant_candidate(candidate)
    if outcome is None:
        return TerminalEventOutcome(
            status=SpawnStatus.FAILED,
            exit_code=1,
            error="pi_agent_end_missing_outcome",
        )
    return outcome


def _resolve_pi_settled(event: RawHarnessEvent) -> TerminalEventOutcome | None:
    """Decode only explicit settlement failures; success is resolved per session."""

    aborted = event.payload.get("aborted")
    if not isinstance(aborted, bool):
        return TerminalEventOutcome(
            status=SpawnStatus.FAILED,
            exit_code=1,
            error="pi_invalid_agent_settled",
        )
    if aborted:
        return TerminalEventOutcome(status=SpawnStatus.CANCELLED, exit_code=130, error="cancelled")
    # A valid non-aborted settlement has no standalone outcome.  The per-session
    # lifecycle owner resolves it from the private attempt retained at agent_end.
    return None


PI_SEMANTICS = HarnessSemantics(
    events={
        "agent_start": EventSemantics(activity="turn_active"),
        "turn_start": EventSemantics(activity="turn_active"),
        "message_start": EventSemantics(activity="turn_active"),
        "message_update": EventSemantics(activity="turn_active"),
        "tool_execution_start": EventSemantics(activity="turn_active"),
        "tool_execution_update": EventSemantics(activity="turn_active"),
        # A turn/low-level attempt is not a session-level idle boundary.  Pi
        # may retry, compact, or continue after either event.
        "turn_end": EventSemantics(),
        "agent_end": EventSemantics(),
        "agent_settled": EventSemantics(activity="idle", clears_signal=True),
        "auto_retry_start": EventSemantics(activity="turn_active"),
        "auto_retry_end": EventSemantics(activity="turn_active"),
        "compaction_start": EventSemantics(activity="turn_active"),
        # Ends the compaction operation, not the agent run. Pi's tracker
        # combines both facts before exposing parent idleness.
        "compaction_end": EventSemantics(activity="idle"),
        # Branch-summary retries and queued continuations are not a complete
        # native activity pair. Real compaction and run events carry supported
        # execution activity; these notifications are retained as raw facts.
        "summarization_retry_scheduled": EventSemantics(),
        "summarization_retry_attempt_start": EventSemantics(),
        "summarization_retry_finished": EventSemantics(),
        "queue_update": EventSemantics(),
        "response": EventSemantics(),
        MERIDIAN_CONNECTION_CLOSED_EVENT: EventSemantics(),
    },
    payload_resolvers={
        "agent_end": _resolve_pi_agent_end,
        "agent_settled": _resolve_pi_settled,
        "response": _resolve_pi_terminal,
        MERIDIAN_CONNECTION_CLOSED_EVENT: _resolve_pi_terminal,
    },
)


def _event_sinks(launch: LaunchPaths) -> tuple[Callable[[RawHarnessEvent], None], ...]:
    def lifecycle_sink(event: RawHarnessEvent) -> None:
        if event.event_type != PI_PHASE_EVENT_TYPE:
            return
        phase = event.payload.get("phase")
        if isinstance(phase, str) and phase.strip():
            pi_lifecycle.record(launch, pi_lifecycle.PiLifecycle.model_validate(event.payload))

    return (lifecycle_sink,)


register_harness(
    LaunchPorts(
        harness_id=HarnessId.PI,
        adapter=PiAdapter(),
        spec_cls=ResolvedLaunchSpec,
        projections=HarnessProjectionPorts(
            subprocess_cli_args=_project_pi_subprocess_cli_args,
            permission_report=lambda spec: compile_pi_permissions(spec)[1],
        ),
        semantics=PI_SEMANTICS,
    ),
    ProcessPorts(
        extractor=PI_EXTRACTOR,
        connections={TransportId.STREAMING: PiRpcConnection},
        event_sinks=_event_sinks,
        detect_ttl=detect_ttl,
    ),
)
