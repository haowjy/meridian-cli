"""Spawn control: cancel, cancel-all, and the done and rearm signals."""

import asyncio
from pathlib import Path

from meridian.lib.bootstrap.services import (
    RuntimeWriteContext,
    build_spawn_application_service_from_roots,
)
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.domain import (
    ACTIVE_SPAWN_STATUSES,
    TERMINAL_SPAWN_STATUSES,
    SpawnStatus,
    is_terminal_spawn_status,
)
from meridian.lib.core.refs import RefNotFound
from meridian.lib.core.sink import OutputSink
from meridian.lib.core.types import SpawnId
from meridian.lib.machines.caller import (
    command_for_reader,
    is_machine_call,
    machine_call_caller,
    named_project,
)
from meridian.lib.ops.locate import RunTarget, local_id, resolve_spawn_target
from meridian.lib.ops.runtime import (
    resolve_runtime_root,
    resolve_runtime_root_and_config,
    runtime_context,
)
from meridian.lib.ops.work_membership import active_session_work_ids, spawn_work_id
from meridian.lib.spawn.lifecycle import SpawnLifecycleService
from meridian.lib.spawn.service import CancelOutcome
from meridian.lib.state import session_store, spawn_store
from meridian.lib.state.caller import same_runtime_root
from meridian.lib.state.history_index import indexed_spawn_scan
from meridian.lib.state.machine_ids import claim_root
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.session_identity import (
    TERMINAL_OWNER_CHAT_ID,
    spawn_matches_owner_chat,
    spawn_owner_chat_id,
)
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn.repository import read_state
from meridian.lib.state.spawn_signals import (
    RearmRequest,
    SpawnSignalKind,
    read_accepted_signals,
    write_spawn_signal,
)
from meridian.lib.state.spawn_status import (
    read_derived,
)
from meridian.lib.state.spawn_tree import iter_ancestor_ids
from meridian.lib.telemetry.init import setup_telemetry
from meridian.lib.telemetry.observer import register_spawn_telemetry_observer
from meridian.lib.telemetry.observers import register_debug_trace_observer

from .models import (
    SpawnActionOutput,
    SpawnCancelAllInput,
    SpawnCancelAllOutput,
    SpawnCancelInput,
    SpawnRearmInput,
    SpawnSignalInput,
)
from .owed import (
    record_result_shown_to_caller,
)
from .roots import (
    project_root_from_prepared,
    resolve_caller_spawn_id,
    runtime_root_from_prepared_for_read,
)


def _spawn_cancel_output_from_outcome(outcome: CancelOutcome) -> SpawnActionOutput:
    if outcome.already_terminal:
        message = f"Spawn '{outcome.spawn_id}' is already {outcome.status}."
    elif outcome.status == "finalizing":
        message = "Spawn did not terminate within grace; reaper will reconcile."
    elif outcome.status == "cancelled":
        message = "Spawn cancelled."
    else:
        message = f"Spawn '{outcome.spawn_id}' is {outcome.status}."

    return SpawnActionOutput(
        command="spawn.cancel",
        status=outcome.status,
        spawn_id=outcome.spawn_id,
        message=message,
        model=outcome.model,
        harness_id=outcome.harness,
        exit_code=outcome.exit_code,
    )


def _row_in_caller_scope(
    runtime_root: Path,
    row: SpawnRecord,
    *,
    caller_spawn_id: str | None,
    caller_chat_id: str | None,
) -> bool:
    if caller_spawn_id is not None:

        def parent_of(spawn_id: str) -> str | None:
            ancestor = (
                row
                if spawn_id == row.id
                else read_state(runtime_root / "spawns", spawn_id, include_prompt=False)
            )
            return ancestor.parent_id if ancestor else None

        return caller_spawn_id in iter_ancestor_ids(row.id, parent_of)
    return (
        caller_chat_id is not None
        and caller_chat_id != TERMINAL_OWNER_CHAT_ID
        and spawn_matches_owner_chat(row, caller_chat_id)
    )


def _caller_anchors(
    context: RuntimeContext, *, own_root: Path, root: Path
) -> tuple[str | None, str | None]:
    """The caller's spawn ID and chat ID as they apply to spawns kept in ``root``.

    Both name the caller only in its own project, so another project's root gets neither.
    """

    caller_root = context.runtime_root
    if caller_root is None and context.project_root is None:
        caller_root = own_root
    if caller_root is None or not same_runtime_root(caller_root, root):
        return None, None
    return (
        str(context.spawn_id or "").strip() or None,
        (context.chat_id or "").strip() or None,
    )


_REMOTE_CANCEL_REFUSAL = (
    "A session on another machine cannot prove spawn ownership here. "
    "Message the spawn's owner or cancel it from a terminal."
)


def _has_session(context: RuntimeContext) -> bool:
    return context.spawn_id is not None or bool(context.chat_id.strip())


def _refuse_remote_session_cancel() -> None:
    if not is_machine_call():
        return
    caller = machine_call_caller()
    if caller is None or caller.spawn_id is not None or caller.reply_id is not None:
        raise ValueError(_REMOTE_CANCEL_REFUSAL)


_SIGNAL_SCOPE = "a spawn can be signalled only by itself or by a spawn or session above it."


def _resolve_signal_spawn(
    *,
    project_root: Path,
    runtime_root: Path,
    spawn_id: str | None,
    ctx: RuntimeContext | None,
    allow_terminal: bool = False,
) -> tuple[SpawnRecord, RunTarget]:
    """The spawn to signal and the runtime root it lives in.

    The target must be the caller itself or a spawn below it (a caller with no spawn ID: a
    spawn of its chat), in the caller's own project. Sandboxes let these commands write
    outside them, so this scope, not the sandbox, keeps a session from closing or rearming
    spawns it doesn't own.
    """

    resolved_context = runtime_context(ctx)
    has_session = _has_session(resolved_context)
    if not has_session and not allow_terminal:
        named = (spawn_id or "").strip()
        cancel = command_for_reader(
            f"meridian spawn cancel {named or '<id>'}",
            project=named_project() if not named or claim_root(local_id(named)) is None else None,
        )
        raise ValueError(
            f"No session context (MERIDIAN_SPAWN_ID and MERIDIAN_CHAT_ID not set): {_SIGNAL_SCOPE} "
            f"To stop a spawn from here, run `{cancel}`."
        )
    candidate = resolve_caller_spawn_id(spawn_id, ctx)
    target = resolve_spawn_target(project_root, candidate, runtime_root=runtime_root)
    record = spawn_store.get_spawn(target.runtime_root, target.spawn_id)
    if record is None:
        raise RefNotFound(target.spawn_id, "spawn")
    if record.record_mode == "historical":
        raise ValueError("Historical records have no live process ownership")
    if not has_session:
        return record, target
    caller_spawn_id, caller_chat_id = _caller_anchors(
        resolved_context, own_root=runtime_root, root=target.runtime_root
    )
    if record.id == caller_spawn_id or _row_in_caller_scope(
        target.runtime_root,
        record,
        caller_spawn_id=caller_spawn_id,
        caller_chat_id=caller_chat_id,
    ):
        return record, target
    owner = record.parent_id or spawn_owner_chat_id(record)
    if owner is None or owner == TERMINAL_OWNER_CHAT_ID:
        remedy = "Ask the person who started it to cancel it."
    else:
        # A machine-wide ID finds its project from anywhere; an older one needs -C.
        project = target.project_root if claim_root(owner) is None else None
        message = command_for_reader(f"meridian message {owner}", project=project)
        remedy = f"Ask its owner ({owner}) with `{message}`."
    raise ValueError(f"Spawn {record.id} is outside your session's scope; {_SIGNAL_SCOPE} {remedy}")


_BARE_REARM_WARNING = (
    '`meridian spawn rearm` without `--reason "..."` is deprecated; '
    "the next minor release requires a reason."
)


def _signal_refusal(
    row: SpawnRecord,
    kind: SpawnSignalKind,
    accepted: frozenset[SpawnSignalKind] | None,
) -> str | None:
    """Return why nothing will consume ``kind`` for this lock-consistent row.

    ``accepted`` is the runner's declared set; ``None`` means it hasn't declared.
    """

    label = f"{row.id} ({row.harness})" if row.harness else row.id
    if row.kind == "primary":
        return (
            f"Spawn {label} is a primary session; `meridian spawn {kind}` applies only "
            "to child spawns."
        )
    if is_terminal_spawn_status(row.status) or row.status == SpawnStatus.FINALIZING:
        return (
            f"Spawn {label} is no longer running (status: {row.status}); "
            f"nothing will read a {kind} signal."
        )
    if accepted is not None and kind not in accepted:
        if not accepted:
            return f"Spawn {label} accepts no completion signals."
        commands = " or ".join(f"`meridian spawn {item}`" for item in sorted(accepted))
        return f"Spawn {label} does not consume {kind} signals; it accepts only {commands}."
    if kind == "rearm":
        snapshot = row.launch_policy_snapshot
        budget = None if snapshot is None else snapshot.execution_policy.resident_rearm_budget
        if budget is not None and row.resident_rearm_count >= budget:
            return (
                f"Spawn {label} has used its rearm budget ({row.resident_rearm_count}/{budget}), "
                "so its completion window can't be extended. Run "
                f"`{command_for_reader(f'meridian spawn done {row.id}')}` to finish."
            )
    return None


def _spawn_signal_sync(
    payload: SpawnSignalInput,
    *,
    kind: SpawnSignalKind,
    command: str,
    rearm: RearmRequest | None = None,
    ctx: RuntimeContext | None = None,
    sink: OutputSink | None = None,
    prepared: RuntimeWriteContext | None = None,
) -> SpawnActionOutput:
    _ = sink
    if prepared is not None:
        project_root = project_root_from_prepared(prepared)
        runtime_root = runtime_root_from_prepared_for_read(
            prepared,
            project_root=project_root,
        )
    else:
        project_root, _ = resolve_runtime_root_and_config(payload.project_root)
        runtime_root = resolve_runtime_root(project_root)
    try:
        target, location = _resolve_signal_spawn(
            project_root=project_root,
            runtime_root=runtime_root,
            spawn_id=payload.spawn_id,
            ctx=ctx,
        )
        runtime_root = location.runtime_root
        resolved_spawn_id = target.id
        launch = LaunchPaths.for_row(runtime_root, target)
        refusal: str | None = None
        reported = False

        def consumer_reads_signal(stored: SpawnRecord) -> bool:
            # Decided under the published-artifact lock that guards the write.
            nonlocal refusal, reported
            row = read_derived(runtime_root, stored.id) or stored
            accepted = read_accepted_signals(launch)
            refusal = _signal_refusal(row, kind, accepted)
            reported = accepted is not None
            return refusal is None

        if not write_spawn_signal(
            launch,
            kind,
            can_write=consumer_reads_signal,
            rearm=rearm,
        ):
            raise ValueError(refusal or f"Spawn '{resolved_spawn_id}' not found")
    except ValueError as exc:
        return SpawnActionOutput(
            command=command,
            status="failed",
            message=str(exc),
            error=str(exc),
            exit_code=1,
        )
    message = f"Spawn {kind} signal written."
    if not reported:
        message = (
            f"Spawn {kind} signal written; delivery unconfirmed: {resolved_spawn_id} has not "
            "reported which signals it reads (it may still be starting, or its runner "
            "predates signal reporting)."
        )
    return SpawnActionOutput(
        command=command,
        status="succeeded",
        spawn_id=resolved_spawn_id,
        message=message,
        warning=_BARE_REARM_WARNING if rearm is not None and rearm.reason is None else None,
    )


def spawn_done_sync(
    payload: SpawnSignalInput,
    ctx: RuntimeContext | None = None,
    *,
    sink: OutputSink | None = None,
    prepared: RuntimeWriteContext | None = None,
) -> SpawnActionOutput:
    return _spawn_signal_sync(
        payload,
        kind="done",
        command="spawn.done",
        ctx=ctx,
        sink=sink,
        prepared=prepared,
    )


def spawn_rearm_sync(
    payload: SpawnRearmInput,
    ctx: RuntimeContext | None = None,
    *,
    sink: OutputSink | None = None,
    prepared: RuntimeWriteContext | None = None,
) -> SpawnActionOutput:
    return _spawn_signal_sync(
        payload,
        kind="rearm",
        command="spawn.rearm",
        rearm=RearmRequest(long=payload.long, reason=payload.reason),
        ctx=ctx,
        sink=sink,
        prepared=prepared,
    )


async def _spawn_cancel_impl(
    payload: SpawnCancelInput,
    ctx: RuntimeContext | None = None,
    *,
    sink: OutputSink | None = None,
    prepared: RuntimeWriteContext | None = None,
) -> SpawnActionOutput:
    _ = sink
    resolved_context = runtime_context(ctx)
    _refuse_remote_session_cancel()
    project_root, runtime_root = _cancel_roots(payload.project_root, prepared)
    row, target = _resolve_signal_spawn(
        project_root=project_root,
        runtime_root=runtime_root,
        spawn_id=payload.spawn_id,
        ctx=resolved_context,
        allow_terminal=True,
    )
    return await _cancel_target(
        target, row, payload, resolved_context, project_root, runtime_root, prepared=prepared
    )


def _cancel_roots(project: str | None, prepared: RuntimeWriteContext | None) -> tuple[Path, Path]:
    if prepared is not None:
        project_root = project_root_from_prepared(prepared)
        return project_root, runtime_root_from_prepared_for_read(
            prepared, project_root=project_root
        )
    project_root, _ = resolve_runtime_root_and_config(project)
    return project_root, resolve_runtime_root(project_root)


async def _cancel_target(
    target: RunTarget,
    row: SpawnRecord,
    payload: SpawnCancelInput,
    resolved_context: RuntimeContext,
    project_root: Path,
    runtime_root: Path,
    *,
    prepared: RuntimeWriteContext | None,
) -> SpawnActionOutput:
    spawn_id = str(target.spawn_id)
    service_project = project_root
    lifecycle: SpawnLifecycleService | None = None
    hooks_skipped = False
    if not same_runtime_root(target.runtime_root, runtime_root):
        runtime_root = target.runtime_root
        if target.project_root is not None and target.project_root.is_dir():
            service_project = target.project_root
        else:
            # The hooks' config went with the directory: there is nothing to load, and a
            # session that can be found by ID must still be stoppable.
            lifecycle = SpawnLifecycleService(runtime_root)
            hooks_skipped = True
    spawn_service = build_spawn_application_service_from_roots(
        service_project, runtime_root, lifecycle=lifecycle
    )
    register_debug_trace_observer()
    cancel_owner = str(resolved_context.spawn_id or "cli")
    if prepared is None:
        setup_telemetry(runtime_root=runtime_root, logical_owner=cancel_owner)
    register_spawn_telemetry_observer()
    try:
        outcome = await spawn_service.cancel_observed(row, force=payload.force)
    except RuntimeError as exc:
        return SpawnActionOutput(
            command="spawn.cancel",
            status="failed",
            spawn_id=spawn_id,
            message=f"Cancel failed: {exc}",
            error=str(exc),
            exit_code=1,
        )
    if payload.observe and outcome.status == "cancelled":
        record_result_shown_to_caller(
            runtime_root=runtime_root,
            caller=resolved_context,
            spawn_id=outcome.spawn_id,
            launch_number=outcome.launch_number,
        )
    output = _spawn_cancel_output_from_outcome(outcome)
    if hooks_skipped:
        output = output.model_copy(
            update={
                "message": f"{output.message} Its project directory is gone, so no project "
                "hooks ran."
            }
        )
    return output


def spawn_cancel_all_sync(
    payload: SpawnCancelAllInput,
    ctx: RuntimeContext | None = None,
    *,
    sink: OutputSink | None = None,
    prepared: RuntimeWriteContext | None = None,
) -> SpawnCancelAllOutput:
    _ = sink
    resolved_context = runtime_context(ctx)
    _refuse_remote_session_cancel()
    project_root, runtime_root = _cancel_roots(payload.project_root, prepared)
    work_id = (payload.work or "").strip() or None
    caller_spawn_id, caller_chat_id = _caller_anchors(
        resolved_context, own_root=runtime_root, root=runtime_root
    )
    if _has_session(resolved_context):
        if payload.include_others:
            raise ValueError(
                "--include-others is only available from a terminal without a session. "
                "To cancel a specific spawn outside your scope, message its owner."
            )
        if caller_spawn_id is None and caller_chat_id is None:
            raise ValueError(f"These spawns are in another project; {_SIGNAL_SCOPE}")
    elif not payload.include_others:
        raise ValueError(
            "No session context. Use --include-others to cancel all non-primary running spawns."
        )

    stored_rows = indexed_spawn_scan(runtime_root, statuses=set(ACTIVE_SPAWN_STATUSES)).records
    active_work_ids = (
        active_session_work_ids(runtime_root)
        if work_id is not None and payload.include_primaries
        else {}
    )

    results: list[SpawnActionOutput] = []
    for candidate in stored_rows:
        if work_id is not None and spawn_work_id(candidate, active_work_ids) != work_id:
            continue
        row = read_state(runtime_root / "spawns", candidate.id, include_prompt=False)
        if (
            row is None
            or row.record_mode == "historical"
            or row.status not in ACTIVE_SPAWN_STATUSES
            or (row.kind == "primary" and not payload.include_primaries)
            or not (
                payload.include_others
                or _row_in_caller_scope(
                    runtime_root,
                    row,
                    caller_spawn_id=caller_spawn_id,
                    caller_chat_id=caller_chat_id,
                )
            )
        ):
            continue
        if work_id is not None:
            if row.kind == "primary":
                if not row.chat_id or row.chat_id not in session_store.list_active_sessions(
                    runtime_root
                ):
                    continue
                chat = session_store.chat_record(runtime_root, row.chat_id, require_supported=True)
                if chat is None or (chat.active_work_id or "").strip() != work_id:
                    continue
            elif spawn_work_id(row, {}) != work_id:
                continue
        try:
            result = asyncio.run(
                _cancel_target(
                    RunTarget(SpawnId(row.id), runtime_root, project_root),
                    row,
                    SpawnCancelInput(
                        spawn_id=row.id,
                        force=payload.include_primaries,
                        observe=payload.observe,
                    ),
                    resolved_context,
                    project_root,
                    runtime_root,
                    prepared=prepared,
                )
            )
        except ValueError as exc:
            result = SpawnActionOutput(
                command="spawn.cancel",
                status="failed",
                spawn_id=row.id,
                message=f"Cancel failed: {exc}",
                error=str(exc),
                model=row.model,
                harness_id=row.harness,
                exit_code=1,
            )
        results.append(result)

    finalizing_count = sum(1 for result in results if result.status == "finalizing")
    failed_count = sum(1 for result in results if result.status == "failed")
    timed_out_count = sum(1 for result in results if result.status == "timed_out")
    cancelled_count = sum(
        1
        for result in results
        if result.status == "finalizing"
        or (result.status in TERMINAL_SPAWN_STATUSES and result.status == "cancelled")
    )
    return SpawnCancelAllOutput(
        work=work_id,
        total_running=len(results),
        cancelled_count=cancelled_count,
        finalizing_count=finalizing_count,
        failed_count=failed_count,
        timed_out_count=timed_out_count,
        results=tuple(results),
    )


def spawn_cancel_sync(
    payload: SpawnCancelInput,
    ctx: RuntimeContext | None = None,
    *,
    sink: OutputSink | None = None,
    prepared: RuntimeWriteContext | None = None,
) -> SpawnActionOutput:
    return asyncio.run(_spawn_cancel_impl(payload, ctx=ctx, sink=sink, prepared=prepared))
