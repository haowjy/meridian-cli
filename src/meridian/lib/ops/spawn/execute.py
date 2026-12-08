import asyncio
import os
import subprocess
import time
from collections.abc import Callable
from contextlib import nullcontext
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import structlog

from meridian.env_registry import env_for_child
from meridian.lib.config.project_paths import resolve_project_config_paths
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.context_ref import context_ref_values
from meridian.lib.launch.cancellation import spawn_signal_scope
from meridian.lib.launch.context import PreparedLaunchSurface
from meridian.lib.launch.continue_launch import ContinueHold
from meridian.lib.launch.cwd import inheritable_task_dir, resolve_task_cwd
from meridian.lib.launch.pre_exec_session import LaunchCancelledError
from meridian.lib.launch.request import LaunchArgvIntent, SpawnRequest
from meridian.lib.machines.caller import command_for_reader, is_machine_call
from meridian.lib.platform.detach import detached_popen_kwargs
from meridian.lib.state.launch_lock import HANDOFF_ENV, LaunchSlot
from meridian.lib.state.paths import resolve_project_paths
from meridian.lib.state.spawn.model import (
    BACKGROUND_LAUNCH_MODE,
    FOREGROUND_LAUNCH_MODE,
    LaunchMode,
)

from ..runtime import OperationRuntime, resolve_runtime_root, runtime_context
from .execute_bg import (
    BackgroundWorkerLaunchRequest,
    _build_background_worker_command,
    _cleanup_background_runtime_artifacts,
    _persist_bg_worker_request,
)
from .execute_init import (
    _announce_reserved_spawn,
    _build_params_request_metadata,
    _emit_subrun_event,
    _materialize_spawn_work_item,
    _reserve_spawn,
    _spawn_background_worker_env,
    _SpawnContext,
    _write_params_json,
    build_spawn_mars_runtime,
    build_spawn_reservation,
    resolve_spawn_work_id,
)
from .execute_runner import launch_prepared_spawn
from .failure_policy import finalize_launch_failure_sync
from .models import SpawnActionOutput, SpawnCreateInput
from .pre_init import EXPECTED_PRE_INIT_EXCEPTIONS, PreInitFailure, run_pre_init_boundary
from .query import read_report, read_spawn_row, spawn_session_log_available

logger = structlog.get_logger(__name__)
_BACKGROUND_SUBMIT_MESSAGE = "Background spawn submitted."


def _session_log_available_for_spawn(
    runtime_root: Path,
    spawn_id: str,
    *,
    harness_session_id: str | None = None,
) -> bool:
    return spawn_session_log_available(
        runtime_root,
        spawn_id,
        harness_session_id=harness_session_id,
    )


def _task_cwd_from_execution(*, control_root: Path, execution_cwd: str) -> str | None:
    resolved_execution_cwd = Path(execution_cwd).expanduser().resolve()
    if resolved_execution_cwd == control_root.resolve():
        return None
    return resolved_execution_cwd.as_posix()


@dataclass(frozen=True)
class SpawnExecutionContract:
    control_root: Path
    execution_cwd: Path
    task_cwd: str | None
    work_id: str | None


@dataclass(frozen=True)
class SpawnExecutionPreparation:
    resolved_context: RuntimeContext
    project_paths: Any
    execution_contract: SpawnExecutionContract


def _resolve_execution_contract(
    *,
    request: SpawnRequest,
    project_paths: Any,
    payload: SpawnCreateInput,
    ctx: RuntimeContext,
) -> SpawnExecutionContract:
    request_control_root = (request.authority_root or "").strip()
    control_root = (
        Path(request_control_root).expanduser().resolve()
        if request_control_root
        else project_paths.project_root.resolve()
    )
    request_task_cwd = (request.task_cwd or "").strip()
    if request_task_cwd:
        execution_cwd = Path(request_task_cwd).expanduser().resolve()
    else:
        explicit_work_id = payload.work.strip() or None
        ambient_work_id = None if explicit_work_id else ctx.work_id
        project_state_dir = resolve_project_paths(project_paths.project_root).root_dir
        spawn_id = str(ctx.spawn_id) if ctx.spawn_id is not None else None
        inherited_for_child = inheritable_task_dir(project_paths.project_root, spawn_id)
        execution_cwd = resolve_task_cwd(
            project_paths.project_root,
            project_state_dir=project_state_dir,
            explicit_task_dir=payload.task_dir,
            explicit_work_id=explicit_work_id,
            inherited_task_dir=inherited_for_child,
            ambient_work_id=ambient_work_id,
            caller_cwd=payload.caller_cwd,
        ).task_cwd

    work_id = resolve_spawn_work_id(payload, request, ctx=ctx)
    execution_cwd_str = execution_cwd.as_posix()
    return SpawnExecutionContract(
        control_root=control_root,
        execution_cwd=execution_cwd,
        task_cwd=_task_cwd_from_execution(
            control_root=control_root,
            execution_cwd=execution_cwd_str,
        ),
        work_id=work_id,
    )


def _prepare_spawn_execution(
    *,
    payload: SpawnCreateInput,
    request: SpawnRequest,
    runtime: OperationRuntime,
    ctx: RuntimeContext | None,
) -> SpawnExecutionPreparation | SpawnActionOutput:
    def _operation() -> SpawnExecutionPreparation:
        try:
            resolved_context = runtime_context(ctx)
            project_paths = resolve_project_config_paths(
                project_root=runtime.project_root,
                execution_cwd=runtime.authority.execution_cwd,
            )
            execution_contract = _resolve_execution_contract(
                request=request,
                project_paths=project_paths,
                payload=payload,
                ctx=resolved_context,
            )
            return SpawnExecutionPreparation(
                resolved_context=resolved_context,
                project_paths=project_paths,
                execution_contract=execution_contract,
            )
        except EXPECTED_PRE_INIT_EXCEPTIONS as exc:
            raise PreInitFailure(str(exc)) from exc

    return run_pre_init_boundary(payload=payload, request=request, operation=_operation)


def _prepare_then_reserve(
    *,
    payload: SpawnCreateInput,
    request: SpawnRequest,
    runtime: OperationRuntime,
    ctx: RuntimeContext | None,
    launch_mode: LaunchMode,
    runner_pid: int | None = None,
    launch_lock: LaunchSlot,
    hold: ContinueHold | None,
) -> tuple[_SpawnContext, SpawnExecutionPreparation] | SpawnActionOutput:
    """Prepare, then write the launch's row: a setup error leaves nothing to clean up.

    ``hold``: a continue's hold on a finished spawn (``launch_lock`` is its slot), so its
    next launch is committed rather than a new spawn created.
    """
    resolved_context = runtime_context(ctx)
    preparation = _prepare_spawn_execution(
        payload=payload,
        request=request,
        runtime=runtime,
        ctx=ctx,
    )
    if isinstance(preparation, SpawnActionOutput):
        return preparation

    contract = preparation.execution_contract
    reservation = build_spawn_reservation(
        payload=payload,
        request=request,
        desc=payload.desc,
        # A continue keeps the spawn's work unless it was told one.
        work_id=(payload.work.strip() or None) if hold is not None else contract.work_id,
        launch_mode=launch_mode,
        runner_pid=runner_pid,
        launch_policy_snapshot=request.launch_policy_snapshot,
        control_root=contract.control_root.as_posix(),
        task_cwd=contract.task_cwd,
        execution_cwd=contract.execution_cwd.as_posix(),
        runtime_root=resolve_runtime_root(runtime.project_root),
        ctx=resolved_context,
    )
    logger.debug("spawn_launcher_phase", phase="reservation", launcher_pid=os.getpid())
    context = _reserve_spawn(
        reservation=reservation,
        launch_lock=launch_lock,
        runtime=runtime,
        hold=hold,
        ctx=resolved_context,
    )
    logger.debug(
        "spawn_launcher_phase",
        phase="reservation_complete",
        launcher_pid=os.getpid(),
        spawn_id=str(context.spawn.spawn_id),
    )
    project_paths = preparation.project_paths
    context = _materialize_spawn_work_item(
        context=context,
        payload=payload,
        project_root=project_paths.project_root,
    )
    _announce_reserved_spawn(
        context=context,
        request=request,
        runtime=runtime,
        project_root=project_paths.project_root,
        ctx=resolved_context,
    )
    return context, preparation


def execute_spawn_background(
    *,
    payload: SpawnCreateInput,
    request: SpawnRequest,
    runtime: OperationRuntime,
    ctx: RuntimeContext | None = None,
    hold: ContinueHold | None = None,
) -> SpawnActionOutput:
    with (
        spawn_signal_scope() as cancellation,
        nullcontext(hold.slot) if hold is not None else LaunchSlot() as launch_lock,
    ):
        reserved = _prepare_then_reserve(
            payload=payload,
            request=request,
            runtime=runtime,
            ctx=ctx,
            launch_mode=BACKGROUND_LAUNCH_MODE,
            runner_pid=os.getpid(),
            launch_lock=launch_lock,
            hold=hold,
        )
        if isinstance(reserved, SpawnActionOutput):
            return reserved
        context, preparation = reserved
        project_paths = preparation.project_paths
        execution_contract = preparation.execution_contract

        initial_execution_cwd = execution_contract.execution_cwd.as_posix()
        if payload.stream:
            logger.warning(
                "--stream requires a foreground spawn; use --no-background. "
                "Output goes to spawn log files."
            )
        spawn_id_text = str(context.spawn.spawn_id)
        execution_cwd_str = initial_execution_cwd
        parent_launch_cwd_str = execution_contract.control_root.as_posix()
        launch = context.launch
        launch.dir.mkdir(parents=True, exist_ok=True)
        request_metadata = _build_params_request_metadata(
            request,
            requested_skills=None if payload.skills_inherited else payload.skills,
            desc=payload.desc,
            work_id=context.work_id,
        )
        try:
            _write_params_json(
                launch,
                request_metadata=request_metadata,
            )
        except Exception:
            logger.warning("Failed to write params.json", spawn_id=spawn_id_text, exc_info=True)

        warning = request.warning
        context_from_resolved = context_ref_values(request.context_refs)
        launch_command = _build_background_worker_command(
            runtime_root=context.runtime_root,
            spawn_id=context.spawn.spawn_id,
            project_paths=project_paths,
        )
        try:
            persisted_request = request.model_copy(update={"work_id_hint": context.work_id})
            launch_runtime = build_spawn_mars_runtime(
                runtime=runtime,
                runtime_root=context.runtime_root,
                control_root=execution_contract.control_root,
                execution_cwd=execution_cwd_str,
                argv_intent=LaunchArgvIntent.SPEC_ONLY,
                debug=payload.debug,
            )
            _persist_bg_worker_request(
                launch,
                BackgroundWorkerLaunchRequest(
                    request=persisted_request,
                    runtime=launch_runtime,
                    request_metadata=request_metadata,
                ),
            )
        except Exception as exc:
            finalize_launch_failure_sync(
                context.runtime_root,
                project_paths.project_root,
                context.spawn.spawn_id,
                str(exc),
                launch=launch,
            )
            _cleanup_background_runtime_artifacts(launch)
            logger.exception(
                "Failed to persist background worker params.",
                spawn_id=spawn_id_text,
            )
            return SpawnActionOutput(
                command="spawn.create",
                status="cancelled" if cancellation.exit_code is not None else "failed",
                spawn_id=spawn_id_text,
                message=f"Failed to launch background spawn: {exc}",
                error="background_launch_failed",
                model=request.model or "",
                harness_id=request.harness or "",
                warning=warning,
                agent=request.agent,
                reference_files=request.reference_files,
                template_vars=request.template_vars,
                context_from_resolved=context_from_resolved,
                exit_code=cancellation.exit_code or 1,
                authority_root=execution_contract.control_root.as_posix(),
                task_cwd=request.task_cwd or execution_cwd_str,
                reference_anchor=request.reference_anchor or execution_cwd_str,
                task_cwd_source=request.task_cwd_source,
                task_cwd_work_item=request.task_cwd_work_item,
                session_log_available=False,
            )

        stdout_path = launch.background_stdout
        stderr_path = launch.background_stderr

        launch_env = env_for_child(os.environ)
        launch_env.update(
            _spawn_background_worker_env(
                project_root=execution_contract.control_root,
                work_id=context.work_id,
            )
        )
        try:
            logger.debug(
                "spawn_launcher_phase",
                phase="popen",
                launcher_pid=os.getpid(),
                spawn_id=spawn_id_text,
            )
            with (
                stdout_path.open("ab") as stdout_handle,
                stderr_path.open("ab") as stderr_handle,
            ):
                handoff_fd = os.dup(launch_lock.handle.fd)
                launch_env[HANDOFF_ENV] = str(handoff_fd)
                try:
                    if cancellation.exit_code is not None:
                        raise LaunchCancelledError(
                            "Launch cancelled by signal",
                            exit_code=cancellation.exit_code,
                            error="cancelled" if cancellation.exit_code == 130 else "terminated",
                        )
                    process = subprocess.Popen(
                        launch_command,
                        cwd=parent_launch_cwd_str,
                        env=launch_env,
                        stdin=subprocess.DEVNULL,
                        stdout=stdout_handle,
                        stderr=stderr_handle,
                        pass_fds=(handoff_fd,),
                        **detached_popen_kwargs(),
                    )
                finally:
                    os.close(handoff_fd)
                launch_lock.close()
            logger.debug(
                "spawn_launcher_phase",
                phase="popen_complete",
                launcher_pid=os.getpid(),
                spawn_id=spawn_id_text,
                worker_pid=process.pid,
            )
        except (OSError, LaunchCancelledError) as exc:
            finalize_launch_failure_sync(
                context.runtime_root,
                project_paths.project_root,
                context.spawn.spawn_id,
                str(exc),
                launch=launch,
            )
            _cleanup_background_runtime_artifacts(launch)
            if cancellation.exit_code is None:
                logger.exception(
                    "Failed to launch background spawn worker.",
                    spawn_id=spawn_id_text,
                    command=list(launch_command),
                )
            return SpawnActionOutput(
                command="spawn.create",
                status="cancelled" if cancellation.exit_code is not None else "failed",
                spawn_id=spawn_id_text,
                message=f"Failed to launch background spawn: {exc}",
                error="background_launch_failed",
                model=request.model or "",
                harness_id=request.harness or "",
                warning=warning,
                agent=request.agent,
                reference_files=request.reference_files,
                template_vars=request.template_vars,
                context_from_resolved=context_from_resolved,
                exit_code=cancellation.exit_code or 1,
                authority_root=execution_contract.control_root.as_posix(),
                task_cwd=request.task_cwd or execution_cwd_str,
                reference_anchor=request.reference_anchor or execution_cwd_str,
                task_cwd_source=request.task_cwd_source,
                task_cwd_work_item=request.task_cwd_work_item,
                session_log_available=False,
            )

        # No session here is the caller's: no completion notice reaches it.
        caller_wait_command = (
            command_for_reader(f"meridian spawn wait {spawn_id_text}")
            if is_machine_call()
            else None
        )
        # The detached worker outlives this invocation, so returning must not wait for it.
        return SpawnActionOutput(
            command="spawn.create",
            status="running",
            spawn_id=spawn_id_text,
            caller_wait_command=caller_wait_command,
            message=_BACKGROUND_SUBMIT_MESSAGE,
            model=request.model or "",
            harness_id=request.harness or "",
            warning=warning,
            agent=request.agent,
            reference_files=request.reference_files,
            template_vars=request.template_vars,
            context_from_resolved=context_from_resolved,
            background=True,
            authority_root=execution_contract.control_root.as_posix(),
            task_cwd=request.task_cwd or execution_cwd_str,
            reference_anchor=request.reference_anchor or execution_cwd_str,
            task_cwd_source=request.task_cwd_source,
            task_cwd_work_item=request.task_cwd_work_item,
        )


def execute_spawn_blocking(
    *,
    payload: SpawnCreateInput,
    request: SpawnRequest,
    runtime: OperationRuntime,
    ctx: RuntimeContext | None = None,
    prepared: PreparedLaunchSurface | None = None,
    on_spawn_id: Callable[[str], None] | None = None,
    hold: ContinueHold | None = None,
) -> SpawnActionOutput:
    with (
        spawn_signal_scope() as cancellation,
        nullcontext(hold.slot) if hold is not None else LaunchSlot() as launch_lock,
    ):
        reserved = _prepare_then_reserve(
            payload=payload,
            request=request,
            runtime=runtime,
            ctx=ctx,
            launch_mode=FOREGROUND_LAUNCH_MODE,
            runner_pid=os.getpid(),
            launch_lock=launch_lock,
            hold=hold,
        )
        if isinstance(reserved, SpawnActionOutput):
            return reserved
        context, preparation = reserved
        resolved_context = preparation.resolved_context
        project_paths = preparation.project_paths
        execution_contract = preparation.execution_contract

        initial_execution_cwd = execution_contract.execution_cwd.as_posix()
        spawn = context.spawn
        spawn_id_text = str(spawn.spawn_id)
        if on_spawn_id is not None:
            on_spawn_id(spawn_id_text)

        warning = request.warning

        def _capture_launch_warning(value: str | None) -> None:
            nonlocal warning
            warning = value

        context_from_resolved = context_ref_values(request.context_refs)
        launch = context.launch

        try:
            execution_cwd_str = initial_execution_cwd
            request_metadata = _build_params_request_metadata(
                request,
                requested_skills=None if payload.skills_inherited else payload.skills,
                desc=payload.desc,
                work_id=context.work_id,
            )
            try:
                _write_params_json(
                    launch,
                    request_metadata=request_metadata,
                )
            except Exception:
                logger.warning(
                    "Failed to write params.json",
                    spawn_id=spawn_id_text,
                    exc_info=True,
                )
            started = time.monotonic()
            stream_stdout_to_terminal = payload.stream
            event_observer = None
            # Spawn execution stays silent unless --stream is explicitly enabled.

            exit_code = asyncio.run(
                launch_prepared_spawn(
                    spawn=spawn,
                    launch=launch,
                    request=request,
                    runtime_request=build_spawn_mars_runtime(
                        runtime=runtime,
                        runtime_root=context.runtime_root,
                        control_root=execution_contract.control_root,
                        execution_cwd=execution_cwd_str,
                        argv_intent=LaunchArgvIntent.SPEC_ONLY,
                        debug=payload.debug,
                    ),
                    runtime=runtime,
                    runtime_root=context.runtime_root,
                    project_paths=project_paths,
                    execution_cwd=execution_cwd_str,
                    work_id=context.work_id,
                    request_metadata=request_metadata,
                    stream_stdout_to_terminal=stream_stdout_to_terminal,
                    stream_stderr_to_terminal=payload.stream,
                    event_observer=event_observer,
                    debug=payload.debug,
                    launch_slot=launch_lock,
                    ctx=resolved_context,
                    prepared=prepared,
                    warning_observer=_capture_launch_warning,
                )
            )
        except Exception as exc:
            finalize_launch_failure_sync(
                context.runtime_root,
                project_paths.project_root,
                spawn.spawn_id,
                str(exc),
                launch=launch,
            )
            logger.exception("Foreground spawn crashed.", spawn_id=spawn_id_text)
            failure_row = read_spawn_row(project_paths.project_root, spawn_id_text)
            return SpawnActionOutput(
                command="spawn.create",
                status=failure_row.status if failure_row is not None else "failed",
                spawn_id=spawn_id_text,
                message=f"Spawn execution failed: {exc}",
                error="execution_crash",
                model=request.model or "",
                harness_id=request.harness or "",
                warning=warning,
                agent=request.agent,
                reference_files=request.reference_files,
                template_vars=request.template_vars,
                context_from_resolved=context_from_resolved,
                exit_code=cancellation.exit_code or 1,
                authority_root=execution_contract.control_root.as_posix(),
                task_cwd=request.task_cwd or initial_execution_cwd,
                reference_anchor=request.reference_anchor or initial_execution_cwd,
                task_cwd_source=request.task_cwd_source,
                task_cwd_work_item=request.task_cwd_work_item,
                session_log_available=_session_log_available_for_spawn(
                    context.runtime_root,
                    spawn_id_text,
                    harness_session_id=getattr(failure_row, "harness_session_id", None)
                    if failure_row is not None
                    else None,
                ),
            )

        exit_code = cancellation.exit_code or exit_code
        duration = time.monotonic() - started
        row = read_spawn_row(project_paths.project_root, str(spawn.spawn_id))
        report_body = read_report(launch)
        status = "failed"
        if row is not None:
            status = row.status
        done_secs = duration
        tokens_total: int | None = None
        if row is not None and row.terminal is not None:
            row_duration = row.terminal.duration_secs
            if row_duration is not None:
                done_secs = row_duration
            input_tokens = row.terminal.input_tokens
            output_tokens = row.terminal.output_tokens
            if input_tokens is not None and output_tokens is not None:
                tokens_total = input_tokens + output_tokens
        _emit_subrun_event(
            {
                "t": "meridian.spawn.done",
                "id": spawn_id_text,
                "exit": exit_code,
                "secs": done_secs,
                "tok": tokens_total,
                "d": context.current_depth,
            },
            sink=runtime.sink,
            ctx=resolved_context,
        )

        return SpawnActionOutput(
            command="spawn.create",
            status=status,
            spawn_id=spawn_id_text,
            message="Spawn completed.",
            model=request.model or "",
            harness_id=request.harness or "",
            warning=warning,
            agent=request.agent,
            reference_files=request.reference_files,
            template_vars=request.template_vars,
            context_from_resolved=context_from_resolved,
            report=report_body,
            exit_code=exit_code,
            duration_secs=done_secs,
            authority_root=execution_contract.control_root.as_posix(),
            task_cwd=request.task_cwd or initial_execution_cwd,
            reference_anchor=request.reference_anchor or initial_execution_cwd,
            task_cwd_source=request.task_cwd_source,
            task_cwd_work_item=request.task_cwd_work_item,
            session_log_available=_session_log_available_for_spawn(
                context.runtime_root,
                spawn_id_text,
                harness_session_id=(
                    getattr(row, "harness_session_id", None) if row is not None else None
                ),
            ),
        )


__all__ = [
    "execute_spawn_background",
    "execute_spawn_blocking",
    "launch_prepared_spawn",
]
