"""Headless runner for streaming spawns."""

from __future__ import annotations

import os
import time
import uuid
from dataclasses import replace
from typing import Any

import structlog

from meridian.cli.utils import resolve_cli_project_root
from meridian.lib.bootstrap.services import (
    build_spawn_application_service,
    build_spawn_lifecycle_service_from_roots,
    prepare_for_runtime_write,
)
from meridian.lib.core.domain import TerminalSpawnStatus, parse_terminal_status
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.connections.base import HarnessConnection
from meridian.lib.harness.registry import get_default_harness_registry, get_process_ports
from meridian.lib.launch.artifact_io import LifecycleLog, record_identity_failure
from meridian.lib.launch.cancellation import spawn_signal_scope
from meridian.lib.launch.extract import enrich_finalize
from meridian.lib.launch.native_run import bind_entry, conclude_native_run
from meridian.lib.launch.pre_exec_session import LaunchCancelledError
from meridian.lib.launch.process.session import build_session_metadata
from meridian.lib.launch.request import LaunchArgvIntent, SpawnRequest
from meridian.lib.launch.resolve import (
    resolve_agent_launch_input,
    resolve_startup_timeout_seconds,
)
from meridian.lib.launch.session_scope import session_scope, warm_close_imports
from meridian.lib.launch.spawn_prepare import prepare_spawn
from meridian.lib.launch.streaming_runner import run_streaming_spawn
from meridian.lib.ops.runtime import OperationRuntime
from meridian.lib.ops.spawn.entry import check_child_launch
from meridian.lib.ops.spawn.execute_init import build_spawn_mars_runtime
from meridian.lib.ops.spawn.models import SpawnActionOutput
from meridian.lib.platform.signals import signal_coordinator
from meridian.lib.state import spawn_store
from meridian.lib.state.launch_lock import LaunchSlot
from meridian.lib.state.native_identity import NativeIdentityError


async def streaming_serve(
    harness: str,
    prompt: str,
    model: str | None = None,
    agent: str | None = None,
    debug: bool = False,
) -> None:
    """Start a bidirectional spawn and keep it running until completion."""

    normalized_harness = harness.strip().lower()
    if not normalized_harness:
        raise ValueError("harness is required")
    normalized_prompt = prompt.strip()
    if not normalized_prompt:
        raise ValueError("prompt is required")
    normalized_model = model.strip() if model is not None else None
    if model is not None and not normalized_model:
        raise ValueError("model cannot be empty")
    agent_launch = resolve_agent_launch_input(agent)

    harness_id = next((item for item in HarnessId if item.value == normalized_harness), None)
    if harness_id is None:
        supported = ", ".join(item.value for item in HarnessId)
        raise ValueError(f"unsupported harness '{harness}'. Supported: {supported}")

    project_root = resolve_cli_project_root()
    refused = check_child_launch(project_root.as_posix(), dry_run=False)
    if isinstance(refused, SpawnActionOutput):
        raise ValueError(refused.message)
    prepared = prepare_for_runtime_write(project_root)
    project_root = prepared.project_root
    if prepared.runtime_root is None:
        raise ValueError("Prepared runtime write context is missing runtime root.")
    runtime_root = prepared.runtime_root
    start_monotonic = time.monotonic()
    spawn_service = build_spawn_application_service(prepared)

    spawn_req = SpawnRequest(
        prompt=normalized_prompt,
        model=normalized_model,
        harness=harness_id.value,
        agent=agent_launch.agent,
        agent_opt_out=agent_launch.agent_opt_out,
    )
    operation_runtime = OperationRuntime.from_prepared(
        prepared,
        harness_registry=get_default_harness_registry(),
    )
    launch_runtime = build_spawn_mars_runtime(
        runtime=operation_runtime,
        runtime_root=runtime_root,
        control_root=project_root,
        execution_cwd=project_root.as_posix(),
        argv_intent=LaunchArgvIntent.SPEC_ONLY,
        debug=debug,
    )

    # Prepare before creating a row so invalid requests leave no spawn state.
    with spawn_signal_scope() as cancellation, LaunchSlot() as launch_lock:
        prepared = await prepare_spawn(
            spawn_service.lifecycle,
            spawn_service.runtime_root,
            request=spawn_req,
            runtime=launch_runtime,
            harness_registry=get_default_harness_registry(),
            kind="streaming",
            launch_mode="foreground",
            runner_pid=os.getpid(),
            launch_lock=launch_lock,
        )
        spawn_id = prepared.spawn_id
        connection_config = prepared.connection_config
        launch_ctx = prepared.launch_context

        if debug:
            from meridian.lib.observability.debug_tracer import DebugTracer

            tracer = DebugTracer(
                spawn_id=str(spawn_id),
                debug_path=prepared.launch.debug,
                echo_stderr=True,
            )
            connection_config = replace(connection_config, debug_tracer=tracer)

        native_key = None
        extractor = get_process_ports(harness_id).extractor
        fold = extractor.create_fold()
        fold.bind_launch(
            launch_ctx.binding.spec,
            env=connection_config.child_env,
            cwd=launch_ctx.binding.child_cwd,
        )
        facts = fold.facts

        print(f"Started spawn {spawn_id} (harness={prepared.resolved_harness})")
        print(f"Transcript: meridian session log {spawn_id}")

        def _report_control_endpoint(endpoint: str) -> None:
            print(f"Control endpoint: {endpoint}")

        outcome_status: TerminalSpawnStatus = "failed"
        outcome_exit_code = 1
        failure_message: str | None = None
        lifecycle_service = build_spawn_lifecycle_service_from_roots(project_root, runtime_root)
        try:
            if cancellation.exit_code is not None:
                raise LaunchCancelledError(
                    "Launch cancelled by signal",
                    exit_code=cancellation.exit_code,
                    error="terminated",
                )
            warm_close_imports()
            with session_scope(
                runtime_root=runtime_root,
                metadata=build_session_metadata(launch_ctx.resolved_request),
                request=launch_ctx.resolved_request.session,
                control_root=str(launch_ctx.control_root),
                execution_cwd=str(launch_ctx.binding.child_cwd),
                spawn_id=str(spawn_id),
                startup_attempt_id=uuid.uuid4().hex,
                launch_slot=launch_lock,
            ) as managed:
                spawn_store.update_spawn(runtime_root, spawn_id, chat_id=managed.chat_id)
                lifecycle = LifecycleLog.for_launch(prepared.launch)
                try:
                    native_run = bind_entry(
                        managed,
                        launch_ctx.binding.spec,
                        harness=str(launch_ctx.harness.id),
                        policy=launch_ctx.resolved_request.launch_policy_snapshot,
                    )
                except NativeIdentityError as exc:
                    record_identity_failure(exc, lifecycle=lifecycle, phase="pre_exec")
                    raise
                connection: HarnessConnection[Any] | None = None
                identity_error: NativeIdentityError | None = None
                started_pid: int | None = None
                started_at_epoch = time.time()

                connection_config = replace(
                    connection_config,
                    session_id_observer=native_run.observe,
                    child_env={**connection_config.child_env, "MERIDIAN_CHAT_ID": managed.chat_id},
                )
                child_env = dict(connection_config.child_env)
                prelaunch = launch_ctx.harness.prepare_prelaunch(
                    launch=prepared.launch,
                    identity=native_run.identity,
                    child_cwd=launch_ctx.binding.child_cwd,
                    child_env=child_env,
                    resolved_harness_session_id=native_run.entry.session_id or "",
                )
                child_env.update(prelaunch.env_overrides)
                connection_config = replace(connection_config, child_env=child_env)
                run_error: BaseException | None = None
                try:
                    with native_run.observing(
                        launch_ctx.harness, child_env=child_env
                    ) as observe_child:

                        def record_started(started_connection: HarnessConnection[Any]) -> None:
                            nonlocal connection, started_pid
                            connection = started_connection
                            started_pid = connection.subprocess_pid
                            if started_pid is not None:
                                observe_child(started_pid)
                            fold.bind_scope(connection.session_id)
                            native_run.connected(connection)
                            if connection.append_instructions_refused:
                                facts.warnings.append(connection.append_instructions_refused)

                        outcome = await run_streaming_spawn(
                            config=connection_config,
                            spec=launch_ctx.binding.spec,
                            runtime_root=runtime_root,
                            project_root=project_root,
                            spawn_id=spawn_id,
                            startup_timeout_seconds=resolve_startup_timeout_seconds(
                                config_snapshot=launch_ctx.runtime.config_snapshot,
                            ),
                            lifecycle_service=lifecycle_service,
                            on_control_endpoint_ready=_report_control_endpoint,
                            on_running=record_started,
                            event_hook=fold,
                        )
                    outcome_status = parse_terminal_status(outcome.status)
                    outcome_exit_code = outcome.exit_code
                    if outcome_status == "failed":
                        failure_message = outcome.error
                except NativeIdentityError as exc:
                    identity_error = exc
                    run_error = exc
                except BaseException as exc:
                    run_error = exc
                try:
                    native_outcome = conclude_native_run(
                        native_run,
                        launch_ctx.harness,
                        context=launch_ctx,
                        spawn_id=spawn_id,
                        child_env=connection_config.child_env,
                        child_cwd=launch_ctx.binding.child_cwd,
                        pid=started_pid,
                        started=connection is not None,
                        started_at_epoch=started_at_epoch,
                        prior_error=identity_error,
                        prior_error_phase="running",
                        facts=facts,
                        connection_session_id=(
                            connection.session_id if connection is not None else None
                        ),
                        lifecycle=lifecycle,
                    )
                    native_key = native_run.entry.complete()
                    if run_error is None:
                        run_error = native_outcome.error
                except Exception as exc:
                    if run_error is None:
                        run_error = exc
                finally:
                    try:
                        launch_ctx.harness.cleanup_prelaunch(
                            runtime_root=runtime_root,
                            spawn_id=spawn_id,
                            chat_id=managed.chat_id,
                            state=prelaunch,
                        )
                    except Exception as exc:
                        if run_error is None:
                            run_error = exc
                if run_error is not None:
                    raise run_error
        except BaseException as exc:
            failure_message = str(exc)
            if cancellation.exit_code is None:
                outcome_status = "failed"
                outcome_exit_code = 1
                raise
            outcome_status = "cancelled"
            outcome_exit_code = cancellation.exit_code
        finally:
            with signal_coordinator().mask_termination():
                usage = None
                try:
                    extraction = enrich_finalize(
                        extractor=extractor,
                        facts=facts,
                        fold=fold,
                        native_key=native_key,
                        launch=prepared.launch,
                        harness_id=harness_id,
                        policy=launch_ctx.resolved_request.launch_policy_snapshot,
                        failure_reason=failure_message,
                    )
                    usage = extraction.usage
                except Exception:
                    structlog.get_logger(__name__).exception(
                        "finalize_enrichment_failed", spawn_id=str(spawn_id)
                    )
                signal_exit = cancellation.exit_code
                if signal_exit is not None and outcome_status != "succeeded":
                    outcome_status = "cancelled"
                    outcome_exit_code = signal_exit
                finalize_outcome = await spawn_service.complete_spawn(
                    spawn_id,
                    status=outcome_status,
                    exit_code=outcome_exit_code,
                    origin="launcher",
                    usage=usage,
                    duration_secs=max(0.0, time.monotonic() - start_monotonic),
                    error=failure_message if outcome_status == "failed" else None,
                )
                if not finalize_outcome.wrote:
                    print(f"Finalize skipped for spawn {spawn_id} (already terminal or missing)")
                print(
                    f"Stopped spawn {spawn_id} (status={outcome_status}, exit={outcome_exit_code})"
                )

    if cancellation.exit_code is not None:
        raise SystemExit(cancellation.exit_code)
