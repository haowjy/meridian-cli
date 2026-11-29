import json
import time
from pathlib import Path
from typing import Any

import structlog
from pydantic import BaseModel, ConfigDict

from meridian.lib.bootstrap.services import build_spawn_lifecycle_service_from_roots
from meridian.lib.config.project_paths import resolve_project_config_paths
from meridian.lib.context.resolved import ResolvedContext
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.depth import caller_max_depth, current_meridian_depth, max_depth_reached
from meridian.lib.core.domain import PrimarySessionMetadata, Spawn
from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.core.sink import OutputSink
from meridian.lib.core.spawn_start import SpawnStartMetadata
from meridian.lib.core.types import ModelId
from meridian.lib.launch.continue_launch import ContinueHold
from meridian.lib.launch.fork import fork_usage_seed
from meridian.lib.launch.launch_types import ResolvedLaunchBinding
from meridian.lib.launch.plan import build_spawn_mars_runtime
from meridian.lib.launch.request import SpawnRequest, is_exact_continue_session
from meridian.lib.ops.work_attachment import ensure_explicit_work_item
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text
from meridian.lib.spawn.lifecycle import SpawnReservation
from meridian.lib.state import spawn_store
from meridian.lib.state.launch_lock import LaunchSlot
from meridian.lib.state.paths import LaunchPaths, resolve_project_paths
from meridian.lib.state.spawn.model import LaunchMode
from meridian.lib.state.work_state import resolve_work_scratch_dir_for_project

from ..runtime import OperationRuntime, resolve_chat_id, resolve_runtime_root, runtime_context
from .models import SpawnActionOutput, SpawnCreateInput

logger = structlog.get_logger(__name__)


class LaunchUserInputError(ValueError):
    """Expected launch-input failure that should not emit traceback logging."""


class ParamsRequestMetadata(BaseModel):
    """Immutable request-time inputs retained across the bind boundary."""

    model_config = ConfigDict(frozen=True)

    model: str
    harness: str
    agent: str | None
    agent_path: str
    adhoc_agent_payload: str
    appended_system_prompt: str | None
    user_turn_content: str | None
    desc: str
    work_id: str | None
    goal: str | None
    prompt_length: int
    reference_files: tuple[str, ...]
    template_vars: dict[str, str]
    skills: tuple[str, ...]
    skill_paths: tuple[str, ...]
    continue_session: str | None
    continue_fork: bool
    forked_from_chat_id: str | None


class _SpawnContext(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawn: Spawn
    launch: LaunchPaths
    current_depth: int
    work_id: str | None = None

    @property
    def runtime_root(self) -> Path:
        return self.launch.runtime_root


def _emit_subrun_event(
    payload: dict[str, Any],
    *,
    sink: OutputSink,
    ctx: RuntimeContext | None = None,
) -> None:
    resolved_context = runtime_context(ctx)
    if not resolved_context.is_nested:
        return
    event_payload = dict(payload)
    event_payload["v"] = 1
    parent_id = str(resolved_context.spawn_id or "")
    event_payload["parent"] = parent_id or None
    event_payload["ts"] = time.time()
    sink.event(event_payload)


def depth_exceeded(
    max_depth: int, *, ctx: RuntimeContext | None = None
) -> SpawnActionOutput | None:
    """Why this session may start no agent, or ``None`` when it may: at this project's
    *max_depth*, or at a lower one its caller on another machine set."""

    current_depth = runtime_context(ctx).depth
    ceiling = caller_max_depth()
    why = ""
    if ceiling is not None and ceiling < max_depth:
        max_depth, why = ceiling, f": this session's caller allows depth {ceiling}"
    if not max_depth_reached(current_depth, max_depth):
        return None
    return SpawnActionOutput(
        command="spawn.create",
        status="failed",
        message=f"Max agent depth ({max_depth}) reached{why}. Complete this task directly.",
        error="max_depth_exceeded",
        current_depth=current_depth,
        max_depth=max_depth,
    )


def _spawn_background_worker_env(
    *,
    project_root: Path,
    work_id: str | None = None,
) -> dict[str, str]:
    """Build child env overrides for the detached background worker process.

    The background worker runs as a peer of the launching process (same
    ``_MERIDIAN_DEPTH``), not as a depth-child.  Depth is inherited unchanged;
    only the work-item keys differ from the parent environment.
    """
    # Read the current depth so the worker inherits the same value.
    parent_depth = current_meridian_depth()

    normalized_work_id = (work_id or "").strip() or None
    work_dir: Path | None = None
    if normalized_work_id:
        work_dir = resolve_work_scratch_dir_for_project(
            project_root,
            normalized_work_id,
        )

    # Omit project_root/runtime_root/chat_id (leave at defaults) — those are
    # already correct in the inherited os.environ.  increment_depth=False because
    # the background worker is a peer, not a depth-child.
    child_env = ResolvedContext(
        depth=parent_depth,
        work_id=normalized_work_id,
        work_dir=work_dir,
    ).child_env_overrides(increment_depth=False)
    return child_env


def resolve_spawn_work_id(
    payload: SpawnCreateInput,
    request: SpawnRequest,
    ctx: RuntimeContext | None = None,
) -> str | None:
    resolved_context = runtime_context(ctx)
    ambient_work_id = (
        None
        if is_exact_continue_session(request.session)
        else (resolved_context.work_id or "").strip() or None
    )
    return (
        (request.task_cwd_work_item or "").strip()
        or (request.work_id_hint or "").strip()
        or payload.work.strip()
        or ambient_work_id
    )


def build_spawn_reservation(
    *,
    payload: SpawnCreateInput,
    request: SpawnRequest,
    desc: str | None = None,
    work_id: str | None = None,
    launch_mode: LaunchMode | None = None,
    runner_pid: int | None = None,
    launch_policy_snapshot: LaunchPolicySnapshot | None = None,
    control_root: str | None = None,
    task_cwd: str | None = None,
    execution_cwd: str | None = None,
    runtime_root: Path,
    ctx: RuntimeContext | None = None,
) -> SpawnReservation:
    resolved_context = runtime_context(ctx)
    resolved_desc = (desc if desc is not None else payload.desc).strip() or None
    owner_chat_id = resolve_chat_id(ctx=resolved_context, fallback="c0")
    spawn_session_metadata = PrimarySessionMetadata(
        harness=request.harness or "",
        model=request.model or "",
        agent=request.agent or "",
        agent_path=request.agent_metadata.get("session_agent_path") or "",
        skills=request.skills,
        skill_paths=request.skill_paths,
    )
    # chat_id is the chat this spawn runs or will resume. An exact continue knows it;
    # a fresh child has none until start_session binds one (owner_chat_id is the caller).
    own_chat_id = (
        request.session.continue_chat_id
        if is_exact_continue_session(request.session) and request.session.continue_chat_id
        else None
    )
    return SpawnReservation(
        chat_id=own_chat_id,
        owner_chat_id=owner_chat_id,
        parent_id=str(resolved_context.spawn_id) if resolved_context.spawn_id else None,
        session_metadata=spawn_session_metadata,
        kind="child",
        prompt=request.prompt,
        desc=resolved_desc,
        work_id=work_id,
        goal=request.goal,
        # Do NOT pre-populate harness_session_id on fork starts.
        # create_session_before_exec() writes it via update_spawn after the row exists.
        harness_session_id=(
            None if request.session.continue_fork else request.session.requested_harness_session_id
        ),
        control_root=control_root,
        task_cwd=task_cwd,
        execution_cwd=execution_cwd,
        launch_mode=launch_mode,
        runner_pid=runner_pid,
        launch_policy_snapshot=launch_policy_snapshot or request.launch_policy_snapshot,
        metadata=SpawnStartMetadata(usage_seed=fork_usage_seed(runtime_root, request.session)),
    )


def _reserve_spawn(
    *,
    reservation: SpawnReservation,
    launch_lock: LaunchSlot,
    runtime: OperationRuntime,
    hold: ContinueHold | None = None,
    ctx: RuntimeContext | None = None,
) -> _SpawnContext:
    """Persist only the durable spawn row — no work-item creation or lifecycle events.

    ``hold``: a continue's hold on a finished spawn; its next launch is written instead.
    """
    resolved_context = runtime_context(ctx)
    project_paths = resolve_project_config_paths(project_root=runtime.project_root)
    runtime_root = resolve_runtime_root(project_paths.project_root)
    service = build_spawn_lifecycle_service_from_roots(project_paths.project_root, runtime_root)
    work_id = reservation.work_id
    if hold is not None:
        row = service.reopen(reservation, launch_lock=launch_lock, dispatch_events=False)
        launch = LaunchPaths.for_row(runtime_root, row)
        work_id = row.work_id
    else:
        launch = service.reserve(reservation, launch_lock=launch_lock)
    spawn = Spawn(
        spawn_id=launch.spawn_id,
        prompt=reservation.prompt,
        model=ModelId(reservation.session_metadata.model or ""),
        status=reservation.status,
    )
    return _SpawnContext(
        spawn=spawn,
        launch=launch,
        current_depth=resolved_context.depth,
        work_id=work_id,
    )


def _materialize_spawn_work_item(
    *,
    context: _SpawnContext,
    payload: SpawnCreateInput,
    project_root: Path,
) -> _SpawnContext:
    """Create or attach an explicit ``--work`` and patch the spawn row.

    Inherited work (``--from`` or the launcher's own) never creates an item.
    """
    final_work_id = context.work_id
    explicit_work = (payload.work or "").strip()
    if explicit_work and final_work_id:
        project_local_root = resolve_project_paths(project_root).root_dir
        final_work_id = ensure_explicit_work_item(project_local_root, final_work_id)
        if final_work_id != context.work_id:
            spawn_store.update_spawn(
                context.runtime_root,
                context.spawn.spawn_id,
                work_id=final_work_id,
            )
    return context.model_copy(update={"work_id": final_work_id})


def _emit_spawn_start_subrun_event(
    *,
    spawn_id: str,
    request: SpawnRequest,
    current_depth: int,
    sink: OutputSink,
    ctx: RuntimeContext | None = None,
) -> None:
    run_start_event: dict[str, Any] = {
        "t": "meridian.spawn.start",
        "id": spawn_id,
        "model": request.model or "",
        "d": current_depth,
    }
    if request.agent is not None:
        run_start_event["agent"] = request.agent
    _emit_subrun_event(run_start_event, sink=sink, ctx=ctx)


def _announce_reserved_spawn(
    *,
    context: _SpawnContext,
    request: SpawnRequest,
    runtime: OperationRuntime,
    project_root: Path,
    ctx: RuntimeContext | None = None,
) -> None:
    service = build_spawn_lifecycle_service_from_roots(project_root, context.runtime_root)
    service.announce(str(context.spawn.spawn_id))
    _emit_spawn_start_subrun_event(
        spawn_id=str(context.spawn.spawn_id),
        request=request,
        current_depth=context.current_depth,
        sink=runtime.sink,
        ctx=ctx,
    )


def _build_params_request_metadata(
    request: SpawnRequest,
    *,
    desc: str = "",
    work_id: str | None = None,
) -> ParamsRequestMetadata:

    return ParamsRequestMetadata(
        model=request.model or "",
        harness=request.harness or "",
        agent=request.agent,
        agent_path=request.agent_metadata.get("session_agent_path") or "",
        adhoc_agent_payload=request.prompt_payload.adhoc_agent_payload,
        appended_system_prompt=request.prompt_payload.appended_system_prompt,
        user_turn_content=request.prompt_payload.user_turn_content,
        desc=desc,
        work_id=work_id,
        goal=request.goal,
        prompt_length=len(request.prompt),
        reference_files=request.reference_files,
        template_vars=request.template_vars,
        skills=request.skills,
        skill_paths=request.skill_paths,
        continue_session=request.session.requested_harness_session_id,
        continue_fork=request.session.continue_fork,
        forked_from_chat_id=request.session.forked_from_chat_id,
    )


def _params_payload(
    request_metadata: ParamsRequestMetadata,
    *,
    binding: ResolvedLaunchBinding | None = None,
) -> dict[str, Any]:
    payload = request_metadata.model_dump(mode="json")
    if binding is None:
        payload["phase"] = "request"
        return payload

    run_params = binding.run_params
    child_context_env = binding.environment.child_context_env
    payload.update(
        {
            "phase": "bound",
            "adhoc_agent_payload": run_params.adhoc_agent_payload,
            "appended_system_prompt": run_params.appended_system_prompt,
            "user_turn_content": run_params.user_turn_content,
            "prompt_length": len(run_params.prompt),
            "bound_work_id": binding.work_id,
            "bound_work_dir": child_context_env.get("MERIDIAN_ACTIVE_WORK_DIR"),
            "bound_task_dir": child_context_env.get("MERIDIAN_TASK_DIR"),
        }
    )
    return payload


def _write_params_json(
    launch: LaunchPaths,
    *,
    request_metadata: ParamsRequestMetadata,
    binding: ResolvedLaunchBinding | None = None,
) -> None:
    params_path = launch.params
    params_path.parent.mkdir(parents=True, exist_ok=True)
    params_payload = _params_payload(request_metadata, binding=binding)
    atomic_write_text(
        params_path, json.dumps(params_payload, indent=2) + "\n", permissions=PRIVATE_FILE_MODE
    )


__all__ = [
    "LaunchUserInputError",
    "ParamsRequestMetadata",
    "_SpawnContext",
    "_announce_reserved_spawn",
    "_build_params_request_metadata",
    "_emit_subrun_event",
    "_materialize_spawn_work_item",
    "_reserve_spawn",
    "_spawn_background_worker_env",
    "_write_params_json",
    "build_spawn_mars_runtime",
    "build_spawn_reservation",
    "depth_exceeded",
    "resolve_spawn_work_id",
]
