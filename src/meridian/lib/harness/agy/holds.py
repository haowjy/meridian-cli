"""The primary rows one ``agy`` process's MCP server holds, one thread per conversation.

A conversation becomes a Meridian primary row (harness ``agy``, the conversation ID as its
native session) when the server adopts it. The row has no runner PID: its launch lock is
its only liveness, so a cancel or a recovery pass can never signal the person's TUI. For
plain ``agy`` this server creates the row and holds the lock while the process lives; for
``meridian agy`` the launcher created the row, holds the lock and ends the row, and this
server only binds the first conversation to it. A row whose holder is killed reads as
crashed and is finished by recovery.

Each hold runs on its own thread because ``primary_hold`` blocks, and serves the row's
control socket on that thread's own event loop.
"""

from __future__ import annotations

import asyncio
import logging
import os
import shlex
import threading
import time
from collections.abc import Coroutine
from contextlib import ExitStack, suppress
from dataclasses import dataclass, field
from pathlib import Path
from types import MappingProxyType
from typing import TYPE_CHECKING, Any, NamedTuple

from meridian.env_registry import session_free_env
from meridian.lib.core.delivery import DeliveryKind, MessageRoute, MessageSender
from meridian.lib.harness.agy import turn_queue
from meridian.lib.harness.agy.idle import AgyIdleSensor, detect_ttl, format_idle_prompt
from meridian.lib.harness.agy.state import (
    agy_root,
    is_safe_id,
    process_birth,
    read_json,
    read_sensor_state,
    request_path,
    row_path,
    write_private_json,
)
from meridian.lib.platform.locking import lock_file

if TYPE_CHECKING:
    from meridian.lib.launch.continue_launch import ContinueHold
    from meridian.lib.mcp.memory_watch import ReportTarget
    from meridian.lib.state.paths import LaunchPaths

logger = logging.getLogger(__name__)

_ADOPT_WAIT_SECONDS = 20.0
_CLOSE_WAIT_SECONDS = 0.3
# A conversation whose hold failed is retried by the poll no sooner than this; a tool call
# for it retries at once.
_RETRY_SECONDS = 10.0


class HoldError(RuntimeError):
    """A conversation has no row to run as; the text says why and is shown to the model."""


@dataclass(frozen=True)
class HeldRow:
    """What a tool call needs to run as the conversation's session."""

    spawn_id: str
    chat_id: str
    project_root: Path
    runtime_root: Path
    cwd: Path
    may_spawn: bool


def call_env(row: HeldRow) -> dict[str, str]:
    """The environment of one command: the session's identity and spawn access.

    The server's own environment belongs to whoever started ``agy``, so session facts
    come only from the conversation's row; the config set in that shell stays.
    """

    from meridian.lib.context.resolved import ResolvedContext
    from meridian.lib.core.caller_boundary import CALLER_BOUNDARY_ENV, CallerBoundary
    from meridian.lib.core.types import SpawnId

    env = session_free_env(os.environ)
    env.update(
        ResolvedContext(
            spawn_id=SpawnId(row.spawn_id),
            project_root=row.project_root,
            runtime_root=row.runtime_root,
            chat_id=row.chat_id,
        ).child_env_overrides(increment_depth=False)
    )
    if not row.may_spawn:
        # This MCP call runs outside agy's shell sandbox; it gets no sandbox floor.
        env[CALLER_BOUNDARY_ENV] = CallerBoundary(
            pid_namespace=None,
            sandbox="danger-full-access",
            network=None,
            has_spawn_capability=False,
            primary=True,
        ).to_env_value()
    return env


def _idle_env(row: HeldRow) -> dict[str, str]:
    env = call_env(row)
    env["_MERIDIAN_HARNESS"] = "agy"
    return env


class _Reopen(NamedTuple):
    chat_id: str
    hold: ContinueHold


@dataclass
class _Hold:
    conversation: str
    ready: threading.Event = field(default_factory=threading.Event)
    stop: threading.Event = field(default_factory=threading.Event)
    row: HeldRow | None = None
    borrowed_launch_number: int | None = None
    borrowed_server: tuple[int, str] | None = None
    error: str | None = None
    thread: threading.Thread | None = None


class ConversationHolds:
    def __init__(self, proc_dir: Path) -> None:
        self._proc_dir = proc_dir
        self._holds: dict[str, _Hold] = {}
        self._failures: dict[str, tuple[str, float]] = {}  # conversation -> (error, when)
        self._lock = threading.Lock()

    def sync(self) -> None:
        """Adopt every primary conversation of this ``agy`` process that has no hold yet."""

        for path in sorted((self._proc_dir / "requests").glob("*.json")):
            with self._lock:
                failure = self._failures.get(path.stem)
            if failure is None or time.monotonic() - failure[1] >= _RETRY_SECONDS:
                self._adopt(path.stem)

    def row_for(self, conversation: str) -> HeldRow:
        """The row held for ``conversation``, adopting it first when its request just arrived.

        Raises ``HoldError`` when there is none, and a failed hold is dropped, so the next
        call or poll adopts again.
        """

        hold = self._adopt(conversation)
        if hold is None:
            raise HoldError(
                "This agy conversation is not registered as a Meridian session, so nothing ran. "
                "In a Meridian project, run `meridian mars sync` and restart agy to load its hooks."
            )
        hold.ready.wait(_ADOPT_WAIT_SECONDS)
        if hold.row is None:
            raise HoldError(
                "Meridian could not hold this Antigravity conversation as a session, so "
                f"nothing ran: {hold.error or 'timed out'}. If another agy process has the "
                "conversation open, close it; the next call retries."
            )
        return hold.row

    def memory_report_targets(self) -> list[ReportTarget]:
        """One memory report per held row, each listing the rows in its runtime root."""

        from meridian.lib.mcp.memory_watch import ReportTarget

        # A memory report must still work if adoption is stuck holding _lock.
        held = [
            (hold.conversation, row)
            for hold in self._holds.copy().values()
            if (row := hold.row) is not None and hold.borrowed_launch_number is None
        ]
        by_root: dict[Path, list[dict[str, str]]] = {}
        for conversation, row in held:
            by_root.setdefault(row.runtime_root, []).append(
                {"conversation": conversation, "spawn_id": row.spawn_id, "chat_id": row.chat_id}
            )
        return [
            ReportTarget(
                row.runtime_root,
                row.spawn_id,
                {"spawn_id": row.spawn_id, "chat_id": row.chat_id},
                {"held_conversations": by_root[row.runtime_root]},
            )
            for _, row in held
        ]

    def close(self) -> None:
        """End every row now; whatever a kill leaves unfinished reads as crashed."""

        with self._lock:
            holds = list(self._holds.values())
        for hold in holds:
            hold.stop.set()
        deadline = time.monotonic() + _CLOSE_WAIT_SECONDS
        for hold in holds:
            if hold.thread is not None:
                hold.thread.join(max(0.0, deadline - time.monotonic()))

    def _adopt(self, conversation: str) -> _Hold | None:
        with self._lock:
            known = self._holds.get(conversation)
            if known is not None and (
                known.borrowed_launch_number is None
                or (
                    known.row is not None
                    and _is_live(known.row, conversation, known.borrowed_launch_number)
                    and (
                        known.borrowed_server is None
                        or process_birth(known.borrowed_server[0]) == known.borrowed_server[1]
                    )
                )
            ):
                return known
            request = read_json(request_path(self._proc_dir, conversation))
            if request is None or request.get("role") != "primary":
                return None
            hold = _Hold(conversation)
            self._holds[conversation] = hold
        hold.thread = threading.Thread(
            target=self._run,
            args=(hold, request),
            name=f"meridian-agy-hold-{conversation[:8]}",
            daemon=True,
        )
        hold.thread.start()
        return hold

    def _run(self, hold: _Hold, request: dict[str, Any]) -> None:
        try:
            _hold_row(hold, request, self._proc_dir)
        except Exception as exc:
            # Whenever it failed: a hold that stays registered keeps handing out a row
            # nobody serves. Dropped, the next call or poll adopts the conversation again.
            self._drop(hold, str(exc) or type(exc).__name__)
        finally:
            hold.ready.set()

    def _drop(self, hold: _Hold, error: str) -> None:
        hold.error = error
        with self._lock:
            if self._holds.get(hold.conversation) is hold:
                del self._holds[hold.conversation]
            previous = self._failures.get(hold.conversation)
            self._failures[hold.conversation] = (error, time.monotonic())
        if previous is None or previous[0] != error:
            logger.warning("agy conversation %s was not held: %s", hold.conversation, error)


def _may_spawn(project_root: Path, agent: str) -> bool:
    from meridian.lib.catalog.agent import parse_agent_profile
    from meridian.lib.launch.policies import resolve_spawn_access
    from meridian.lib.ops.mars import mars_resolve_agent

    profile = None
    if agent:
        try:
            path = mars_resolve_agent(project_root, agent)
            profile = parse_agent_profile(path)
        except (OSError, ValueError) as exc:
            logger.warning("agy spawn access for %r: using no profile (%s)", agent, exc)
    return resolve_spawn_access(profile, kind="primary").may_spawn


def _is_live(held: HeldRow, conversation: str, launch_number: int) -> bool:
    from meridian.lib.state.spawn_status import read_derived

    row = read_derived(held.runtime_root, held.spawn_id)
    return (
        row is not None
        and row.status == "running"
        and row.harness == "agy"
        and row.kind == "primary"
        and row.runner_pid is None
        and row.continue_chat_id == held.chat_id
        and row.harness_session_id == conversation
        and row.launch is not None
        and row.launch.n == launch_number
    )


def _peer_row(
    proc_dir: Path, conversation: str, project_root: Path, runtime_root: Path, cwd: Path
) -> tuple[HeldRow, int, tuple[int, str] | None] | None:
    """A second server of this agy process can call as the owner without holding its row.

    For a ``meridian agy`` launched row, the launcher keeps the row live after the MCP server
    exits, so a recorded ``server_pid``/``server_birth`` that no longer matches means the
    previous server died and this server must take over serving instead of borrowing.
    """

    published = read_json(row_path(proc_dir, conversation))
    if (
        published is None
        or published.get("project_root") != project_root.as_posix()
        or published.get("runtime_root") != runtime_root.as_posix()
    ):
        return None
    spawn_id, chat_id = published.get("spawn_id"), published.get("chat_id")
    n, may_spawn = published.get("launch_number"), published.get("may_spawn")
    if not (
        isinstance(spawn_id, str)
        and is_safe_id(spawn_id)
        and isinstance(chat_id, str)
        and is_safe_id(chat_id)
        and isinstance(n, int)
        and isinstance(may_spawn, bool)
    ):
        return None
    server_pid = published.get("server_pid")
    server_birth = published.get("server_birth")
    server: tuple[int, str] | None = None
    if type(server_pid) is int and isinstance(server_birth, str):
        if process_birth(server_pid) != server_birth:
            return None
        server = (server_pid, server_birth)
    held = HeldRow(spawn_id, chat_id, project_root, runtime_root, cwd, may_spawn)
    return (held, n, server) if _is_live(held, conversation, n) else None


def _server_identity() -> dict[str, Any]:
    pid = os.getpid()
    birth = process_birth(pid)
    return {"server_pid": pid, "server_birth": birth} if birth is not None else {}


def _attach_launched_row(
    hold: _Hold,
    adoption: ExitStack,
    proc_dir: Path,
    project_root: Path,
    runtime_root: Path,
    cwd: Path,
    conversation: str,
    adopt_spawn_id: str,
    agent: str,
    may_spawn: bool,
) -> bool:
    """Bind ``conversation`` to the live primary row the ``meridian agy`` launcher holds.

    The launcher already created the row with all resolved launch settings (work item,
    task dir, prompt, lineage, policy) and holds its launch lock and session scope until
    ``agy`` exits. This server binds the native conversation ID, publishes the row, and
    serves its control socket, idle sidecar and child-result watcher.
    """
    from meridian.lib.bootstrap.services import build_spawn_application_service_from_roots
    from meridian.lib.state import session_store, spawn_store
    from meridian.lib.state.native_binding import Conflict
    from meridian.lib.state.native_identity import NativeKeyFields
    from meridian.lib.state.paths import LaunchPaths
    from meridian.lib.state.spawn_status import read_derived

    # Derived, not stored: a launcher killed before this conversation's first message leaves
    # a stored ``running`` row whose launch lock nobody holds.
    target = read_derived(runtime_root, adopt_spawn_id)
    if (
        target is None
        or target.status != "running"
        or target.harness != "agy"
        or target.kind != "primary"
        or target.runner_pid is not None
        or target.launch is None
    ):
        return False
    chat_id = (target.continue_chat_id or target.entry_chat_id or "").strip()
    if not chat_id:
        return False
    # A conversation another chat already owns (``-- --conversation``, or a nested ``agy``
    # that inherited the handle) is reopened through its own row, never bound twice.
    if session_store.native_chats(runtime_root, conversation) not in ((), (chat_id,)):
        return False
    # Bind under the launcher's session generation and startup attempt, so the model
    # selection it recorded belongs to this conversation and a continue replays it.
    rows = session_store.chat_rows(runtime_root, chat_id)
    generation = next(
        (
            event.session_instance_id
            for event in reversed(rows)
            if isinstance(event, session_store.SessionStartEvent)
        ),
        None,
    )
    attempt = next(
        (
            event.startup_attempt_id
            for event in reversed(rows)
            if isinstance(
                event, (session_store.SessionUpdateEvent, session_store.SessionModelSelectionEvent)
            )
            and event.session_instance_id == generation
            and event.startup_attempt_id is not None
        ),
        None,
    )
    if generation is None or attempt is None:
        return False

    outcome = session_store.update_session_harness_id(
        runtime_root,
        chat_id,
        NativeKeyFields("agy", session_id=conversation),
        source="observed",
        session_instance_id=generation,
        startup_attempt_id=attempt,
    )
    if isinstance(outcome, Conflict):
        return False
    spawn_store.update_spawn(runtime_root, adopt_spawn_id, harness_session_id=conversation)
    service = build_spawn_application_service_from_roots(project_root, runtime_root)
    service.lifecycle.bootstrap_from_disk(adopt_spawn_id)

    launch = LaunchPaths.for_row(runtime_root, target)
    held = HeldRow(
        adopt_spawn_id,
        chat_id,
        project_root,
        runtime_root,
        cwd,
        may_spawn=may_spawn,
    )
    write_private_json(
        row_path(proc_dir, conversation),
        {
            "spawn_id": held.spawn_id,
            "chat_id": held.chat_id,
            "agent": agent or target.agent or "",
            "project_root": project_root.as_posix(),
            "runtime_root": runtime_root.as_posix(),
            "launch_number": launch.n,
            "may_spawn": may_spawn,
            **_server_identity(),
        },
    )
    hold.row = held
    hold.ready.set()
    adoption.close()
    _run_loop(_serve(launch, held, conversation, proc_dir, hold.stop))
    return True


def _hold_row(hold: _Hold, request: dict[str, Any], proc_dir: Path) -> None:
    # Imported here: the hook shares this package and must not load the launch stack.
    from meridian.lib.bootstrap.services import build_spawn_application_service_from_roots
    from meridian.lib.config.project_root import resolve_project_root_resolution
    from meridian.lib.core.domain import PrimarySessionMetadata
    from meridian.lib.core.execution_policy import ResolvedExecutionPolicy
    from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
    from meridian.lib.core.types import SpawnId
    from meridian.lib.launch.primary_hold import PrimaryRow, primary_hold
    from meridian.lib.launch.request import SessionRequest
    from meridian.lib.launch.session_links import republish_chat_links
    from meridian.lib.ops.runtime import resolve_runtime_root
    from meridian.lib.state import spawn_store

    conversation = hold.conversation
    agent = str(request.get("agent") or "")
    model = str(request.get("model") or "")
    approval = request.get("approval") or None
    # The command the person ran named this agent and approval; the snapshot is what a
    # continue replays, so ``meridian agy --continue`` restores them.
    provenance: dict[str, str] = {}
    if agent:
        provenance["agent_source"] = "cli"
    if approval:
        provenance["approval_source"] = "cli"
    policy = LaunchPolicySnapshot(
        model=model,
        harness="agy",
        agent=agent or None,
        # The plugin records no rules: a continue asks Mars for the agent's current ones.
        tool_rules_recorded=False,
        execution_policy=ResolvedExecutionPolicy(approval=approval),
        field_provenance=provenance,
    )
    cwd = Path(str(request.get("cwd") or Path.home()))
    project_root = resolve_project_root_resolution(execution_cwd=cwd, ignore_env=True).project_root
    runtime_root = resolve_runtime_root(project_root)
    started = time.monotonic()
    # Unlike the inbox lock, this covers binding a native ID to a chat, across all
    # agy processes. Only the launch lock stays held while serving the conversation.
    with ExitStack() as adoption, ExitStack() as lifetime:
        adoption.enter_context(lock_file(agy_root() / "adoption-locks" / f"{conversation}.lock"))
        peer = _peer_row(proc_dir, conversation, project_root, runtime_root, cwd)
        if peer is not None:
            borrowed, hold.borrowed_launch_number, hold.borrowed_server = peer
            hold.row = borrowed
            return
        may_spawn = _may_spawn(project_root, agent)
        adopt_spawn_id = request.get("adopt_spawn_id")
        if (
            isinstance(adopt_spawn_id, str)
            and is_safe_id(adopt_spawn_id)
            and _attach_launched_row(
                hold,
                adoption,
                proc_dir,
                project_root,
                runtime_root,
                cwd,
                conversation,
                adopt_spawn_id,
                agent,
                may_spawn,
            )
        ):
            return
        service = build_spawn_application_service_from_roots(project_root, runtime_root)
        resumed = _reopen(
            project_root,
            runtime_root,
            conversation,
            named_spawn_id=request.get("continue_spawn_id"),
        )
        if resumed is not None:
            lifetime.enter_context(resumed.hold.slot)
        row = PrimaryRow(
            spawn_id=(
                spawn_store.reserve_launch(runtime_root).spawn_id
                if resumed is None
                else SpawnId(resumed.hold.spawn.id)
            ),
            session_metadata=PrimarySessionMetadata(
                harness="agy",
                model=model,
                agent=agent,
                agent_path="",
                skills=(),
                skill_paths=(),
            ),
            session_request=SessionRequest(),
            prompt="Antigravity session",
            control_root=project_root,
            execution_cwd=cwd,
            resume_chat_id=resumed.chat_id if resumed else None,
            harness_session_id=conversation,
        )
        primary = lifetime.enter_context(
            primary_hold(
                row, spawn_service=service, continue_hold=resumed.hold if resumed else None
            )
        )
        launch = primary.start(work_id=None)
        primary.bind_observed_identity(
            conversation, harness="agy", policy=policy, observed_model=model or None
        )
        service.lifecycle.bootstrap_from_disk(str(launch.spawn_id))
        held = HeldRow(
            str(launch.spawn_id),
            primary.chat_id,
            project_root,
            runtime_root,
            cwd,
            may_spawn=may_spawn,
        )
        # A launched primary gets its links from launch preparation; this one has none, and
        # its hook names them to the model.
        republish_chat_links(project_root, runtime_root, held.chat_id, spawn_id=held.spawn_id)
        write_private_json(
            row_path(proc_dir, conversation),
            {
                "spawn_id": held.spawn_id,
                "chat_id": held.chat_id,
                "agent": agent,
                "project_root": project_root.as_posix(),
                "runtime_root": runtime_root.as_posix(),
                "launch_number": launch.n,
                "may_spawn": may_spawn,
            },
        )
        hold.row = held
        hold.ready.set()
        adoption.close()
        failure: str | None = None
        try:
            _run_loop(_serve(launch, held, conversation, proc_dir, hold.stop))
        except Exception as exc:
            failure = str(exc) or type(exc).__name__
            raise
        finally:
            primary.complete(
                exit_code=0 if failure is None else 1,
                extraction=None,
                started_monotonic=started,
                cancellation_observed=False,
                identity_error=None,
                launch_failure=failure,
            )


def _run_loop(main: Coroutine[Any, Any, None]) -> None:
    """``asyncio.run`` without its wait for worker threads.

    A notice mid-send holds a worker for up to 10 s, and ``agy`` gives the server about
    400 ms at exit: the row must complete first.
    """

    loop = asyncio.new_event_loop()
    try:
        loop.run_until_complete(main)
        loop.run_until_complete(loop.shutdown_asyncgens())
    finally:
        loop.close()


def _reopen(
    project_root: Path,
    runtime_root: Path,
    conversation: str,
    *,
    named_spawn_id: str | None = None,
) -> _Reopen | None:
    """The chat this conversation already belongs to, and the hold to reopen its row with."""

    from meridian.lib.launch.continue_launch import begin_continue, resolve_continue_target
    from meridian.lib.state import session_store, spawn_store
    from meridian.lib.state.session_identity import chat_owner_spawn

    chats = session_store.native_chats(runtime_root, conversation)
    if not chats:
        return None
    try:
        (chat_id,) = chats
    except ValueError:
        raise ValueError(
            f"conversation {conversation} is bound to several chats: {chats}"
        ) from None
    owner = chat_owner_spawn(runtime_root, chat_id)
    target = spawn_store.get_spawn(runtime_root, str(owner)) if owner is not None else None
    if target is None:
        raise ValueError(
            f"conversation {conversation} belongs to {chat_id}, but its spawn is missing. "
            f"Run `agy --conversation {shlex.quote(conversation)}` to resume without Meridian, "
            "or run `meridian agy` to start a new tracked conversation."
        )
    # Both refusals end in CLI advice ("; use meridian message ... or --fork ..."), which the
    # agy model cannot act on: keep the cause.
    try:
        target, _ = resolve_continue_target(
            runtime_root,
            target,
            named_by_spawn_ref=named_spawn_id == target.id,
            chat_id=chat_id,
            parent_id=None,
            kind="primary",
        )
        hold = begin_continue(
            project_root=project_root,
            runtime_root=runtime_root,
            target=target,
            chat_id=chat_id,
            parent_id=None,
            caller_spawn_id=None,
            dry_run=False,
        )
    except ValueError as exc:
        raise ValueError(str(exc).partition("; ")[0]) from exc
    assert hold is not None  # Real continues either hold the existing row or refuse.
    return _Reopen(chat_id, hold)


async def _serve(
    launch: LaunchPaths,
    held: HeldRow,
    conversation: str,
    proc_dir: Path,
    stop: threading.Event,
) -> None:
    from meridian.lib.harness.agy.child_results import watch_children
    from meridian.lib.launch.process.primary_control_socket import serving_route

    async def deliver(text: str, sender: MessageSender | None) -> DeliveryKind:
        await asyncio.to_thread(turn_queue.enqueue, conversation, text, sender)
        return DeliveryKind.QUEUED

    async with serving_route(launch, MessageRoute(deliver)):
        idle = asyncio.create_task(_run_idle(launch, held, conversation, proc_dir, stop))
        children = asyncio.create_task(watch_children(proc_dir, conversation, held))
        try:
            await asyncio.to_thread(stop.wait)
        finally:
            idle.cancel()
            children.cancel()
            with suppress(asyncio.CancelledError):
                await idle
            with suppress(asyncio.CancelledError):
                await children


async def _run_idle(
    launch: LaunchPaths,
    held: HeldRow,
    conversation: str,
    proc_dir: Path,
    stop: threading.Event,
) -> None:
    """Idle notices for the conversation; a failure here never ends the row."""

    from meridian.lib.core.types import HarnessId
    from meridian.lib.harness.idle_types import SidecarContext
    from meridian.lib.launch.hold_idle import run_hold_idle
    from meridian.lib.state.primary_meta import record_turn_activity

    try:
        ctx = SidecarContext(
            harness_id=HarnessId.AGY,
            harness_session_id=conversation,
            env=MappingProxyType(_idle_env(held)),
            tui_alive=lambda: not stop.is_set(),
            launch=launch,
        )
        existing = await asyncio.to_thread(read_sensor_state, proc_dir, conversation)
        await run_hold_idle(
            lambda stored_turn_id: AgyIdleSensor(
                proc_dir,
                conversation,
                stored_turn_id=stored_turn_id,
                report_activity=lambda activity: record_turn_activity(launch, activity),
            ),
            ctx,
            reattach=bool(existing is not None and existing.armed),
            detect_ttl=detect_ttl,
            format_idle_prompt=format_idle_prompt,
        )
    except Exception:
        logger.warning("agy conversation %s has no idle notices", conversation, exc_info=True)


__all__ = ["ConversationHolds", "HeldRow", "HoldError", "call_env"]
