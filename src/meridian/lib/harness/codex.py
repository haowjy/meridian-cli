import json
import logging
import os
import sqlite3
import time
from collections.abc import Awaitable, Callable, Mapping
from contextlib import suppress
from pathlib import Path
from typing import ClassVar, cast
from uuid import uuid4

from meridian.lib.core.domain import SpawnStatus
from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.core.types import HarnessId, SpawnId, TransportId
from meridian.lib.harness.adapter import (
    BootstrapMode,
    HarnessCapabilities,
    HarnessContract,
    PreExecSessionRequest,
    RunPromptPolicy,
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
from meridian.lib.harness.codex_idle import (
    CODEX_NATIVE_IDLE_HOOK,
    primary_idle_sensor,
)
from meridian.lib.harness.codex_rollout import (
    CODEX_ROLLOUT_FILENAME_RE,
    find_rollout,
    materialize_fork_rollout,
    resolve_codex_home,
    rollout_candidates,
)
from meridian.lib.harness.codex_settings import (
    codex_mcp_registration_hint,
    codex_network_config_warnings,
)
from meridian.lib.harness.common import extract_codex_thread_id, summed_tokens
from meridian.lib.harness.connections.base import (
    PrimaryRuntimeEventSurface,
    PrimaryRuntimeRequestPolicy,
    RawHarnessEvent,
    ServerRequestHandler,
)
from meridian.lib.harness.connections.codex_ws import CodexConnection
from meridian.lib.harness.extractors.codex import CODEX_EXTRACTOR
from meridian.lib.harness.launch_types import (
    PORT_PLACEHOLDER,
    ManagedPrimaryPreview,
    OutgoingRequest,
)
from meridian.lib.harness.legacy_native_stores import codex_session_evidence
from meridian.lib.harness.model_observation import iter_json_objects, nested_str
from meridian.lib.harness.passthrough.codex import build_codex_attach_command
from meridian.lib.harness.permission_broker import PermissionBroker
from meridian.lib.harness.projections.native_config import reject_removed_codex_native_config
from meridian.lib.harness.projections.permissions_codex import (
    compile_codex_permissions,
    effective_codex_policy,
)
from meridian.lib.harness.projections.project_codex_streaming import (
    project_codex_inject_request,
    project_codex_spec_to_appserver_command,
    project_codex_spec_to_thread_request,
    project_codex_turn_request,
)
from meridian.lib.harness.projections.tool_extension_policy import TOOL_POLICY_ENV
from meridian.lib.harness.semantics import (
    MERIDIAN_CONNECTION_CLOSED_EVENT,
    EventSemantics,
    HarnessSemantics,
    PrimaryEventScope,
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
    standing_instructions_digest,
)
from meridian.lib.launch.launch_types import (
    CodexRuntimeResolution,
    CompositionWarning,
    ResolvedLaunchSpec,
    TerminalSurfaceMode,
)
from meridian.lib.state.native_identity import LaunchIntent, NativeSessionEvidence, Operation
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.utils.json_shapes import json_object
from meridian.lib.utils.jsonl import reverse_json_objects

logger = logging.getLogger(__name__)


def _fork_rollout_path(*, source_path: Path, source_session_id: str, new_session_id: str) -> Path:
    source_name = source_path.name
    if source_session_id in source_name:
        return source_path.with_name(source_name.replace(source_session_id, new_session_id, 1))
    return source_path.with_name(f"{source_path.stem}-{new_session_id}{source_path.suffix}")


def _reconcile_failed_codex_fork(
    *,
    connection: sqlite3.Connection | None,
    db_path: Path,
    new_session_id: str | None,
    target_rollout_path: Path | None,
    original_error: Exception,
) -> bool:
    """Reconcile an ambiguous DB outcome before compensating the rollout."""

    if connection is not None:
        with suppress(sqlite3.Error):
            connection.rollback()
    if new_session_id is None or target_rollout_path is None or not target_rollout_path.exists():
        return False

    try:
        check_connection = sqlite3.connect(str(db_path), timeout=10)
        try:
            committed = (
                check_connection.execute(
                    "SELECT 1 FROM threads WHERE id = ?",
                    (new_session_id,),
                ).fetchone()
                is not None
            )
        finally:
            check_connection.close()
    except sqlite3.Error as reconciliation_error:
        raise RuntimeError(
            "Failed to reconcile Codex fork registration; preserving the rollout at "
            f"{target_rollout_path}: {reconciliation_error}"
        ) from original_error

    if committed:
        return True
    try:
        target_rollout_path.unlink(missing_ok=True)
    except OSError as cleanup_error:
        raise RuntimeError(
            f"Failed to remove unregistered Codex fork rollout {target_rollout_path}: "
            f"{cleanup_error}"
        ) from original_error
    return False


def project_codex_spec_to_thread_request_for_project(
    spec: ResolvedLaunchSpec,
    *,
    project_root: Path,
) -> tuple[str, dict[str, object]]:

    return project_codex_spec_to_thread_request(spec, cwd=str(project_root))


def _previewed_session(spec: ResolvedLaunchSpec) -> ResolvedLaunchSpec:
    """``spec`` as a launch would bind it: a fork copies its source's rollout first, then
    resumes the copy."""

    if not spec.continue_fork:
        return spec
    return spec.model_copy(
        update={"continue_session_id": "<forked thread>", "continue_fork": False}
    )


def project_codex_spawn_requests(
    spec: ResolvedLaunchSpec,
    *,
    project_root: Path,
) -> tuple[OutgoingRequest, ...]:

    spec = _previewed_session(spec)
    thread_id = spec.continue_session_id or "<thread>"
    requests = [project_codex_spec_to_thread_request_for_project(spec, project_root=project_root)]
    if spec.codex_runtime is not None and spec.codex_runtime.replacement_instructions:
        requests.append(
            project_codex_inject_request(thread_id, spec.codex_runtime.replacement_instructions)
        )
    requests.append(project_codex_turn_request(thread_id, spec.prompt))
    return tuple(OutgoingRequest(method=method, params=params) for method, params in requests)


def project_codex_primary_preview(
    spec: ResolvedLaunchSpec,
    *,
    project_root: Path,
) -> ManagedPrimaryPreview:

    spec = _previewed_session(spec)
    backend = project_codex_spec_to_appserver_command(spec, host="127.0.0.1", port=PORT_PLACEHOLDER)
    method, payload = project_codex_spec_to_thread_request_for_project(
        spec,
        project_root=project_root,
    )
    session_id = spec.continue_session_id or "<session>"
    steps = [
        "Start the owned Codex app-server and wait for its WebSocket endpoint.",
        "Bootstrap or resume the native thread over JSON-RPC.",
    ]
    if spec.codex_runtime is not None and spec.codex_runtime.replacement_instructions:
        inject, params = project_codex_inject_request(
            session_id, spec.codex_runtime.replacement_instructions
        )
        steps.append(f"Replace the instructions the thread holds: {inject} {json.dumps(params)}")
    steps.append("Attach the Codex TUI to the managed thread; no black-box fallback.")
    return ManagedPrimaryPreview(
        backend_command=tuple(backend),
        bootstrap_method="POST",
        bootstrap_path=method,
        bootstrap_payload=payload,
        attach_command=build_codex_attach_command(
            session_id,
            f"ws://127.0.0.1:{PORT_PLACEHOLDER}",
            spec.user_turn_content,
        ),
        steps=tuple(steps),
        model=spec.model,
    )


def _owns_session(project_root: Path, session_ref: str) -> bool:
    normalized = session_ref.strip()
    if not normalized:
        return False

    resolved_repo = project_root.resolve()
    codex_root = resolve_codex_home(os.environ) / "sessions"
    if not codex_root.is_dir():
        return False

    for candidate in rollout_candidates(codex_root, normalized):
        try:
            with candidate.open("r", encoding="utf-8", errors="ignore") as handle:
                for _ in range(5):
                    line = handle.readline()
                    if not line:
                        break
                    raw_payload_obj = json.loads(line)
                    if not isinstance(raw_payload_obj, dict):
                        continue
                    payload_obj = cast("dict[str, object]", raw_payload_obj)
                    if payload_obj.get("type") != "session_meta":
                        continue
                    raw_payload = payload_obj.get("payload")
                    if not isinstance(raw_payload, dict):
                        continue
                    payload = cast("dict[str, object]", raw_payload)
                    session_id = payload.get("id")
                    cwd = payload.get("cwd")
                    if not isinstance(session_id, str) or session_id.strip() != normalized:
                        continue
                    if not isinstance(cwd, str):
                        continue
                    try:
                        cwd_matches = Path(cwd).expanduser().resolve() == resolved_repo
                    except OSError:
                        continue
                    if cwd_matches:
                        return True
        except (OSError, json.JSONDecodeError):
            continue

    return False


_WORKING_RULES = """\
On Codex:
- Edit files with `apply_patch`, not shell commands.
- Your updates are hidden once you finish, so put everything the user needs
  in the final message."""


class CodexAdapter(BaseHarnessAdapter[ResolvedLaunchSpec]):
    """SubprocessHarness implementation for `codex`."""

    native_identity = True
    refused_identity_flags = frozenset(["--session-id", "--resume", "--fork"])
    continues_in_source_store: ClassVar[frozenset[Operation]] = frozenset({"resume", "fork"})

    PRIMARY_BASE_COMMAND: ClassVar[tuple[str, ...]] = ("codex",)
    _CONSUMED_FIELDS: ClassVar[frozenset[str]] = frozenset(
        {
            "model",
            "effort",
            "autocompact",
            "autocompact_pct",
            "prompt",
            "continue_harness_session_id",
            "continue_fork",
            "extra_args",
            "interactive",
            "projected_roots",
            "control_root",
            "agent",
            "adhoc_agent_payload",
            "appended_system_prompt",
            "user_turn_content",
        }
    )
    _EXPLICITLY_IGNORED_FIELDS: ClassVar[frozenset[str]] = frozenset(
        {
            "workspace_roots",
            "skills",
            "model_override_explicit",
            "reference_items",
            "task_cwd",
            "pi_harness_profile",
        }
    )

    @property
    def id(self) -> HarnessId:
        return HarnessId.CODEX

    @property
    def contract(self) -> HarnessContract:
        return HarnessContract(
            capabilities=self.capabilities,
            transport_ids=(TransportId.STREAMING,),
            launch_spec_cls="ResolvedLaunchSpec",
            bootstrap_mode=BootstrapMode.MANAGED_PRIMARY_ATTACH,
            workspace_roots=WorkspaceRoots.ADD_DIR_ARGS,
            display_name="Codex",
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
            supports_session_fork=True,
            native_agent_carries_body=True,
            supports_named_primary_resume=True,
            requires_initial_prompt=True,
            supports_native_file_injection=False,
            terminal_surface_mode=TerminalSurfaceMode.NATIVE_INHERIT,
        )

    def validate_intent(self, intent: LaunchIntent) -> None:
        source = intent.source_session_id or intent.precreated_session_id
        if source:
            from uuid import UUID

            try:
                UUID(source)
            except ValueError as exc:
                raise ValueError(
                    "Codex resume/fork requires a stored UUID native session ID"
                ) from exc

    def pin_native_store(self, child_env: dict[str, str], store: str) -> None:
        child_env["CODEX_HOME"] = str(Path(store).parent)

    def transcript_file_facts(
        self, path: Path, *, prefix: bytes, header: Mapping[str, object] | None
    ) -> TranscriptFileFacts:
        _ = prefix
        rollout = CODEX_ROLLOUT_FILENAME_RE.match(path.name)
        return TranscriptFileFacts(
            header=header is not None
            and header.get("type") in {"session_meta", "event_msg", "response_item"},
            in_store=".codex" in path.parts,
            session_id=rollout.group("session_id") if rollout else None,
        )

    def resolve_native_session_file(self, *, session_id: str, native_store: Path) -> Path | None:
        return find_rollout(native_store, session_id)

    def read_last_model(
        self, *, session_id: str, native: Path, tail_bytes: int | None
    ) -> str | None:
        _ = session_id
        last: str | None = None
        fallback: str | None = None
        for payload in iter_json_objects(native, tail_bytes):
            event_type = payload.get("type")
            if event_type == "turn_context":
                last = nested_str(payload, "payload", "model") or last
            elif event_type == "world_state":
                fallback = nested_str(payload, "payload", "state", "model") or fallback
        return last or fallback

    def read_context_tokens(self, *, session_id: str, native: Path) -> int | None:
        _ = session_id
        with native.open("rb") as handle:
            for row in reverse_json_objects(handle):
                if row.get("type") == "compacted":
                    return None
                payload = json_object(row.get("payload")) or {}
                if payload.get("type") != "token_count":
                    continue
                info = json_object(payload.get("info")) or {}
                usage = json_object(info.get("last_token_usage")) or {}
                # Codex counts cached input inside `input_tokens`. The row it writes right
                # after a compaction has its estimate of the new context in `total_tokens`
                # and zeros elsewhere.
                tokens = summed_tokens(usage, "input_tokens") or summed_tokens(
                    usage, "total_tokens"
                )
                if tokens is not None:
                    return tokens
        return None

    def native_session_evidence(
        self, path: Path, *, recorded_session_id: str | None
    ) -> NativeSessionEvidence:
        _ = recorded_session_id
        return codex_session_evidence(path)

    def native_store_for_launch(
        self,
        *,
        child_env: Mapping[str, str],
        child_cwd: Path,
        spawn_id: SpawnId,
        operation: Operation,
        interactive: bool,
    ) -> str:
        home = resolve_codex_home(child_env)
        if not home.is_absolute():
            home = child_cwd / home
        # Keep the sessions entry under CODEX_HOME even when that entry is a symlink;
        # its parent is the namespace needed to reopen this store.
        return str(home.resolve() / "sessions")

    def build_adhoc_agent_payload(self, *, name: str, description: str, prompt: str) -> str:
        _ = name, description
        return prompt.strip()

    def run_prompt_policy(self) -> RunPromptPolicy:
        return RunPromptPolicy(
            # The exec runtime calls tools.mcp__meridian__meridian; a direct call names
            # `meridian` in the `mcp__meridian__` namespace. The joined name fits both.
            meridian_tool_name="mcp__meridian__meridian",
            meridian_wait_in_shell=False,
            working_rules=_WORKING_RULES,
        )

    def resolve_launch_spec(self, run: SpawnParams) -> ResolvedLaunchSpec:
        continue_session_id = (run.continue_harness_session_id or "").strip() or None
        return ResolvedLaunchSpec(
            harness=HarnessId.CODEX,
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
            agent_name=run.agent,
            base_instructions=run.adhoc_agent_payload.strip() or None,
            developer_instructions=run.appended_system_prompt,
            user_turn_content=run.user_turn_content,
        )

    def mcp_registration_hint(self, env: Mapping[str, str]) -> str | None:
        return codex_mcp_registration_hint(env)

    def launch_environment_warnings(
        self,
        *,
        child_env: Mapping[str, str],
        child_cwd: Path,
    ) -> tuple[CompositionWarning, ...]:
        return codex_network_config_warnings(child_cwd, child_env)

    def project_launch_env(
        self,
        *,
        spec: ResolvedLaunchSpec,
        system_prompt_path: Path,
        env: Mapping[str, str],
        primary_mode: bool,
    ) -> dict[str, str]:
        """Hand the shell rules to the launch's PreToolUse hook, which reads them from env."""

        _ = system_prompt_path, env, primary_mode
        hook = compile_codex_permissions(spec)[0].tool_hook
        return {TOOL_POLICY_ENV: hook.model_dump_json()} if hook is not None else {}

    def reject_removed_native_config(self, native_config: Mapping[str, object]) -> None:
        reject_removed_codex_native_config(native_config)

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
            harness_id=HarnessId.CODEX.value,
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
                system_instruction="system-field" if system_prompt.strip() else "none",
                user_task_prompt="user-turn",
                task_context="user-turn",
            ),
            instructions_digest=standing_instructions_digest(content),
        )

    def resolve_session_file(
        self,
        *,
        project_root: Path,
        session_id: str,
        config_root_hint: Path | None = None,
    ) -> Path | None:
        _ = project_root
        normalized_session_id = session_id.strip()
        if not normalized_session_id:
            return None

        sessions_root = config_root_hint or (resolve_codex_home(os.environ) / "sessions")
        if not sessions_root.is_dir():
            return None

        return self.resolve_native_session_file(
            session_id=normalized_session_id,
            native_store=sessions_root,
        )

    def create_session_before_exec(self, request: PreExecSessionRequest) -> str | None:
        """Fork the source rollout into a new registered Codex thread; a fresh launch
        creates nothing, Codex makes its own session."""
        if request.operation == "create":
            return None
        normalized_source_session_id = (request.source_session_id or "").strip()
        if not normalized_source_session_id:
            raise ValueError("source_session_id is required.")
        native_store = request.native_store

        db_path = (
            Path(native_store).parent if native_store else resolve_codex_home(os.environ)
        ) / "state_5.sqlite"
        connection: sqlite3.Connection | None = None
        new_session_id: str | None = None
        target_rollout_path: Path | None = None
        try:
            connection = sqlite3.connect(str(db_path), timeout=10)
            connection.row_factory = sqlite3.Row
            source_row = connection.execute(
                "SELECT * FROM threads WHERE id = ?",
                (normalized_source_session_id,),
            ).fetchone()
            if source_row is None:
                raise ValueError(
                    f"Codex session '{normalized_source_session_id}' not found in threads table."
                )

            source_rollout_path_raw = source_row["rollout_path"]
            if not isinstance(source_rollout_path_raw, str):
                raise RuntimeError("Codex threads.rollout_path must be a string.")

            source_rollout_path = Path(source_rollout_path_raw).expanduser()
            # The fork lives in the source's date folder, not under its own ID's date: a uuid4
            # carries no date, so rollout lookup falls back to scanning the whole tree.
            new_session_id = str(uuid4())
            target_rollout_path = _fork_rollout_path(
                source_path=source_rollout_path,
                source_session_id=normalized_source_session_id,
                new_session_id=new_session_id,
            )
            materialize_fork_rollout(
                source_path=source_rollout_path,
                target_path=target_rollout_path,
                new_session_id=new_session_id,
            )

            # Risk: this private rollout/schema materialization must track Codex's own format.
            # Codex owns this schema. Clone source row and only patch Meridian-relevant
            # fields to reduce coupling to Codex-internal table evolution.
            inserted_values = dict(source_row)
            inserted_values["id"] = new_session_id
            inserted_values["rollout_path"] = str(target_rollout_path)
            now = int(time.time())
            for timestamp_column in ("created_at", "updated_at"):
                if timestamp_column in inserted_values and isinstance(
                    inserted_values[timestamp_column], int
                ):
                    inserted_values[timestamp_column] = now

            columns = tuple(inserted_values.keys())
            column_sql = ", ".join(f'"{column_name}"' for column_name in columns)
            placeholders = ", ".join("?" for _ in columns)
            connection.execute(
                f"INSERT INTO threads ({column_sql}) VALUES ({placeholders})",
                tuple(inserted_values[column_name] for column_name in columns),
            )
            connection.commit()
            return new_session_id
        except (FileNotFoundError, ValueError) as exc:
            if _reconcile_failed_codex_fork(
                connection=connection,
                db_path=db_path,
                new_session_id=new_session_id,
                target_rollout_path=target_rollout_path,
                original_error=exc,
            ):
                assert new_session_id is not None
                return new_session_id
            raise
        except (OSError, RuntimeError, json.JSONDecodeError, sqlite3.Error) as exc:
            if _reconcile_failed_codex_fork(
                connection=connection,
                db_path=db_path,
                new_session_id=new_session_id,
                target_rollout_path=target_rollout_path,
                original_error=exc,
            ):
                assert new_session_id is not None
                return new_session_id
            raise RuntimeError(f"Failed to fork Codex session: {exc}") from exc
        finally:
            if connection is not None:
                connection.close()

    def owns_untracked_session(self, *, project_root: Path, session_ref: str) -> bool:
        return _owns_session(project_root, session_ref)


def _resolve_codex_terminal(event: RawHarnessEvent) -> TerminalEventOutcome | None:
    if event.event_type == MERIDIAN_CONNECTION_CLOSED_EVENT:
        return connection_closed_outcome(event)
    if event.event_type != "turn/completed":
        return None

    turn = event.payload.get("turn")
    turn_payload = cast("dict[str, object]", turn) if isinstance(turn, dict) else None
    turn_status = turn_payload.get("status") if turn_payload is not None else None
    if turn_payload is None or turn_status == "completed":
        return TerminalEventOutcome(status=SpawnStatus.SUCCEEDED, exit_code=0)
    if turn_status == "failed":
        assert turn_payload is not None
        error: object = turn_payload.get("error")
        error_payload = cast("dict[str, object]", error) if isinstance(error, dict) else None
        preferred_error = error_payload.get("message") if error_payload is not None else None
        return TerminalEventOutcome(
            status=SpawnStatus.FAILED,
            exit_code=1,
            error=stringify_terminal_error(preferred_error)
            or stringify_terminal_error(cast("object", error)),
        )
    if turn_status == "interrupted":
        return TerminalEventOutcome(
            status=SpawnStatus.CANCELLED,
            exit_code=130,
            error="interrupted",
        )
    # A status-less turn is malformed. Fail loudly: false failures are visible;
    # hidden failures are not. A missing turn remains success for older payloads.
    return TerminalEventOutcome(
        status=SpawnStatus.FAILED,
        exit_code=1,
        error=f"unexpected_codex_turn_status:{turn_status}",
    )


# Items and output deltas are the child's own work. ``turn/started`` is not: a
# Meridian nudge starts a turn too. Heartbeat-like events (token usage, rate
# limits, thread status, hooks) stay unmarked.
_CODEX_WORK_EVENTS = (
    "item/started",
    "item/completed",
    "item/agentMessage/delta",
    "item/commandExecution/outputDelta",
    "item/commandExecution/terminalInteraction",
    "item/fileChange/outputDelta",
    "item/mcpToolCall/progress",
    "item/plan/delta",
    "item/reasoning/summaryTextDelta",
    "item/reasoning/textDelta",
)


class _CodexSemantics(HarnessSemantics):
    def normalize(
        self,
        event: RawHarnessEvent,
        *,
        primary_event_scope: PrimaryEventScope | None = None,
    ) -> EventSemantics:
        # The app-server echoes Meridian's own nudge back as a userMessage item.
        if event.event_type in {"item/started", "item/completed"}:
            item = event.payload.get("item")
            if (
                isinstance(item, dict)
                and cast("dict[str, object]", item).get("type") == "userMessage"
            ):
                return EventSemantics()
        return super().normalize(event, primary_event_scope=primary_event_scope)


CODEX_SEMANTICS = _CodexSemantics(
    events={
        "turn/started": EventSemantics(activity="turn_active"),
        "turn/completed": EventSemantics(
            activity="idle",
            clears_signal=True,
            terminal=TerminalEventOutcome(status=SpawnStatus.SUCCEEDED, exit_code=0),
        ),
        **{name: EventSemantics(work=True) for name in _CODEX_WORK_EVENTS},
        MERIDIAN_CONNECTION_CLOSED_EVENT: EventSemantics(),
    },
    payload_resolvers={
        "turn/completed": _resolve_codex_terminal,
        MERIDIAN_CONNECTION_CLOSED_EVENT: _resolve_codex_terminal,
    },
    scoped_events=frozenset({"turn/started", "turn/completed", *_CODEX_WORK_EVENTS}),
    scope_id_resolver=extract_codex_thread_id,
)


_REPLACES_EARLIER_INSTRUCTIONS = """\
Meridian has updated this session's instructions. The ones below replace all of those it gave
you before: the developer message that begins `# Session Context`, and every later message that
replaced all or part of it. Nothing in those messages applies any more unless it is repeated
below. That includes the skills loaded in them, their rules, and the chat IDs and paths they
name. The conversation still stands, and so do developer messages from Codex, such as its
permissions."""


def _replacement_instructions(
    spec: ResolvedLaunchSpec, policy: LaunchPolicySnapshot | None
) -> str | None:
    """What a resumed or forked thread must be told, or None when it holds the run's text."""

    if policy is None or not spec.continue_session_id or not spec.developer_instructions:
        return None
    if policy.instructions_digest == policy.held_instructions_digest:
        return None
    return f"{_REPLACES_EARLIER_INSTRUCTIONS}\n\n{spec.developer_instructions}"


def _bind_codex_runtime(
    spec: ResolvedLaunchSpec, env: Mapping[str, str], policy: LaunchPolicySnapshot | None
) -> ResolvedLaunchSpec:
    return spec.model_copy(
        update={
            "codex_runtime": CodexRuntimeResolution(
                mcp_env_vars=tuple(sorted(env)),
                replacement_instructions=_replacement_instructions(spec, policy),
            )
        }
    )


register_harness(
    LaunchPorts(
        harness_id=HarnessId.CODEX,
        adapter=CodexAdapter(),
        spec_cls=ResolvedLaunchSpec,
        projections=HarnessProjectionPorts(
            subprocess_cli_args=None,
            permission_report=lambda spec: compile_codex_permissions(spec)[1],
            effective_policy=effective_codex_policy,
            bind_runtime=_bind_codex_runtime,
            managed_primary=ManagedPrimaryProjectionPorts(
                backend_command=project_codex_spec_to_appserver_command,
                bootstrap_payload=project_codex_spec_to_thread_request_for_project,
                preview=project_codex_primary_preview,
            ),
            spawn_requests=project_codex_spawn_requests,
        ),
        semantics=CODEX_SEMANTICS,
    ),
    ProcessPorts(
        extractor=CODEX_EXTRACTOR,
        connections={TransportId.STREAMING: CodexConnection},
        primary_idle_sensor=primary_idle_sensor,
        native_idle_hook=CODEX_NATIVE_IDLE_HOOK,
    ),
)
