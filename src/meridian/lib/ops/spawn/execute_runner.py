from collections.abc import Callable
from contextlib import ExitStack
from dataclasses import dataclass, replace
from pathlib import Path
from types import MappingProxyType

import structlog

from meridian.lib.catalog.model_aliases import MarsResultCache
from meridian.lib.config.project_paths import ProjectConfigPaths
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.domain import PrimarySessionMetadata, Spawn
from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.adapter import (
    HarnessPrelaunchState,
    StreamEvent,
)
from meridian.lib.launch.artifact_io import LifecycleLog, write_projection_artifacts
from meridian.lib.launch.cancellation import current_spawn_cancellation
from meridian.lib.launch.composition_spawn import (
    bind_spawn_launch_context,
    compose_spawn_launch_surface,
)
from meridian.lib.launch.context import (
    LaunchContext,
    PreparedLaunchSurface,
    RuntimeBindings,
    materialize_launch_context,
)
from meridian.lib.launch.pre_exec_session import LaunchCancelledError, create_session_before_exec
from meridian.lib.launch.request import (
    LaunchArgvIntent,
    LaunchRuntime,
    SessionRequest,
    SpawnRequest,
)
from meridian.lib.launch.streaming_runner import execute_with_streaming
from meridian.lib.ops.relocate_gate import with_relocate_hint
from meridian.lib.state import spawn_store
from meridian.lib.state.launch_lock import LaunchSlot
from meridian.lib.state.native_identity import (
    NativeIdentityError,
    NativeSessionUnavailable,
    PrecreatedSession,
)
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.session_store import (
    ChatBusyError,
    update_session_claude_config_dir,
)
from meridian.lib.state.spawn.model import SpawnRecord

from ..runtime import OperationRuntime
from .execute_init import (
    LaunchUserInputError,
    ParamsRequestMetadata,
    _write_params_json,
)
from .execute_session import (
    _resolve_session_continuation,
    _session_execution_context,
    _SessionExecutionContext,
)
from .failure_policy import finalize_launch_failure

logger = structlog.get_logger(__name__)


def _spawn_request_needs_recompose(before: SpawnRequest, after: SpawnRequest) -> bool:

    if before.session != after.session:
        return True
    return (before.agent or "").strip() != (after.agent or "").strip()


@dataclass
class PreparedExecutionHandoff:
    """Result of successful spawn preparation. Owns session scope cleanup."""

    resolved_request: SpawnRequest
    launch: LaunchPaths
    launch_context: LaunchContext
    session_context: _SessionExecutionContext
    session_exit_stack: ExitStack
    execution_cwd: str
    work_id: str | None


def _with_source_ref(
    exc: Exception, session: SessionRequest, *, runtime_root: Path, project_root: Path
) -> Exception:
    if not isinstance(exc, NativeSessionUnavailable):
        return exc
    return with_relocate_hint(
        exc.for_ref(session.source_ref),
        runtime_root=runtime_root,
        chat_id=session.continue_chat_id,
        target=project_root,
    )


def _log_launch_failure_without_traceback(
    *,
    message: str,
    spawn_id: SpawnId,
    exc: Exception,
) -> None:
    if isinstance(
        exc, (LaunchUserInputError, NativeIdentityError, ChatBusyError, LaunchCancelledError)
    ):
        logger.warning(message, spawn_id=str(spawn_id), error=str(exc))
        return
    logger.exception(message, spawn_id=str(spawn_id))


async def _prepare_execution_handoff(
    *,
    spawn: Spawn,
    launch: LaunchPaths,
    request: SpawnRequest,
    runtime_request: LaunchRuntime,
    runtime: OperationRuntime,
    runtime_root: Path,
    project_paths: ProjectConfigPaths,
    spawn_record: SpawnRecord | None,
    execution_cwd: str,
    work_id: str | None,
    request_metadata: ParamsRequestMetadata,
    ctx: RuntimeContext | None,
    launch_slot: LaunchSlot,
    prepared: PreparedLaunchSurface | None = None,
) -> PreparedExecutionHandoff:
    """Prepare execution context; close session scope before re-raising on failure."""

    local_stack = ExitStack()
    request_before_session = request
    try:
        harness_id = HarnessId(request.harness or "")
        harness_adapter = runtime.harness_registry.get_subprocess_harness(harness_id)
        resolved_session = _resolve_session_continuation(
            request=request,
            harness_id=harness_id,
            harness_adapter=harness_adapter,
        )

        resolved_request = request.model_copy(update={"session": resolved_session})
        resolved_agent_name = request.agent
        if spawn_record is not None:
            resolved_agent_name = request.agent if request.agent is not None else spawn_record.agent

        session_metadata = PrimarySessionMetadata(
            harness=request.harness or "",
            model=request.model or "",
            agent=(
                (spawn_record.agent if spawn_record else "")
                or request.agent_metadata.get("session_agent", "")
            ),
            agent_path=(
                (spawn_record.agent_path if spawn_record else "")
                or request.agent_metadata.get("session_agent_path", "")
            ),
            skills=request.skills or (spawn_record.skills if spawn_record else ()),
            skill_paths=(spawn_record.skill_paths if spawn_record else request.skill_paths),
        )
        session_context = local_stack.enter_context(
            _session_execution_context(
                runtime_root=runtime_root,
                metadata=session_metadata,
                request=resolved_session,
                run_agent_name=resolved_agent_name,
                inherited_work_id=work_id,
                control_root=runtime_request.resolved_control_root,
                task_cwd=(
                    execution_cwd
                    if Path(execution_cwd).resolve()
                    != Path(runtime_request.resolved_control_root).resolve()
                    else None
                ),
                execution_cwd=execution_cwd,
                spawn_id=str(spawn.spawn_id),
                launch_slot=launch_slot,
            )
        )
        resolved_request = resolved_request.model_copy(
            update={"agent": session_context.resolved_agent_name}
        )
        # Spawn row AND chat row now both exist. A harness whose adapter creates the fork
        # itself does it here, so the spawn row receives the forked session ID via
        # update_spawn (not pre-populated on the start row). Other harnesses keep
        # continue_fork native for launch projection. A spawn's fresh session is the
        # connection's to create, so only a fork reaches the port.
        forked: PrecreatedSession | None = None
        if resolved_session.continue_fork and resolved_session.requested_harness_session_id:
            try:
                forked = create_session_before_exec(
                    adapter=harness_adapter,
                    operation="fork",
                    source_session_id=resolved_session.requested_harness_session_id,
                    native_store=resolved_session.source_native_store,
                    surface=prepared,
                    cwd=Path(execution_cwd),
                    runtime_root=runtime_root,
                    launch=launch,
                )
            except NativeSessionUnavailable:
                raise
            except ValueError as exc:
                raise LaunchUserInputError(str(exc)) from exc
        if forked is not None:
            resolved_request = resolved_request.model_copy(
                update={
                    "session": resolved_request.session.model_copy(
                        update={
                            "requested_harness_session_id": forked.session_id,
                            "continue_fork": False,
                        }
                    )
                }
            )

        run_env_overrides = {**runtime.config.env, **request.env}
        runtime_work_id = session_context.work_id or work_id
        final_request = resolved_request.model_copy(update={"work_id_hint": runtime_work_id})
        launch_runtime = runtime_request.model_copy(
            update={
                "argv_intent": LaunchArgvIntent.SPEC_ONLY,
                "runtime_root": runtime_root.as_posix(),
                "config_root": project_paths.project_root.as_posix(),
                "control_root": runtime_request.resolved_control_root,
                "requested_task_cwd": execution_cwd,
                # Legacy aliases.
                "project_paths_project_root": project_paths.project_root.as_posix(),
                "project_paths_execution_cwd": execution_cwd,
            }
        )
        bindings = RuntimeBindings(
            launch=launch,
            runtime_work_id=runtime_work_id,
            plan_overrides=dict(run_env_overrides),
            dry_run=False,
        )
        needs_recompose = prepared is None or _spawn_request_needs_recompose(
            request_before_session, final_request
        )
        if needs_recompose:
            mars_cache = MarsResultCache()
            prepared_surface = compose_spawn_launch_surface(
                request=final_request,
                runtime=launch_runtime,
                harness_registry=runtime.harness_registry,
                dry_run=False,
                runtime_work_id=runtime_work_id,
                cache=mars_cache,
            )
        elif prepared is not None:
            prepared_surface = prepared
        else:
            raise RuntimeError("spawn execute requires prepared surface or re-compose inputs")
        launch_context = bind_spawn_launch_context(
            prepared=prepared_surface,
            bindings=bindings,
            runtime=launch_runtime,
            harness_registry=runtime.harness_registry,
            plan_overrides=run_env_overrides,
        )
        materialize_launch_context(launch_context)
        try:
            _write_params_json(
                launch,
                request_metadata=request_metadata,
                binding=launch_context.binding,
            )
        except Exception:
            logger.warning(
                "Failed to refresh params.json",
                spawn_id=str(spawn.spawn_id),
                exc_info=True,
            )
        write_projection_artifacts(
            launch=launch,
            launch_context=launch_context,
            surface="spawn",
        )

        handoff_stack = local_stack
        local_stack = ExitStack()
        return PreparedExecutionHandoff(
            resolved_request=launch_context.resolved_request,
            launch=launch,
            launch_context=launch_context,
            session_context=session_context,
            session_exit_stack=handoff_stack,
            execution_cwd=execution_cwd,
            work_id=runtime_work_id,
        )
    except Exception:
        local_stack.close()
        raise


async def _invoke_runner(
    handoff: PreparedExecutionHandoff,
    *,
    spawn: Spawn,
    runtime: OperationRuntime,
    runtime_root: Path,
    project_paths: ProjectConfigPaths,
    event_observer: Callable[[StreamEvent], None] | None,
    stream_stdout_to_terminal: bool,
    stream_stderr_to_terminal: bool,
    debug: bool,
) -> int:

    return await execute_with_streaming(
        spawn,
        request=handoff.resolved_request,
        launch_context=handoff.launch_context,
        project_root=project_paths.project_root,
        launch=handoff.launch,
        session_attempt=handoff.session_context.attempt,
        event_observer=event_observer,
        stream_stdout_to_terminal=stream_stdout_to_terminal,
        stream_stderr_to_terminal=stream_stderr_to_terminal,
        debug=debug,
    )


def _close_execution_handoff(handoff: PreparedExecutionHandoff) -> None:

    handoff.session_exit_stack.close()


async def launch_prepared_spawn(
    *,
    spawn: Spawn,
    launch: LaunchPaths,
    request: SpawnRequest,
    runtime_request: LaunchRuntime,
    runtime: OperationRuntime,
    runtime_root: Path,
    project_paths: ProjectConfigPaths,
    request_metadata: ParamsRequestMetadata,
    spawn_record: SpawnRecord | None = None,
    execution_cwd: str,
    work_id: str | None = None,
    stream_stdout_to_terminal: bool = False,
    stream_stderr_to_terminal: bool = False,
    event_observer: Callable[[StreamEvent], None] | None = None,
    debug: bool = False,
    launch_slot: LaunchSlot,
    ctx: RuntimeContext | None = None,
    prepared: PreparedLaunchSurface | None = None,
    warning_observer: Callable[[str | None], None] | None = None,
) -> int:

    cancellation = current_spawn_cancellation()

    def check_cancelled() -> None:
        exit_code = cancellation.exit_code if cancellation is not None else None
        if exit_code is not None:
            raise LaunchCancelledError(
                "Launch cancelled by signal", exit_code=exit_code, error="terminated"
            )

    handoff: PreparedExecutionHandoff
    prelaunch_state = HarnessPrelaunchState()
    try:
        check_cancelled()
        handoff = await _prepare_execution_handoff(
            spawn=spawn,
            launch=launch,
            request=request,
            runtime_request=runtime_request,
            runtime=runtime,
            runtime_root=runtime_root,
            project_paths=project_paths,
            spawn_record=spawn_record,
            execution_cwd=execution_cwd,
            work_id=work_id,
            request_metadata=request_metadata,
            ctx=ctx,
            launch_slot=launch_slot,
            prepared=prepared,
        )
    except Exception as exc:
        exc = _with_source_ref(
            exc,
            request.session,
            runtime_root=runtime_root,
            project_root=project_paths.project_root,
        )
        await finalize_launch_failure(
            runtime_root,
            project_paths.project_root,
            spawn.spawn_id,
            exc,
            launch=launch,
        )
        _log_launch_failure_without_traceback(
            message="Pre-launch setup failed.",
            spawn_id=spawn.spawn_id,
            exc=exc,
        )
        if (
            warning_observer is not None
            and isinstance(exc, NativeSessionUnavailable)
            and exc.reason == "store_moved"
        ):
            # The failure text a foreground caller reads must carry the relocate hint.
            warning_observer("\n".join(part for part in (request.warning, str(exc)) if part))
        return (
            cancellation.exit_code
            if cancellation is not None and cancellation.exit_code is not None
            else 1
        )

    if warning_observer is not None:
        warning_observer(handoff.resolved_request.warning)

    try:
        try:
            prepare_prelaunch = getattr(handoff.launch_context.harness, "prepare_prelaunch", None)
            child_env: dict[str, str] | None = None
            if callable(prepare_prelaunch):
                child_env = dict(handoff.launch_context.binding.environment.final_env)

                def _record_effective_config_dir(config_dir: str) -> None:
                    spawn_store.update_spawn(
                        runtime_root,
                        spawn.spawn_id,
                        claude_config_dir=config_dir,
                    )
                    if handoff.session_context.chat_id:
                        update_session_claude_config_dir(
                            runtime_root,
                            handoff.session_context.chat_id,
                            claude_config_dir=config_dir,
                        )

                maybe_prelaunch_state = prepare_prelaunch(
                    launch=handoff.launch,
                    identity=handoff.launch_context.binding.spec.native_identity,
                    child_cwd=handoff.launch_context.control_root,
                    child_env=child_env,
                    resolved_harness_session_id="",
                    record_effective_config_dir=_record_effective_config_dir,
                )
                if isinstance(maybe_prelaunch_state, HarnessPrelaunchState):
                    prelaunch_state = maybe_prelaunch_state
            if child_env is not None and prelaunch_state.env_overrides:
                child_env.update(prelaunch_state.env_overrides)
                updated_environment = replace(
                    handoff.launch_context.binding.environment,
                    runner_overlay_env=MappingProxyType(
                        {
                            key: value
                            for key, value in child_env.items()
                            if key not in handoff.launch_context.binding.environment.final_env
                            or handoff.launch_context.binding.environment.final_env[key] != value
                        }
                    ),
                    final_env=MappingProxyType(child_env),
                )
                handoff.launch_context = replace(
                    handoff.launch_context,
                    binding=replace(
                        handoff.launch_context.binding,
                        environment=updated_environment,
                    ),
                )
        except Exception as exc:
            exc = _with_source_ref(
                exc,
                request.session,
                runtime_root=runtime_root,
                project_root=project_paths.project_root,
            )
            await finalize_launch_failure(
                runtime_root,
                project_paths.project_root,
                spawn.spawn_id,
                exc,
                launch=launch,
            )
            _log_launch_failure_without_traceback(
                message="Child harness pre-run setup failed.",
                spawn_id=spawn.spawn_id,
                exc=exc,
            )
            return (
                cancellation.exit_code
                if cancellation is not None and cancellation.exit_code is not None
                else 1
            )

        if prelaunch_state.warnings:
            if warning_observer is not None:
                warnings = dict.fromkeys(
                    (
                        *(handoff.resolved_request.warning or "").splitlines(),
                        *prelaunch_state.warnings,
                    )
                )
                warning_observer("\n".join(warnings))
            else:
                LifecycleLog.for_launch(launch)(
                    event="launch_warnings", phase="pre_exec", warnings=prelaunch_state.warnings
                )

        return await _invoke_runner(
            handoff,
            spawn=spawn,
            runtime=runtime,
            runtime_root=runtime_root,
            project_paths=project_paths,
            event_observer=event_observer,
            stream_stdout_to_terminal=stream_stdout_to_terminal,
            stream_stderr_to_terminal=stream_stderr_to_terminal,
            debug=debug,
        )
    finally:
        try:
            cleanup_prelaunch = getattr(handoff.launch_context.harness, "cleanup_prelaunch", None)
            if callable(cleanup_prelaunch):
                cleanup_prelaunch(
                    runtime_root=runtime_root,
                    spawn_id=spawn.spawn_id,
                    chat_id=handoff.session_context.chat_id,
                    state=prelaunch_state,
                )
        except Exception:
            logger.warning(
                "Failed to clean up adapter prelaunch state for child spawn",
                spawn_id=str(spawn.spawn_id),
                exc_info=True,
            )
        try:
            _close_execution_handoff(handoff)
        except Exception:
            logger.warning(
                "Post-run session teardown failed.",
                spawn_id=str(spawn.spawn_id),
                exc_info=True,
            )


__all__ = [
    "PreparedExecutionHandoff",
    "_close_execution_handoff",
    "_invoke_runner",
    "_prepare_execution_handoff",
    "_spawn_request_needs_recompose",
    "launch_prepared_spawn",
]
