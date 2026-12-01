from __future__ import annotations

import asyncio
import json
import logging
import signal
from asyncio.subprocess import PIPE
from collections.abc import AsyncIterator
from typing import TYPE_CHECKING, Final, cast

if TYPE_CHECKING:
    from meridian.lib.observability.debug_tracer import DebugTracer

from meridian.lib.core.delivery import DeliveryKind, TransportDead
from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.agy.drain import AgyNativeTaskSource
from meridian.lib.harness.agy.state import native_store
from meridian.lib.harness.bundle import project_subprocess_spec
from meridian.lib.harness.connections.base import (
    ConnectionCapabilities,
    ConnectionConfig,
    ConnectionState,
    HarnessConnection,
    RawHarnessEvent,
    StopProgressCallback,
    StopResult,
    not_ready,
    reap_on_ownership_transfer_failure,
    validate_prompt_size,
)
from meridian.lib.harness.connections.managed_stdio import (
    ManagedStdioProcess,
    launch_managed_stdio,
)
from meridian.lib.harness.model_observation import observe_session_model
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.observability.trace_helpers import (
    trace_parse_error,
    trace_state_change,
    trace_wire_recv,
    trace_wire_send,
)
from meridian.lib.platform.process_scope.base import ProcessScopeSnapshot
from meridian.lib.state.native_identity import NativeKey
from meridian.lib.telemetry.lifecycle import StartupPhase, StartupPhaseEmitter
from meridian.lib.utils.json_shapes import json_object

logger = logging.getLogger(__name__)

BASE_COMMAND_AGY_STREAMING: Final[tuple[str, ...]] = (
    "agy",
    "-p",
    "",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
)

_PROCESS_KILL_GRACE_SECONDS: Final[float] = 10.0
_STDOUT_READLINE_LIMIT: Final[int] = 128 * 1024 * 1024  # 128 MiB
_HARNESS_NAME: Final[str] = HarnessId.AGY.value


class AgyConnection(HarnessConnection[ResolvedLaunchSpec]):
    """A runner-owned agy process; every stdin line receives one result, in order."""

    def native_task_source(self) -> AgyNativeTaskSource:
        return self._tasks

    _CAPABILITIES = ConnectionCapabilities(
        mid_turn_injection="queue",
        supports_steer=False,
        supports_cancel=True,
        runtime_model_switch=False,
        supported_startup_phases=frozenset(
            phase.value
            for phase in (
                StartupPhase.LAUNCHING_SUBPROCESS,
                StartupPhase.WAITING_FOR_CONNECTION,
                StartupPhase.SENDING_PROMPT,
                StartupPhase.HARNESS_READY,
            )
        ),
    )
    _ALLOWED_TRANSITIONS: Final[dict[ConnectionState, set[ConnectionState]]] = {
        "created": {"starting", "stopping", "stopped", "failed"},
        "starting": {"connected", "stopping", "stopped", "failed"},
        "connected": {"stopping", "failed"},
        "stopping": {"connected", "stopped", "failed"},
        "failed": {"stopped"},
        "stopped": set(),
    }

    def __init__(self) -> None:
        self._tasks = AgyNativeTaskSource()
        self._state: ConnectionState = "created"
        self._spawn_id: SpawnId = SpawnId("")
        self._session_id: str | None = None
        self._config: ConnectionConfig | None = None
        self._child: ManagedStdioProcess | None = None
        self._send_lock = asyncio.Lock()
        self._stop_lock = asyncio.Lock()
        self._protocol_validated = False
        self._event_stream_started = False
        self._tracer: DebugTracer | None = None
        self._cancel_requested = False
        self._startup_emitter: StartupPhaseEmitter | None = None

    @property
    def state(self) -> ConnectionState:
        return self._state

    @property
    def harness_id(self) -> HarnessId:
        return HarnessId.AGY

    @property
    def spawn_id(self) -> SpawnId:
        return self._spawn_id

    @property
    def capabilities(self) -> ConnectionCapabilities:
        return self._CAPABILITIES

    @property
    def session_id(self) -> str | None:
        return self._session_id

    @property
    def subprocess_pid(self) -> int | None:
        child = self._child
        return None if child is None else child.pid

    @property
    def scope_snapshot(self) -> ProcessScopeSnapshot | None:
        child = self._child
        return None if child is None else child.scope_snapshot

    async def start(self, config: ConnectionConfig, spec: ResolvedLaunchSpec) -> None:

        if self._state != "created":
            raise RuntimeError(f"Connection can only start from 'created', got '{self._state}'")

        validate_prompt_size(config)

        self._config = config
        self._spawn_id = config.launch.spawn_id
        self._tracer = config.debug_tracer
        self._startup_emitter = StartupPhaseEmitter(
            str(config.launch.spawn_id),
            harness_id=config.harness_id.value,
            model=spec.model,
            agent=spec.agent_name,
        )
        self._cancel_requested = False
        self._set_state("starting")

        try:
            self._emit_startup_phase(StartupPhase.LAUNCHING_SUBPROCESS)
            await self._start_subprocess(config, spec)
            self._emit_startup_phase(StartupPhase.WAITING_FOR_CONNECTION)
            self._emit_startup_phase(StartupPhase.SENDING_PROMPT)
            await self._send_user_turn(spec.user_turn_content or config.prompt)
            self._set_state("connected")
        except BaseException:
            self._mark_failed("Agy connection startup failed.")
            await reap_on_ownership_transfer_failure(self._cleanup_start_failure)
            raise

    async def _cleanup_start_failure(self) -> None:
        async with self._stop_lock:
            await self._cleanup_resources()

    async def stop(
        self,
        *,
        reason: str | None = None,
        progress: StopProgressCallback | None = None,
    ) -> StopResult:
        """Stop the subprocess. Safe to call multiple times."""
        _ = reason, progress

        async with self._stop_lock:
            if self._state == "stopped":
                return StopResult()

            if self._state not in {"stopping", "failed"}:
                self._set_state("stopping")

            await self._cleanup_resources()
            self._cancel_requested = False
            self._set_state("stopped")
            return StopResult()

    def health(self) -> bool:
        child = self._child
        process = None if child is None else child.process
        return self._state == "connected" and process is not None and process.returncode is None

    async def send_user_message(self, text: str) -> DeliveryKind:
        self._ensure_connected()
        await self._send_user_turn(text)
        # Agy replies to no stdin frame: the write finishing is all we know.
        return DeliveryKind.POSTED

    async def send_cancel(self) -> None:
        if self._cancel_requested:
            return
        if self._state in {"stopping", "stopped", "failed"}:
            self._cancel_requested = True
            return
        self._ensure_connected()
        self._set_state("stopping")
        try:
            await self._signal_process(signal.SIGINT)
        except Exception:
            self._set_state("connected")
            raise
        self._cancel_requested = True

    async def events(self) -> AsyncIterator[RawHarnessEvent]:

        child = self._child
        process = None if child is None else child.process
        if process is None:
            return
        stdout = process.stdout
        if stdout is None:
            return
        if self._event_stream_started:
            raise RuntimeError("events() iterator already consumed")
        self._event_stream_started = True

        while True:
            try:
                line_bytes = await stdout.readline()
            except Exception as exc:
                if self._state not in {"stopping", "stopped"}:
                    detail = f"Failed to read Agy stdout: {exc}"
                    self._mark_failed(detail)
                    yield self._error_event(detail)
                return

            if not line_bytes:
                return_code = process.returncode
                if return_code is None:
                    return_code = await process.wait()
                if (return_code != 0 or self._tasks.blockers) and self._state not in {
                    "stopping",
                    "stopped",
                }:
                    detail = f"Agy subprocess exited with code {return_code}."
                    stderr_excerpt = self._read_stderr_excerpt()
                    if stderr_excerpt:
                        detail = f"{detail}\n\nAgy subprocess stderr:\n{stderr_excerpt}"
                    self._mark_failed(detail)
                    yield self._error_event(detail)
                return

            raw_text = line_bytes.decode("utf-8", errors="replace").rstrip("\n")
            if not raw_text.strip():
                continue

            trace_wire_recv(self._tracer, "stdout_line", raw_text, bytes=len(line_bytes))
            parsed_events = self._parse_stdout_line(raw_text)
            if not self._protocol_validated:
                if not parsed_events:
                    detail = (
                        "Protocol mismatch: first Agy stdout line did not contain valid typed JSON."
                    )
                    self._mark_failed(detail)
                    yield self._error_event(detail, raw_text=raw_text)
                    return
                self._protocol_validated = True
                self._emit_startup_phase(StartupPhase.HARNESS_READY)

            for event in parsed_events:
                if event.event_type == "init":
                    session_id = event.payload.get("conversation_id")
                    if isinstance(session_id, str) and session_id.strip():
                        self._session_id = session_id.strip()
                        if (
                            self._config is not None
                            and self._config.session_id_observer is not None
                        ):
                            self._config.session_id_observer(self._session_id)
                    self._observe_model(event)
                if self._tracer is not None:
                    self._tracer.emit(
                        "wire",
                        "parsed_event",
                        direction="inbound",
                        data={"event_type": event.event_type},
                    )
                yield event

    def _observe_model(self, event: RawHarnessEvent) -> None:
        init = json_object(event.payload.get("init")) or {}
        model = init.get("model")
        session = event.payload.get("conversation_id")
        config = self._config
        if config is not None and isinstance(model, str) and isinstance(session, str) and session:
            observe_session_model(
                config.launch.runtime_root,
                NativeKey(self.harness_id.value, str(native_store()), session),
                project_root=str(config.control_root),
                observed_model_token=model,
            )

    def _ensure_connected(self) -> None:
        if self._state != "connected":
            raise not_ready(
                self._state,
                f"Agy connection is not ready (state={self._state}); expected 'connected'.",
            )

    def _set_state(self, next_state: ConnectionState) -> None:
        if next_state == self._state:
            return
        allowed = self._ALLOWED_TRANSITIONS[self._state]
        if next_state not in allowed:
            raise RuntimeError(
                f"Invalid connection state transition: {self._state} -> {next_state}"
            )
        trace_state_change(self._tracer, "agy", self._state, next_state)
        self._state = next_state

    def _mark_failed(self, reason: str) -> None:
        if self._state not in {"failed", "stopped"}:
            try:
                self._set_state("failed")
            except RuntimeError:
                logger.exception("Failed to transition Agy connection into failed state")
        logger.warning("Agy connection failed: %s", reason)

    async def _start_subprocess(self, config: ConnectionConfig, spec: ResolvedLaunchSpec) -> None:
        command = project_subprocess_spec(
            self.harness_id, spec, base_command=BASE_COMMAND_AGY_STREAMING
        )
        env = dict(config.child_env)
        self._child = await launch_managed_stdio(
            config=config,
            harness_id=self.harness_id,
            command=command,
            env=env,
            cwd=str(config.control_root),
            stdin=PIPE,
            stdout_limit=_STDOUT_READLINE_LIMIT,
            kill_grace_seconds=_PROCESS_KILL_GRACE_SECONDS,
            terminate_reason="agy_connection_stop",
        )

    async def _send_user_turn(self, text: str) -> None:
        await self._send_json({"event": "user", "message": {"role": "user", "content": text}})

    async def _send_json(self, payload: dict[str, object]) -> None:
        child = self._child
        process = None if child is None else child.process
        if process is None or process.stdin is None or process.returncode is not None:
            raise TransportDead("Agy subprocess stdin is not available.")

        wire = json.dumps(payload, separators=(",", ":")) + "\n"
        trace_wire_send(self._tracer, "stdin_write", wire, bytes=len(wire.encode("utf-8")))
        async with self._send_lock:
            try:
                self._tasks.sent()
                process.stdin.write(wire.encode("utf-8"))
                await process.stdin.drain()
            except (BrokenPipeError, ConnectionResetError) as exc:
                # The only reader is gone: the line was never read.
                raise TransportDead("Agy subprocess closed its stdin.") from exc

    async def _signal_process(self, sig: signal.Signals) -> None:
        child = self._child
        process = None if child is None else child.process
        if process is None or process.returncode is not None:
            return
        trace_wire_send(self._tracer, "signal_sent", "", signal=sig.name)
        process.send_signal(sig)

    async def _cleanup_resources(self) -> None:
        child = self._child
        if child is None:
            return
        if child.stdin is not None:
            child.stdin.close()
        await child.wait_for_exit(timeout=0.5)
        await child.terminate()
        child.close_stderr_handle()

    def _read_stderr_excerpt(self) -> str:
        child = self._child
        return "" if child is None else child.read_stderr_tail() or ""

    def _parse_stdout_line(self, line: str) -> list[RawHarnessEvent]:
        payload_text = line.strip()
        if not payload_text:
            return []
        try:
            payload_obj = json.loads(payload_text)
        except json.JSONDecodeError:
            logger.warning("Skipping malformed Agy stdout line: %s", payload_text)
            trace_parse_error(self._tracer, "agy", payload_text, error="malformed_json")
            return []
        if not isinstance(payload_obj, dict):
            logger.warning("Skipping non-object Agy stdout line: %s", payload_text)
            trace_parse_error(self._tracer, "agy", payload_text, error="non_object")
            return []

        payload = cast("dict[str, object]", payload_obj)
        event_type = payload.get("event")
        if not isinstance(event_type, str) or not event_type.strip():
            logger.warning(
                "Skipping Agy stdout line without string 'event': %s",
                payload_text,
            )
            trace_parse_error(self._tracer, "agy", payload_text, error="missing_type")
            return []

        return [
            RawHarnessEvent(
                event_type=event_type,
                payload=payload,
                harness_id=_HARNESS_NAME,
                raw_text=line,
            )
        ]

    def _error_event(self, message: str, raw_text: str | None = None) -> RawHarnessEvent:
        payload: dict[str, object] = {
            "type": "meridian/error/connectionClosed",
            "message": message,
        }
        return RawHarnessEvent(
            event_type="meridian/error/connectionClosed",
            payload=payload,
            harness_id=_HARNESS_NAME,
            raw_text=raw_text,
        )

    def _emit_startup_phase(self, phase: StartupPhase) -> None:
        emitter = self._startup_emitter
        if emitter is not None:
            emitter.emit(phase)


__all__ = ["AgyConnection"]
