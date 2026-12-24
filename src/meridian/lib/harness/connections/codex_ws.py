from __future__ import annotations

import asyncio
import contextlib
import json
import logging
import os
import socket
import time as _time
from asyncio.subprocess import Process
from collections.abc import AsyncIterator, Awaitable, Callable
from io import BufferedWriter
from pathlib import Path
from typing import TYPE_CHECKING, Any, ClassVar, Final, cast

import websockets
from websockets.exceptions import ConnectionClosedError, ConnectionClosedOK

if TYPE_CHECKING:
    from meridian.lib.observability.debug_tracer import DebugTracer

from meridian import __version__
from meridian.lib.core.delivery import (
    TUI_MOVED_MESSAGE,
    DeliveryKind,
    DeliveryRefused,
    TransportDead,
)
from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.bundle import (
    project_managed_primary_backend_command,
    project_managed_primary_bootstrap,
)
from meridian.lib.harness.codex_bootstrap import bootstrap_turn_prompt
from meridian.lib.harness.codex_rollout import (
    find_attachable_rollout_session_id,
    resolve_codex_home,
)
from meridian.lib.harness.codex_tool_hook import check_hooks_list
from meridian.lib.harness.connections.base import (
    MAX_HARNESS_MESSAGE_BYTES,
    AutoAcceptHandler,
    ConnectionCapabilities,
    ConnectionConfig,
    ConnectionState,
    HarnessConnection,
    HarnessRequest,
    InteractiveHandler,
    ObserverEndpoint,
    PrimaryRuntimeRequestPolicy,
    RawHarnessEvent,
    ServerRequestHandler,
    StopProgressCallback,
    StopResult,
    not_ready,
    reap_on_ownership_transfer_failure,
    validate_prompt_size,
)
from meridian.lib.harness.connections.errors import PortBindError
from meridian.lib.harness.connections.liveness import (
    BackendLivenessPolicy,
    EventStreamLivenessTimeout,
    LivenessDecision,
)
from meridian.lib.harness.connections.managed_backend import (
    ManagedBackendConfig,
    launch_managed_backend,
)
from meridian.lib.harness.connections.resident_backend import ResidentBackendControl
from meridian.lib.harness.projections.permissions_codex import compile_codex_permissions
from meridian.lib.harness.semantics import (
    EventSemantics,
    PrimaryEventScope,
)
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.observability.trace_helpers import (
    trace_parse_error,
    trace_state_change,
    trace_wire_send,
)
from meridian.lib.platform.process_scope.base import ProcessScopeSnapshot, ScopedProcessHandle
from meridian.lib.telemetry.lifecycle import StartupPhase, StartupPhaseEmitter

_DEFAULT_CONNECT_TIMEOUT_SECONDS = 30.0
_DEFAULT_REQUEST_TIMEOUT_SECONDS = 30.0
_STOP_WAIT_TIMEOUT_SECONDS = 5.0
_PROCESS_EXIT_DIAGNOSTIC_WAIT_SECONDS = 0.1
_STDERR_EXCERPT_MAX_BYTES = 16 * 1024
# Meridian's refusal is ``reject``; Codex's is ``decline`` (the turn goes on, the model sees
# "rejected by user"). Codex cannot read ``reject`` and answers the model "approval request
# failed". Other decisions are Codex's own and pass through.
_CODEX_DECISION_BY_MERIDIAN: Final[dict[str, str]] = {"reject": "decline"}
_ADDRESS_IN_USE_MARKERS: Final[tuple[str, ...]] = (
    "address already in use",
    "address in use",
    "eaddrinuse",
)


logger = logging.getLogger(__name__)


def _ws_is_open(ws: object) -> bool:
    """Handle websockets state checks across API versions."""
    state = getattr(ws, "state", None)
    if state is not None:
        state_name = getattr(state, "name", None)
        if isinstance(state_name, str):
            return state_name == "OPEN"

        state_value = getattr(state, "value", None)
        if isinstance(state_value, int):
            return state_value == 1

        if isinstance(state, int):
            return state == 1

    closed = getattr(ws, "closed", None)
    if isinstance(closed, bool):
        return not closed

    return False


def _is_clean_websocket_close(exc: BaseException) -> bool:

    if isinstance(exc, ConnectionClosedOK):
        return True
    if not isinstance(exc, ConnectionClosedError):
        return False

    for attr in ("rcvd", "sent"):
        close_frame = getattr(exc, attr, None)
        if getattr(close_frame, "code", None) == 1000:
            return True
    return False


class _CodexRpcError(RuntimeError):
    """The app-server answered a request with a JSON-RPC error."""


class CodexConnection(HarnessConnection[ResolvedLaunchSpec]):
    """JSON-RPC 2.0 bridge between Meridian and Codex app-server."""

    _LIVENESS_TIMEOUT_SECONDS: ClassVar[float] = 120.0

    _ALLOWED_TRANSITIONS: Final[dict[ConnectionState, set[ConnectionState]]] = {
        "created": {"starting", "stopping", "stopped", "failed"},
        "starting": {"connected", "stopping", "stopped", "failed"},
        "connected": {"stopping", "failed"},
        "stopping": {"stopped", "failed"},
        "failed": {"stopped"},
        "stopped": set(),
    }

    def __init__(self, request_handler: ServerRequestHandler | None = None) -> None:
        self._state: ConnectionState = "created"
        self._spawn_id: SpawnId = SpawnId("")
        self._config: ConnectionConfig | None = None
        self._launch_spec: ResolvedLaunchSpec | None = None
        self._request_handler = request_handler or AutoAcceptHandler()

        self._process: Process | None = None
        self._ws: Any | None = None
        self._reader_task: asyncio.Task[None] | None = None
        self._backend_exit_task: asyncio.Task[None] | None = None
        self._send_lock = asyncio.Lock()
        self._stop_lock = asyncio.Lock()
        self._terminal_lock = asyncio.Lock()
        self._stderr_handle: BufferedWriter | None = None
        self._stderr_log_path: Path | None = None
        self._stderr_read_offset = 0
        self._codex_home: Path | None = None
        self._scope_handle: ScopedProcessHandle | None = None

        self._next_request_id = 1
        self._pending_requests: dict[int, asyncio.Future[dict[str, object]]] = {}
        self._hitl_requests: dict[str, object] = {}
        self._event_queue: asyncio.Queue[RawHarnessEvent | None] = asyncio.Queue()
        self._liveness = BackendLivenessPolicy(
            timeout_seconds=lambda: self._LIVENESS_TIMEOUT_SECONDS,
            now=lambda: _time.monotonic(),
            backend_pid=lambda: self._process.pid if self._process is not None else None,
            backend_birth_time=self._backend_birth_time,
        )

        self._current_turn_id: str | None = None
        self._thread_id: str | None = None
        self._tracer: DebugTracer | None = None
        self._cancel_requested = False
        self._primary_observer_mode = False
        self._tui_left_thread = False
        self._helper_thread_ids: set[str] = set()
        self._startup_emitter: StartupPhaseEmitter | None = None
        self._event_stream_ended = False
        self._startup_warnings: list[str] = []
        self._append_instructions_delivered = True

    @property
    def state(self) -> ConnectionState:
        return self._state

    @property
    def harness_id(self) -> HarnessId:
        return HarnessId.CODEX

    @property
    def spawn_id(self) -> SpawnId:
        return self._spawn_id

    @property
    def startup_warnings(self) -> tuple[str, ...]:
        return tuple(self._startup_warnings)

    @property
    def append_instructions_delivered(self) -> bool:
        return self._append_instructions_delivered

    @property
    def capabilities(self) -> ConnectionCapabilities:
        return ConnectionCapabilities(
            mid_turn_injection="interrupt_restart",
            supports_steer=True,
            supports_cancel=True,
            runtime_model_switch=False,
            supports_primary_observer=True,
            supports_runtime_hitl=not self._request_handler.no_runtime_hitl,
            supported_startup_phases=frozenset(
                phase.value
                for phase in (
                    StartupPhase.LAUNCHING_SUBPROCESS,
                    StartupPhase.WAITING_FOR_CONNECTION,
                    StartupPhase.INITIALIZING_SESSION,
                    StartupPhase.HARNESS_READY,
                    StartupPhase.HARNESS_FAILED,
                )
            ),
        )

    @property
    def session_id(self) -> str | None:
        return self._thread_id

    @property
    def primary_event_scope(self) -> PrimaryEventScope | None:
        thread_id = (self._thread_id or "").strip()
        if not thread_id:
            return None
        return PrimaryEventScope(
            harness_id=HarnessId.CODEX,
            scope_id=thread_id,
            unscoped_events_match=True,
        )

    @property
    def subprocess_pid(self) -> int | None:
        process = self._process
        if process is None:
            return None
        return process.pid

    @property
    def observer_endpoint(self) -> ObserverEndpoint | None:
        if not self._primary_observer_mode:
            return None
        config = self._config
        if config is None:
            return None
        if config.ws_port <= 0:
            return None
        ws_url = f"ws://{config.ws_bind_host}:{config.ws_port}"
        return ObserverEndpoint(
            transport="ws",
            url=ws_url,
            host=config.ws_bind_host,
            port=config.ws_port,
        )

    @property
    def scope_snapshot(self) -> ProcessScopeSnapshot | None:
        handle = self._scope_handle
        if handle is None:
            return None
        return handle.snapshot

    def _backend_birth_time(self) -> float | None:
        snapshot = self.scope_snapshot
        if snapshot is None:
            return None
        return snapshot.root_created_at_epoch

    async def start(
        self,
        config: ConnectionConfig,
        spec: ResolvedLaunchSpec,
    ) -> None:
        if self._state not in {"created", "stopped", "failed"}:
            raise RuntimeError(f"Cannot start CodexConnection from state '{self._state}'")

        validate_prompt_size(config)

        self._transition("starting")
        self._spawn_id = config.launch.spawn_id
        self._startup_emitter = StartupPhaseEmitter(
            str(config.launch.spawn_id),
            harness_id=config.harness_id.value,
            model=spec.model,
            agent=None,
        )
        self._tracer = config.debug_tracer
        self._config = config
        self._launch_spec = spec
        self._next_request_id = 1
        self._pending_requests = {}
        self._hitl_requests = {}
        self._event_queue = asyncio.Queue()
        self._event_stream_ended = False
        self._current_turn_id = None
        self._thread_id = None
        self._liveness.reset()
        self._cancel_requested = False

        host = config.ws_bind_host
        port = config.ws_port if config.ws_port > 0 else _reserve_port(host)
        ws_url = f"ws://{host}:{port}"

        env = dict(config.child_env)
        self._codex_home = resolve_codex_home(env)
        effective_cwd = self._effective_project_root()
        launch = config.launch
        self._stderr_log_path = launch.stderr_log
        self._stderr_handle = self._stderr_log_path.open("ab")
        self._stderr_read_offset = self._stderr_handle.tell()

        try:
            appserver_command = project_managed_primary_backend_command(
                self.harness_id,
                spec,
                host=host,
                port=port,
            )
            self._emit_startup_phase(StartupPhase.LAUNCHING_SUBPROCESS)
            handle = await launch_managed_backend(
                ManagedBackendConfig(
                    launch=launch,
                    harness_id=self.harness_id,
                    command=tuple(appserver_command),
                    cwd=effective_cwd,
                    env=env,
                    grace_seconds=_STOP_WAIT_TIMEOUT_SECONDS,
                ),
                stderr=self._stderr_handle,
            )
            self._process = handle.process
            self._scope_handle = handle.scope_handle

            self._emit_startup_phase(StartupPhase.WAITING_FOR_CONNECTION)
            self._ws = await self._connect_with_retry(
                ws_url,
                timeout_seconds=self._connect_timeout(),
            )
            self._backend_exit_task = asyncio.create_task(self._watch_backend_exit())
            self._reader_task = asyncio.create_task(self._read_messages_loop())

            await self._request(
                "initialize",
                {
                    "capabilities": {"experimentalApi": True},
                    "clientInfo": {
                        "name": "meridian",
                        "version": __version__,
                    },
                },
                timeout_seconds=self._connect_timeout(),
            )
            await self._notify("initialized")
            await self._require_tool_hook(spec, effective_cwd)

            if self._is_fresh_session(spec):
                self._emit_startup_phase(StartupPhase.INITIALIZING_SESSION)
            else:
                self._emit_startup_phase(StartupPhase.INITIALIZING_SESSION)
            thread_result = await self._bootstrap_thread(spec)
            self._thread_id = _extract_thread_id(thread_result)

            resume_instructions = (
                spec.codex_runtime.resume_append_instructions
                if spec.codex_runtime is not None
                else None
            )
            if not self._is_fresh_session(spec) and resume_instructions:
                await self._inject_resume_append_instructions(resume_instructions)

            if not self._primary_observer_mode:
                await self._request(
                    "turn/start",
                    {
                        "threadId": self._require_thread_id("turn/start"),
                        "input": _build_text_user_input(config.prompt),
                    },
                )
            elif self._is_fresh_session(spec):
                # Fresh primary sessions need a bootstrap turn to materialize the
                # Codex rollout before the TUI can attach. Without this, Codex
                # cannot resume a fresh thread because no rollout file exists.
                self._emit_startup_phase(StartupPhase.INITIALIZING_SESSION)
                await self._send_bootstrap_turn_and_wait(agent_name=spec.agent_name)

            self._transition("connected")
            self._liveness.mark_activity()
            self._emit_startup_phase(StartupPhase.HARNESS_READY)
        except BaseException:
            self._emit_startup_phase(StartupPhase.HARNESS_FAILED)
            self._transition("failed")
            await reap_on_ownership_transfer_failure(self._cleanup_start_failure)
            raise

    async def _inject_resume_append_instructions(self, text: str) -> None:
        """Deliver changed per-model instructions into a resumed or forked Codex thread.

        Codex's ``thread/resume`` and ``thread/fork`` do not replay updated
        ``developerInstructions`` into an already-started rollout until the next compaction.
        ``thread/inject_items`` appends one developer message so the next turn sees the new
        model's instructions immediately. Failure warns and continues without marking them
        delivered.
        """

        try:
            await self._request(
                "thread/inject_items",
                {
                    "threadId": self._require_thread_id("thread/inject_items"),
                    "items": [
                        {
                            "type": "message",
                            "role": "developer",
                            "content": [{"type": "input_text", "text": text}],
                        }
                    ],
                },
                timeout_seconds=self._connect_timeout(),
            )
        except Exception as exc:
            self._append_instructions_delivered = False
            warning = (
                "Could not deliver per-model instructions to Codex via thread/inject_items "
                f"({exc}); continuing without them."
            )
            self._startup_warnings.append(warning)
            logger.warning(
                "Codex thread/inject_items failed; continuing without per-model instructions "
                "(spawn_id=%s, error=%s).",
                self._spawn_id,
                exc,
            )

    async def _require_tool_hook(self, spec: ResolvedLaunchSpec, cwd: Path) -> None:
        """Refuse the launch unless Codex lists the shell-rule hook as trusted and enabled.

        Codex skips an untrusted hook without a word and fails open on every hook failure, so
        a launch whose profile needs the hook must not start a thread without it. A Codex
        with no ``hooks/list`` answers with a JSON-RPC error and is refused the same way.
        """

        if compile_codex_permissions(spec)[0].tool_hook is None:
            return
        try:
            listing = await self._request(
                "hooks/list",
                {"cwds": [str(cwd)]},
                timeout_seconds=self._connect_timeout(),
            )
        except _CodexRpcError as exc:
            raise RuntimeError(
                "This profile's shell rules need Codex's hooks/list to confirm the "
                f"enforcing hook, and this Codex does not answer it ({exc}). Upgrade Codex."
            ) from exc
        problem = check_hooks_list(listing)
        if problem is not None:
            raise RuntimeError(
                f"The shell-rule hook is not running, so the launch is refused: {problem}"
            )

    async def _cleanup_start_failure(self) -> None:
        async with self._stop_lock:
            await self._cleanup_resources(mark_stopped=False)

    async def start_observer(
        self,
        config: ConnectionConfig,
        spec: ResolvedLaunchSpec,
    ) -> None:

        self._primary_observer_mode = True
        await self.start(config, spec)

    def configure_primary_runtime_requests(
        self,
        *,
        policy: PrimaryRuntimeRequestPolicy,
        event_sink: Callable[[RawHarnessEvent], Awaitable[None]] | None = None,
        request_handler: ServerRequestHandler | None = None,
    ) -> None:
        if policy in (
            PrimaryRuntimeRequestPolicy.NONE,
            PrimaryRuntimeRequestPolicy.AUTO_ACCEPT,
        ):
            self._request_handler = AutoAcceptHandler()
            return
        if policy is PrimaryRuntimeRequestPolicy.SURFACE_EVENTS:
            if request_handler is not None:
                self._request_handler = request_handler
                return
            if event_sink is None:
                raise ValueError("Codex primary runtime event surfacing requires an event sink")
            self._request_handler = InteractiveHandler(event_sink)
            return
        raise ValueError(f"Unsupported Codex primary runtime request policy: {policy}")

    async def inject_runtime_event(self, event: RawHarnessEvent) -> None:
        await self._event_queue.put(event)

    async def stop(
        self,
        *,
        reason: str | None = None,
        progress: StopProgressCallback | None = None,
    ) -> StopResult:
        _ = reason, progress
        async with self._stop_lock:
            return await self._stop_unlocked()

    async def _stop_unlocked(self) -> StopResult:
        if self._state in {"stopped"}:
            return StopResult()
        self._primary_observer_mode = False

        if self._state != "failed":
            self._transition("stopping")

        await self._cleanup_resources(mark_stopped=self._state != "failed")
        return StopResult()

    @property
    def resident_backend(self) -> ResidentBackendControl:
        return self._liveness

    def health(self) -> bool:
        return not self._resident_backend_dead() and self._liveness.healthy

    def backend_dead(self) -> bool:
        # A silent but living process is stalled, which `health` counts and this does not.
        return (
            self._resident_backend_dead()
            or self._liveness.classify_close_stream() is LivenessDecision.BACKEND_DEAD
        )

    async def send_user_message(self, text: str) -> DeliveryKind:
        """Steer the running turn, else start one; a steer racing a turn end starts one.

        Only a JSON-RPC error (the server refused, nothing delivered) falls back, and a
        refused ``turn/start`` is ``DeliveryRefused``; a timeout or transport failure
        after the write propagates, never a second send.
        """
        self._require_connected("send_user_message")
        if self._tui_left_thread:
            raise DeliveryRefused(TUI_MOVED_MESSAGE)
        if self._ws is None or not _ws_is_open(self._ws):
            # A send on a closed websocket writes nothing.
            raise TransportDead("Codex websocket is closed")
        thread_id = self._require_thread_id("send_user_message")
        if self._current_turn_id:
            try:
                await self._request(
                    "turn/steer",
                    {
                        "threadId": thread_id,
                        "input": _build_text_user_input(text),
                        "expectedTurnId": self._current_turn_id,
                    },
                )
                return DeliveryKind.ACKNOWLEDGED
            except _CodexRpcError:
                # The turn ended as the steer went out (expectedTurnId no longer matches).
                # An idle thread starts a turn; app-server 0.166.0 joins a busy thread's turn.
                pass
        try:
            await self._request(
                "turn/start",
                {"threadId": thread_id, "input": _build_text_user_input(text)},
            )
        except _CodexRpcError as exc:
            raise DeliveryRefused(str(exc)) from exc
        return DeliveryKind.ACKNOWLEDGED

    async def send_cancel(self) -> None:
        if self._cancel_requested:
            return
        if self._state in {"stopping", "stopped", "failed"}:
            self._cancel_requested = True
            return
        self._require_connected("send_cancel")

        self._cancel_requested = True
        self._liveness.signal_request_in_flight("cancel")
        self._transition("stopping")
        await self._close_ws()

    async def events(self) -> AsyncIterator[RawHarnessEvent]:
        while True:
            event = await self._event_queue.get()
            if event is None:
                return
            yield event

    async def respond_request(
        self,
        request_id: str,
        decision: str,
        payload: dict[str, object] | None = None,
    ) -> None:
        jsonrpc_id = self._hitl_requests.get(request_id)
        if jsonrpc_id is None:
            raise ValueError(f"No pending Codex HITL request: {request_id}")
        result: dict[str, object] = {
            "decision": _CODEX_DECISION_BY_MERIDIAN.get(decision, decision)
        }
        if payload:
            result.update(payload)
        try:
            await self._send_jsonrpc_result(jsonrpc_id, result)
        except Exception:
            raise
        self._hitl_requests.pop(request_id, None)
        await self._notify_request_resolved(
            request_id,
            resolution={"decision": decision, **(payload or {})},
        )

    async def respond_user_input(
        self,
        request_id: str,
        answers: dict[str, object],
    ) -> None:
        jsonrpc_id = self._hitl_requests.get(request_id)
        if jsonrpc_id is None:
            raise ValueError(f"No pending Codex HITL request: {request_id}")
        try:
            await self._send_jsonrpc_result(jsonrpc_id, {"answers": answers})
        except Exception:
            raise
        self._hitl_requests.pop(request_id, None)
        await self._notify_request_resolved(
            request_id,
            resolution={"answers": answers},
        )

    async def _connect_with_retry(self, ws_url: str, timeout_seconds: float) -> Any:
        loop = asyncio.get_running_loop()
        deadline = loop.time() + timeout_seconds
        last_error: Exception | None = None

        while loop.time() < deadline:
            if self._process is not None and self._process.returncode is not None:
                raise self._startup_exit_exception()

            try:
                return await websockets.connect(ws_url, max_size=MAX_HARNESS_MESSAGE_BYTES)
            except Exception as exc:
                last_error = exc
                await asyncio.sleep(0.1)

        raise TimeoutError(f"Timed out connecting to Codex websocket at {ws_url}") from last_error

    async def _request(
        self,
        method: str,
        params: dict[str, object] | None = None,
        *,
        timeout_seconds: float | None = None,
    ) -> dict[str, object]:
        request_id = self._next_request_id
        self._next_request_id += 1

        ws = self._ws
        if ws is None:
            raise not_ready(self._state, "Codex websocket is not connected")

        payload: dict[str, object] = {
            "jsonrpc": "2.0",
            "id": request_id,
            "method": method,
        }
        if params is not None:
            payload["params"] = params

        loop = asyncio.get_running_loop()
        response_future: asyncio.Future[dict[str, object]] = loop.create_future()
        self._pending_requests[request_id] = response_future
        request_key = f"rpc:{request_id}"

        trace_wire_send(
            self._tracer,
            "ws_send_request",
            json.dumps(payload),
            method=method,
            request_id=request_id,
        )
        self._liveness.signal_request_in_flight(request_key)
        try:
            await self._send_json(payload)
            response = await asyncio.wait_for(
                response_future,
                timeout=timeout_seconds or _DEFAULT_REQUEST_TIMEOUT_SECONDS,
            )
        finally:
            self._liveness.signal_request_resolved(request_key)
            self._pending_requests.pop(request_id, None)

        error_obj = response.get("error")
        if isinstance(error_obj, dict):
            error_payload = cast("dict[str, object]", error_obj)
            code = error_payload.get("code")
            message = error_payload.get("message")
            raise _CodexRpcError(
                f"Codex JSON-RPC error for {method}: code={code} message={message}"
            )

        result_obj = response.get("result")
        result = cast("dict[str, object]", result_obj) if isinstance(result_obj, dict) else {}
        self._update_turn_state(method=method, payload=result)
        return result

    async def _notify(self, method: str, params: dict[str, object] | None = None) -> None:
        ws = self._ws
        if ws is None:
            raise RuntimeError("Codex websocket is not connected")

        payload: dict[str, object] = {
            "jsonrpc": "2.0",
            "method": method,
        }
        if params is not None:
            payload["params"] = params
        trace_wire_send(self._tracer, "ws_send_notify", json.dumps(payload), method=method)
        await self._send_json(payload)

    async def _read_messages_loop(self) -> None:
        ws = self._ws
        if ws is None:
            return

        try:
            while True:
                try:
                    # Not ``async for``: the liveness wait cancels a pending read, and
                    # cancelling the iterator's async generator ends it for good.
                    # ``recv`` is cancellation-safe, so a quiet observer keeps reading.
                    raw_message = await self._liveness.wait_for_activity(ws.recv())
                except EventStreamLivenessTimeout:
                    if (
                        self._primary_observer_mode
                        and self._liveness.evaluate() is not LivenessDecision.BACKEND_DEAD
                    ):
                        # An idle primary is quiet, not failed, and this connection is
                        # the route a sender needs: only a dead backend ends it.
                        self._liveness.mark_activity()
                        continue
                    message = (
                        "Codex event stream liveness timeout after "
                        f"{self._LIVENESS_TIMEOUT_SECONDS:.1f}s without events"
                    )
                    logger.warning(message)
                    await self._emit_connection_closed_once({"message": message})
                    return
                except Exception as exc:
                    if _is_clean_websocket_close(exc):
                        return
                    raise
                self._liveness.mark_activity()
                raw_text = _coerce_text(raw_message)
                if self._tracer is not None:
                    self._tracer.emit(
                        "wire",
                        "ws_recv",
                        direction="inbound",
                        data={"raw_text": raw_text, "bytes": len(raw_text.encode("utf-8"))},
                    )
                parsed = _parse_jsonrpc(raw_text)
                if parsed is None:
                    trace_parse_error(self._tracer, "codex", raw_text, error="malformed_json_rpc")
                    continue

                method = parsed.get("method")
                if "id" in parsed and isinstance(method, str):
                    await self._handle_server_request(parsed)
                    continue

                if "id" in parsed:
                    response_id = _coerce_int(parsed.get("id"))
                    if response_id is None:
                        continue
                    if self._tracer is not None:
                        self._tracer.emit(
                            "wire",
                            "ws_recv_response",
                            direction="inbound",
                            data={"request_id": response_id, "has_error": "error" in parsed},
                        )
                    future = self._pending_requests.get(response_id)
                    if future is not None and not future.done():
                        future.set_result(parsed)
                    continue

                if not isinstance(method, str):
                    continue

                if self._tracer is not None:
                    self._tracer.emit(
                        "wire",
                        "ws_recv_notification",
                        direction="inbound",
                        data={"method": method},
                    )

                params_obj = parsed.get("params")
                payload = (
                    cast("dict[str, object]", params_obj) if isinstance(params_obj, dict) else {}
                )
                await self._handle_notification(
                    method=method,
                    payload=payload,
                    raw_text=raw_text,
                )
        except Exception as exc:
            if self._state in {"starting", "connected"}:
                await self._emit_connection_closed_once(
                    await self._connection_closed_payload(
                        str(exc),
                        wait_for_process=True,
                    )
                )
        finally:
            self._fail_pending_requests(RuntimeError("Codex websocket closed"))
            await self._clear_stale_hitl_requests(reason="websocket_closed")
            if not self._event_stream_ended:
                payload = await self._connection_closed_payload(
                    "Codex websocket closed",
                    wait_for_process=True,
                )
                await self._emit_connection_closed_once(
                    payload if "backend_exit_code" in payload else None
                )

    async def _watch_backend_exit(self) -> None:
        process = self._process
        if process is None:
            return
        try:
            return_code = await process.wait()
            if self._state not in {"starting", "connected"}:
                return
            await self._emit_connection_closed_once(self._backend_exit_payload(return_code))
        except asyncio.CancelledError:
            raise
        except Exception:
            logger.warning("Codex backend-exit watcher failed", exc_info=True)

    async def _connection_closed_payload(
        self,
        message: str,
        *,
        wait_for_process: bool,
    ) -> dict[str, object]:
        process = self._process
        if wait_for_process and process is not None and process.returncode is None:
            with contextlib.suppress(TimeoutError, Exception):
                await asyncio.wait_for(
                    asyncio.shield(process.wait()),
                    timeout=_PROCESS_EXIT_DIAGNOSTIC_WAIT_SECONDS,
                )
        return_code = process.returncode if process is not None else None
        if return_code is None:
            return {"message": message}
        return self._backend_exit_payload(return_code)

    def _backend_exit_payload(self, return_code: int) -> dict[str, object]:
        stderr_excerpt = self._read_stderr_excerpt()
        detail = f"Codex app-server exited with code {return_code}."
        if stderr_excerpt:
            detail = f"{detail}\n\nCodex app-server stderr:\n{stderr_excerpt}"
        return {
            "message": detail,
            "backend_exit_code": return_code,
            "backend_stderr_excerpt": stderr_excerpt,
        }

    async def _emit_connection_closed_once(
        self,
        payload: dict[str, object] | None,
    ) -> None:
        """Emit at most one close event and terminate the event stream once.

        ``None`` is the clean/expected-shutdown path. Shutdown changes state
        before cleanup, so a racing watcher cannot report intentional process
        termination as backend death.
        """

        async with self._terminal_lock:
            if self._event_stream_ended:
                return
            if payload is not None and self._state in {"starting", "connected"}:
                self._emit_startup_phase(StartupPhase.HARNESS_FAILED)
                self._transition("failed")
                message = str(payload.get("message") or "Codex connection closed")
                self._fail_pending_requests(RuntimeError(message))
                await self._event_queue.put(
                    RawHarnessEvent(
                        event_type="meridian/error/connectionClosed",
                        payload=payload,
                        harness_id=self.harness_id.value,
                        raw_text=None,
                    )
                )
            await self._event_queue.put(None)
            self._event_stream_ended = True

    async def _cleanup_resources(self, *, mark_stopped: bool) -> None:
        try:
            if self._backend_exit_task is not None:
                self._backend_exit_task.cancel()
                try:
                    await self._backend_exit_task
                except asyncio.CancelledError:
                    pass
                except Exception:
                    logger.warning("Codex backend-exit watcher cleanup failed", exc_info=True)
                self._backend_exit_task = None

            await self._close_ws()

            if self._reader_task is not None:
                self._reader_task.cancel()
                try:
                    await self._reader_task
                except asyncio.CancelledError:
                    pass
                except Exception:
                    logger.warning("Codex websocket reader cleanup failed", exc_info=True)
                self._reader_task = None

            scope_handle = self._scope_handle
            self._scope_handle = None
            process = self._process
            self._process = None

            if scope_handle is not None and process is not None and process.returncode is None:
                try:
                    await scope_handle.terminate(
                        grace_seconds=_STOP_WAIT_TIMEOUT_SECONDS,
                        reason="stop_called",
                    )
                except Exception:
                    logger.warning("Codex process-scope cleanup failed", exc_info=True)
            elif process is not None and process.returncode is None:
                # Legacy fallback when scope registration did not complete.
                try:
                    process.terminate()
                    try:
                        await asyncio.wait_for(
                            process.wait(),
                            timeout=_STOP_WAIT_TIMEOUT_SECONDS,
                        )
                    except TimeoutError:
                        process.kill()
                        await process.wait()
                except Exception:
                    logger.warning("Codex subprocess cleanup failed", exc_info=True)

            try:
                self._fail_pending_requests(RuntimeError("Codex connection stopped"))
            except Exception:
                logger.warning("Codex pending-request cleanup failed", exc_info=True)
            try:
                await self._clear_stale_hitl_requests(reason="connection_stopped")
            except Exception:
                logger.warning("Codex HITL request cleanup failed", exc_info=True)
            try:
                self._clear_turn_liveness_signals()
                self._liveness.signal_request_resolved("cancel")
            except Exception:
                logger.warning("Codex liveness cleanup failed", exc_info=True)

            self._thread_id = None
            self._cancel_requested = False
            self._launch_spec = None
            self._codex_home = None
            self._startup_emitter = None
            self._close_log_handles()
        except Exception:
            # Last-resort containment for cleanup state added in the future.
            # Known teardown operations above are isolated individually so one
            # failure does not skip the remaining cleanup steps.
            logger.warning("Codex resource cleanup failed", exc_info=True)
        finally:
            if mark_stopped:
                try:
                    self._transition("stopped")
                except Exception:
                    logger.warning("Codex final state normalization failed", exc_info=True)
                    self._state = "stopped"
                await self._emit_connection_closed_once(None)

    async def _close_ws(self) -> None:
        ws = self._ws
        if ws is None:
            return

        self._ws = None
        try:
            await ws.close()
        except Exception:
            logger.warning("Codex websocket close failed", exc_info=True)

    async def _send_json(self, payload: dict[str, object]) -> None:
        ws = self._ws
        if ws is None:
            raise RuntimeError("Codex websocket is not connected")
        async with self._send_lock:
            await ws.send(json.dumps(payload))

    async def _send_jsonrpc_result(self, request_id: object, result: dict[str, object]) -> None:
        payload = {
            "jsonrpc": "2.0",
            "id": request_id,
            "result": result,
        }
        trace_wire_send(
            self._tracer,
            "ws_send_result",
            json.dumps(payload),
            request_id=request_id,
        )
        await self._send_json(payload)

    async def _send_jsonrpc_error(
        self,
        request_id: object,
        *,
        code: int,
        message: str,
    ) -> None:
        payload = {
            "jsonrpc": "2.0",
            "id": request_id,
            "error": {
                "code": code,
                "message": message,
            },
        }
        trace_wire_send(
            self._tracer,
            "ws_send_error",
            json.dumps(payload),
            request_id=request_id,
            error_code=code,
        )
        await self._send_json(payload)

    async def _handle_server_request(self, message: dict[str, object]) -> None:
        request_id = message.get("id")
        method = message.get("method")
        params_obj = message.get("params")
        payload = cast("dict[str, object]", params_obj) if isinstance(params_obj, dict) else {}

        if not isinstance(method, str):
            return

        if self._tracer is not None:
            self._tracer.emit(
                "wire",
                "ws_recv_server_request",
                direction="inbound",
                data={"method": method},
            )

        if method.endswith("/requestApproval"):
            if await self._reject_confirm_mode_approval_request(request_id, method):
                return
            harness_request = HarnessRequest(
                request_id=str(request_id),
                request_type="approval",
                method=method,
                payload=payload,
                summary=_approval_summary(payload),
            )
            self._hitl_requests[harness_request.request_id] = request_id
            await self._request_handler.handle_request(self, harness_request)
            return

        if method == "item/tool/requestUserInput":
            harness_request = HarnessRequest(
                request_id=str(request_id),
                request_type="user_input",
                method=method,
                payload=payload,
            )
            self._hitl_requests[harness_request.request_id] = request_id
            await self._request_handler.handle_request(self, harness_request)
            return

        await self._event_queue.put(
            RawHarnessEvent(
                event_type="warning/unsupportedServerRequest",
                payload={"method": method, "params": payload},
                harness_id=self.harness_id.value,
                raw_text=None,
            )
        )
        await self._send_jsonrpc_error(
            request_id,
            code=-32601,
            message=f"Meridian codex_ws adapter does not support server request '{method}'",
        )

    async def _reject_confirm_mode_approval_request(
        self,
        request_id: object,
        method: str,
    ) -> bool:
        launch_spec = self._launch_spec
        if launch_spec is None or launch_spec.permission_policy.approval != "confirm":
            return False
        if not self._request_handler.no_runtime_hitl:
            return False

        logger.warning(
            "Rejecting Codex server approval request in confirm mode: %s",
            method,
        )
        await self._event_queue.put(
            RawHarnessEvent(
                event_type="warning/approvalRejected",
                payload={
                    "reason": "confirm_mode",
                    "method": method,
                },
                harness_id=self.harness_id.value,
                raw_text=None,
            )
        )
        await self._send_jsonrpc_error(
            request_id,
            code=-32000,
            message="Codex websocket approval requests are unsupported in confirm mode.",
        )
        return True

    async def _handle_notification(
        self,
        *,
        method: str,
        payload: dict[str, object],
        raw_text: str,
    ) -> None:
        if method == "serverRequest/resolved":
            await self._resolve_server_request(payload)
        elif method == "hook/completed":
            self._warn_hook_failure(payload)
        self._note_tui_thread(method=method, payload=payload)
        self._update_turn_state(method=method, payload=payload)
        await self._event_queue.put(
            RawHarnessEvent(
                event_type=method,
                payload=payload,
                harness_id=self.harness_id.value,
                raw_text=raw_text,
            )
        )

    def _warn_hook_failure(self, payload: dict[str, object]) -> None:
        """Say when Meridian's shell hook failed to decide, since Codex then lets the call run.

        A crash of the enforcer is a block, not a failure; this is the timeout, the one
        failure the hook command cannot turn into a block.
        """

        run = payload.get("run")
        if not isinstance(run, dict):
            return
        hook = cast("dict[str, object]", run)
        if hook.get("source") != "sessionFlags" or hook.get("status") != "failed":
            return
        logger.warning(
            "Codex shell-rule hook failed for spawn %s, so its shell call ran unchecked: %s",
            self._spawn_id,
            hook.get("entries"),
        )

    async def _resolve_server_request(self, payload: dict[str, object]) -> None:
        resolved_request_id = _extract_server_request_id(payload)
        if resolved_request_id is None:
            return
        if self._hitl_requests.pop(resolved_request_id, None) is None:
            return
        await self._notify_request_resolved(
            resolved_request_id,
            resolution={"source": "serverRequest/resolved"},
        )

    async def _clear_stale_hitl_requests(self, *, reason: str) -> None:
        pending_count = len(self._hitl_requests)
        if pending_count == 0:
            return
        stale_ids = list(self._hitl_requests.keys())
        logger.debug(
            "Dropping %d stale Codex HITL request(s) during %s",
            pending_count,
            reason,
        )
        self._hitl_requests = {}
        await self._notify_requests_cancelled(stale_ids, reason=reason)

    async def _notify_request_resolved(
        self,
        request_id: str,
        *,
        resolution: dict[str, object] | None = None,
    ) -> None:
        callback = getattr(self._request_handler, "on_request_resolved", None)
        if callback is None:
            return
        try:
            await cast(
                "Callable[..., Awaitable[None]]",
                callback,
            )(request_id, resolution=resolution)
        except Exception:
            logger.warning(
                "Codex request handler failed to persist resolved state for request %s",
                request_id,
                exc_info=True,
            )

    async def _notify_requests_cancelled(self, request_ids: list[str], *, reason: str) -> None:
        if not request_ids:
            return
        callback = getattr(self._request_handler, "on_requests_cancelled", None)
        if callback is None:
            return
        try:
            await cast("Callable[..., Awaitable[None]]", callback)(request_ids, reason=reason)
        except Exception:
            logger.warning(
                "Codex request handler failed to persist cancelled request state",
                exc_info=True,
            )

    def _fail_pending_requests(self, error: Exception) -> None:
        for request_id in list(self._pending_requests.keys()):
            future = self._pending_requests.pop(request_id)
            if not future.done():
                future.set_exception(error)

    def _close_log_handles(self) -> None:
        stderr_handle = self._stderr_handle
        self._stderr_handle = None
        self._stderr_log_path = None
        self._stderr_read_offset = 0
        if stderr_handle is not None:
            try:
                stderr_handle.close()
            except Exception:
                logger.warning("Codex stderr log cleanup failed", exc_info=True)

    def _startup_exit_exception(self) -> Exception:
        process = self._process
        exit_code = process.returncode if process is not None else None
        stderr_excerpt = self._read_stderr_excerpt()
        if _looks_like_address_in_use(stderr_excerpt):
            return PortBindError(
                "Codex app-server failed to bind websocket port "
                f"(exit={exit_code}): {stderr_excerpt or '<no stderr>'}"
            )
        if stderr_excerpt:
            return RuntimeError(
                "Codex app-server exited before websocket connect "
                f"(exit={exit_code}): {stderr_excerpt}"
            )
        return RuntimeError(f"Codex app-server exited before websocket connect (exit={exit_code})")

    def _read_stderr_excerpt(self) -> str:
        stderr_handle = self._stderr_handle
        if stderr_handle is not None:
            with contextlib.suppress(OSError, ValueError):
                stderr_handle.flush()

        path = self._stderr_log_path
        if path is None:
            return ""

        try:
            with path.open("rb") as handle:
                handle.seek(0, os.SEEK_END)
                end_offset = handle.tell()
                start_offset = min(self._stderr_read_offset, end_offset)
                read_offset = max(start_offset, end_offset - _STDERR_EXCERPT_MAX_BYTES)
                handle.seek(read_offset, os.SEEK_SET)
                data = handle.read(max(0, end_offset - read_offset))
        except OSError:
            return ""
        return data.decode("utf-8", errors="replace").strip()

    def _resident_backend_dead(self) -> bool:
        process_running = self._process is not None and self._process.returncode is None
        ws_open = self._ws is not None and _ws_is_open(self._ws)
        return self._state != "connected" or not process_running or not ws_open

    def _transition(self, next_state: ConnectionState) -> None:
        if next_state == self._state:
            return
        allowed = self._ALLOWED_TRANSITIONS.get(self._state, set())
        if next_state not in allowed:
            raise RuntimeError(
                f"Invalid CodexConnection transition: {self._state!r} -> {next_state!r}"
            )
        trace_state_change(self._tracer, "codex", self._state, next_state)
        self._state = next_state

    def _require_connected(self, operation: str) -> None:
        if self._state != "connected":
            raise not_ready(
                self._state,
                f"Codex connection is not connected; cannot {operation} from state '{self._state}'",
            )

    def _require_thread_id(self, operation: str) -> str:
        thread_id = self._thread_id
        if thread_id is None:
            raise DeliveryRefused(f"Codex thread ID is unavailable; cannot {operation}")
        return thread_id

    def _connect_timeout(self) -> float:
        timeout_seconds = self._config.timeout_seconds if self._config is not None else None
        if timeout_seconds is not None and timeout_seconds > 0:
            return timeout_seconds
        return _DEFAULT_CONNECT_TIMEOUT_SECONDS

    def _emit_startup_phase(self, phase: StartupPhase) -> None:
        emitter = self._startup_emitter
        if emitter is None:
            return
        emitter.emit(phase)

    def _is_fresh_session(self, spec: ResolvedLaunchSpec) -> bool:
        return not (spec.continue_session_id or "").strip()

    def _effective_project_root(self) -> Path:

        config = self._config
        if config is None:
            raise RuntimeError("Codex connection config is unavailable")
        return config.control_root

    async def _send_bootstrap_turn_and_wait(self, *, agent_name: str | None) -> None:
        """Send a bootstrap turn and wait for the rollout to become attachable.

        This materializes the Codex rollout file so the TUI can later attach
        to this thread. The bootstrap prompt is deterministic and minimal.

        The load-bearing requirement is "thread is attachable", not "bootstrap
        response is semantically complete". We gate on rollout materialization
        because that is the earliest observed durable signal that
        ``codex resume --remote`` can attach. We intentionally do NOT wait for
        ``turn/completed`` — the model may begin real work (reading context,
        calling tools) and take arbitrarily long. The TUI handles in-progress
        turns fine.
        """
        thread_id = self._require_thread_id("bootstrap_turn")
        prompt = bootstrap_turn_prompt(agent_name)
        await self._request(
            "turn/start",
            {
                "threadId": thread_id,
                "input": _build_text_user_input(prompt),
            },
        )
        await self._wait_for_rollout_materialization()

    async def _wait_for_rollout_materialization(self, timeout_seconds: float = 120.0) -> None:
        """Block until Codex has created an attachable rollout for the thread.

        The attach-safe filesystem signal is a rollout file whose session_meta
        exists and whose cwd matches this project.
        """
        config = self._config
        codex_home = self._codex_home
        thread_id = self._require_thread_id("rollout_materialization")
        if config is None or codex_home is None:
            raise RuntimeError("Codex connection config is unavailable for rollout wait")

        poll_interval = 0.1
        elapsed = 0.0
        while True:
            if (
                find_attachable_rollout_session_id(
                    codex_home=codex_home,
                    project_root=self._effective_project_root(),
                    session_id=thread_id,
                )
                == thread_id
            ):
                return

            if elapsed >= timeout_seconds:
                raise RuntimeError(
                    "Bootstrap turn timed out after "
                    f"{timeout_seconds}s waiting for Codex rollout materialization"
                )
            await asyncio.sleep(poll_interval)
            elapsed += poll_interval
            process_running = self._process is not None and self._process.returncode is None
            ws_open = self._ws is not None and _ws_is_open(self._ws)
            if not process_running or not ws_open:
                raise RuntimeError("Codex connection lost during bootstrap turn")

    async def _bootstrap_thread(self, spec: ResolvedLaunchSpec) -> dict[str, object]:
        method, payload = self._thread_bootstrap_request(spec)
        return await self._request(method, payload)

    def _thread_bootstrap_request(
        self,
        spec: ResolvedLaunchSpec,
    ) -> tuple[str, dict[str, object]]:
        config = self._config
        if config is None:
            raise RuntimeError("Codex connection config is unavailable for thread bootstrap")
        projected = project_managed_primary_bootstrap(
            self.harness_id,
            spec,
            project_root=self._effective_project_root(),
        )
        if not isinstance(projected, tuple):
            raise TypeError("Codex managed-primary bootstrap must be (method, payload)")
        projected_tuple = cast("tuple[object, ...]", projected)
        if len(projected_tuple) != 2:
            raise TypeError("Codex managed-primary bootstrap must be (method, payload)")
        method_obj, payload_obj = projected_tuple
        if not isinstance(method_obj, str) or not isinstance(payload_obj, dict):
            raise TypeError("Codex managed-primary bootstrap returned invalid types")
        return method_obj, cast("dict[str, object]", payload_obj)

    def _note_tui_thread(self, *, method: str, payload: dict[str, object]) -> None:
        """Latch ``_tui_left_thread`` when the TUI opens or resumes another thread.

        The app-server broadcasts lifecycle notifications for every thread to every
        client, but turn events only to the thread's own client, so the move shows
        only as these. ``/new`` and ``/fork`` announce a non-ephemeral, parentless
        ``thread/started``; ``/resume`` of a loaded or unloaded thread sends no
        ``thread/started``, only a status or goal event naming it. Helper threads
        (titles seen ephemeral, others judged by the same rule; subagents) are ephemeral or
        parented and are announced first.
        ``thread/closed`` and ``notLoaded`` are unloads, never a move.
        """
        if not self._primary_observer_mode or self._tui_left_thread:
            return
        thread_id = _extract_thread_id(payload)
        if thread_id is None or thread_id == self._thread_id:
            return
        if method == "thread/started":
            thread = cast("dict[str, object]", payload.get("thread") or {})
            if thread.get("ephemeral") or thread.get("parentThreadId"):
                # Recorded even before our own id is known: a helper started during
                # session init must not read as a move when its status arrives.
                self._helper_thread_ids.add(thread_id)
                return
        if self._thread_id is None:
            return
        if method == "thread/status/changed":
            status = payload.get("status")
            status_type = (
                cast("dict[str, object]", status).get("type") if isinstance(status, dict) else None
            )
            if status_type not in {"idle", "active"}:
                return
        elif method not in {"thread/started", "thread/goal/cleared"}:
            return
        if thread_id in self._helper_thread_ids:
            return
        self._tui_left_thread = True
        logger.warning(
            "Codex TUI left thread %s for %s (%s); messages are refused",
            self._thread_id,
            thread_id,
            method,
        )

    def _update_turn_state(self, *, method: str, payload: dict[str, object]) -> None:
        thread_id = _extract_thread_id(payload)
        if thread_id is not None and thread_id != self._thread_id:
            # The app-server announces its own helper threads (titles, memory) to every
            # client, and the TUI may open others: only this connection's thread counts.
            return

        turn_id = _extract_turn_id(payload)
        # A background terminal's delta carries the finished turn's id: only a start
        # makes a turn current.
        if turn_id is not None and (
            method in {"turn/start", "turn/started"} or turn_id == self._current_turn_id
        ):
            if self._current_turn_id is not None and self._current_turn_id != turn_id:
                self._liveness.signal_turn_ended(self._current_turn_id)
            self._current_turn_id = turn_id
            self._liveness.signal_turn_started(turn_id)
            self._liveness.signal_request_resolved("cancel")

    def observe_event_semantics(self, semantics: EventSemantics) -> None:
        if semantics.clears_signal:
            self._end_current_turn()
            self._liveness.signal_request_resolved("cancel")

    def _end_current_turn(self) -> None:
        if self._current_turn_id is not None:
            self._liveness.signal_turn_ended(self._current_turn_id)
        self._current_turn_id = None

    def _clear_turn_liveness_signals(self) -> None:
        self._end_current_turn()


def _reserve_port(host: str) -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind((host, 0))
        return int(sock.getsockname()[1])


def _looks_like_address_in_use(stderr_text: str) -> bool:
    normalized = stderr_text.lower()
    return any(marker in normalized for marker in _ADDRESS_IN_USE_MARKERS)


def _coerce_text(raw_message: object) -> str:
    if isinstance(raw_message, bytes):
        return raw_message.decode("utf-8", errors="replace")
    return str(raw_message)


def _build_text_user_input(text: str) -> list[dict[str, str]]:
    return [{"type": "text", "text": text}]


def _extract_thread_id(payload: dict[str, object]) -> str | None:
    thread_id = _extract_str(payload, "threadId")
    if thread_id is not None:
        return thread_id
    thread_obj = payload.get("thread")
    if isinstance(thread_obj, dict):
        return _extract_str(cast("dict[str, object]", thread_obj), "id")
    return None


def _extract_turn_id(payload: dict[str, object]) -> str | None:
    turn_id = _extract_str(payload, "turnId")
    if turn_id is not None:
        return turn_id
    turn_obj = payload.get("turn")
    if isinstance(turn_obj, dict):
        return _extract_str(cast("dict[str, object]", turn_obj), "id")
    return None


def _approval_summary(payload: dict[str, object]) -> str | None:
    """What an approval request asks to do: the command, else the reason Codex gave."""

    for key in ("command", "reason"):
        value = payload.get(key)
        if isinstance(value, str) and value.strip():
            return value.strip()
    return None


def _extract_server_request_id(payload: dict[str, object]) -> str | None:
    for key in ("request_id", "requestId", "id"):
        value = payload.get(key)
        if isinstance(value, str):
            stripped = value.strip()
            if stripped:
                return stripped
        if isinstance(value, int):
            return str(value)

    request_obj = payload.get("request")
    if isinstance(request_obj, dict):
        nested_id = _extract_server_request_id(cast("dict[str, object]", request_obj))
        if nested_id is not None:
            return nested_id

    return None


def _parse_jsonrpc(raw_text: str) -> dict[str, object] | None:
    try:
        parsed_obj = json.loads(raw_text)
    except json.JSONDecodeError:
        return None
    if not isinstance(parsed_obj, dict):
        return None
    return cast("dict[str, object]", parsed_obj)


def _coerce_int(value: object) -> int | None:
    if isinstance(value, int):
        return value
    if isinstance(value, str):
        stripped = value.strip()
        if stripped.isdigit():
            return int(stripped)
    return None


def _extract_str(payload: dict[str, object], key: str) -> str | None:
    value = payload.get(key)
    if isinstance(value, str):
        stripped = value.strip()
        if stripped:
            return stripped
    return None


__all__ = ["CodexConnection"]
