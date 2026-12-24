"""Primary attach launcher for managed-backend primary sessions.

Orchestrates: backend connection (owner: connection class) + TUI subprocess + metadata sidecar.
"""

from __future__ import annotations

import asyncio
import os
import signal
import socket
import sys
from collections.abc import Callable
from contextlib import AsyncExitStack, suppress
from dataclasses import dataclass, field, replace
from pathlib import Path
from threading import Lock, Thread
from types import MappingProxyType
from typing import Any

import structlog

from meridian.lib.core.clock import Clock
from meridian.lib.core.delivery import MessageRoute
from meridian.lib.core.event_hooks import run_event_hooks
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.attempt_facts import AttemptFacts
from meridian.lib.harness.connections.base import (
    RUNTIME_REQUEST_CLOSED,
    RUNTIME_REQUEST_OPENED,
    ConnectionConfig,
    HarnessConnection,
    RawHarnessEvent,
)
from meridian.lib.harness.connections.errors import PortBindError
from meridian.lib.harness.extractors.base import AttemptFold
from meridian.lib.harness.idle_types import IdleSensorContext
from meridian.lib.harness.registry import get_process_ports
from meridian.lib.harness.semantics import normalize_event
from meridian.lib.idle import sidecar as idle_sidecar
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.launch.timing import launch_timeout
from meridian.lib.platform.launch_gate import ProcessIdentity
from meridian.lib.platform.process_scope.base import (
    ProcessScopeSnapshot,
    birth_time_unverified,
    process_birth_epoch,
    scope_from_identity,
)
from meridian.lib.platform.process_scope.dispatch import terminate_scope_sync
from meridian.lib.platform.signals import (
    STOP_SIGNALS,
    SignalCallbackReceiver,
    signal_coordinator,
    signal_to_exit_code,
)
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.primary_meta import ActivityState, PrimaryMetadata, write_primary_metadata
from meridian.lib.state.process_scope_projection import record_scope

from .native_launcher import native_sigint_shield
from .ports import TUI_TERMINATE_GRACE_SECONDS, LaunchedProcess, ProcessLauncher, RunningProcess
from .primary_control_socket import serving_route
from .terminal_ownership import tui_terminal_window

TuiCommandBuilder = Callable[[str], tuple[str, ...]]
MAX_PORT_RETRY_ATTEMPTS = 3
_TUI_LAUNCH_DRAIN_TIMEOUT_SECONDS = 1.0
_TUI_WAIT_CANCEL_TIMEOUT_SECONDS = 1.0

logger = structlog.get_logger(__name__)


def _start_process_wait(
    running_process: RunningProcess,
) -> asyncio.Future[LaunchedProcess]:
    """Run a synchronous process wait without joining it during loop shutdown."""

    loop = asyncio.get_running_loop()
    result_future: asyncio.Future[LaunchedProcess] = loop.create_future()

    def _publish_result(result: LaunchedProcess) -> None:
        if not result_future.done():
            result_future.set_result(result)

    def _publish_error(error: BaseException) -> None:
        if not result_future.done():
            result_future.set_exception(error)

    def _wait() -> None:
        try:
            result = running_process.wait()
        except BaseException as exc:
            with suppress(RuntimeError):
                loop.call_soon_threadsafe(_publish_error, exc)
            return
        with suppress(RuntimeError):
            loop.call_soon_threadsafe(_publish_result, result)

    Thread(
        target=_wait,
        name=f"meridian-primary-wait-{running_process.identity.pid}",
        daemon=True,
    ).start()
    return result_future


class PrimaryAttachError(Exception):
    """Managed backend startup failed; caller should fall back to black-box path."""


def _process_birth_epoch(pid: int) -> float | None:
    epoch = process_birth_epoch(pid)
    return None if birth_time_unverified(epoch) else epoch


@dataclass
class _LauncherMetadata:
    """Mutable working copy for launcher writes."""

    managed_backend: bool
    launcher_pid: int = field(default_factory=os.getpid)
    launcher_birth_epoch: float | None = field(
        default_factory=lambda: _process_birth_epoch(os.getpid())
    )
    backend_pid: int | None = None
    backend_birth_epoch: float | None = None
    tui_pid: int | None = None
    tui_birth_epoch: float | None = None
    backend_port: int | None = None
    activity: ActivityState = "starting"
    harness_session_id: str | None = None

    def to_primary_metadata(self) -> PrimaryMetadata:
        return PrimaryMetadata(
            managed_backend=self.managed_backend,
            launcher_pid=self.launcher_pid,
            launcher_birth_epoch=self.launcher_birth_epoch,
            backend_pid=self.backend_pid,
            backend_birth_epoch=self.backend_birth_epoch,
            tui_pid=self.tui_pid,
            tui_birth_epoch=self.tui_birth_epoch,
            backend_port=self.backend_port,
            activity=self.activity,
            harness_session_id=self.harness_session_id,
        )


@dataclass(frozen=True)
class PrimaryAttachOutcome:
    """Result of a primary attach launch."""

    exit_code: int
    session_id: str | None
    tui_pid: int | None
    cancelled: bool = False
    facts: AttemptFacts = field(default_factory=AttemptFacts)
    launcher_diagnostics_path: Path | None = None
    append_instructions_delivered: bool = True


class _StartupTelemetry:
    """Single-line startup progress output for managed primary attach."""

    def __init__(self) -> None:
        self._enabled = hasattr(sys.stderr, "isatty") and sys.stderr.isatty()
        self._last_message = ""

    def update(self, message: str) -> None:
        if not self._enabled:
            return
        padding = " " * max(0, len(self._last_message) - len(message))
        sys.stderr.write(f"\r{message}{padding}")
        sys.stderr.flush()
        self._last_message = message

    def clear(self) -> None:
        if not self._enabled or not self._last_message:
            return
        sys.stderr.write(f"\r{' ' * len(self._last_message)}\r")
        sys.stderr.flush()
        self._last_message = ""

    def fail(self) -> None:
        if not self._enabled or not self._last_message:
            return
        sys.stderr.write(f"\r{self._last_message} failed\n")
        sys.stderr.flush()
        self._last_message = ""


def _startup_phase_message(connection: HarnessConnection[Any]) -> str:
    harness_label = connection.harness_id.value.capitalize()
    if connection.harness_id is HarnessId.CODEX:
        return f"Starting {harness_label} app-server..."
    return f"Starting {harness_label} managed session..."


class PrimaryAttachLauncher:
    """Manages lifecycle: connection (owns backend) + TUI process + metadata."""

    def __init__(
        self,
        *,
        launch: LaunchPaths,
        connection: HarnessConnection[Any],
        tui_command_builder: TuiCommandBuilder,
        process_launcher: ProcessLauncher,
        durable: bool = True,
        on_running: Callable[[ProcessIdentity], None] | None = None,
        fold: AttemptFold | None = None,
        session_id_observer: Callable[[str], None] | None = None,
        clock: Clock | None = None,
    ) -> None:
        self._launch = launch
        self._clock = clock
        self._spawn_id = launch.spawn_id
        self._connection = connection
        self._tui_command_builder = tui_command_builder
        self._process_launcher = process_launcher
        self._durable = durable
        self._on_running = on_running
        self._process_ports = get_process_ports(connection.harness_id)
        self._fold = fold or self._process_ports.extractor.create_fold()
        self._event_hooks: tuple[Callable[[RawHarnessEvent], None], ...] = (self._fold,)
        if durable:
            self._event_hooks += self._process_ports.event_sinks(launch)
        self._facts = self._fold.facts
        self._session_id_observer = session_id_observer
        self._metadata = _LauncherMetadata(managed_backend=True)
        self._metadata_lock = Lock()
        # The turn state the stream last reported, and the runtime requests (approvals,
        # questions) open on it. While any is open the harness waits on the person.
        self._stream_activity: ActivityState = "idle"
        self._open_requests: set[str] = set()
        self._event_consumer_task: asyncio.Task[None] | None = None
        self._idle_task: asyncio.Task[None] | None = None
        self._idle_error_reporter: idle_sidecar.SensorErrorReporter | None = None
        self._tui_scope_snapshot: ProcessScopeSnapshot | None = None
        self._running_process: RunningProcess | None = None
        self._received_signal: signal.Signals | None = None

    def _request_signal_cancel(self, signum: signal.Signals) -> None:
        """Handle a stop signal: stop the TUI wait so ``run`` can finalize."""

        if self._received_signal is None:
            self._received_signal = signum
        running = self._running_process
        if running is not None:
            running.cancel_wait()

    def _start_idle_sensor(
        self,
        *,
        session_id: str,
        env: dict[str, str],
        launch_task: asyncio.Future[LaunchedProcess],
    ) -> None:
        sensor_factory = self._process_ports.primary_idle_sensor
        if sensor_factory is None:
            return

        ctx = IdleSensorContext(
            connection=self._connection,
            harness_id=self._connection.harness_id,
            harness_session_id=session_id,
            env=MappingProxyType(dict(env)),
            tui_alive=lambda: not launch_task.done(),
            launch=self._launch,
        )
        error_reporter = idle_sidecar.SensorErrorReporter(ctx)
        try:
            sensor = sensor_factory(ctx)
        except BaseException as exc:
            error_reporter.record(phase="create", error=exc)
            error_reporter.close()
            return
        if sensor is None:
            error_reporter.close()
            return
        self._idle_error_reporter = error_reporter

        def _on_raw_event(event: RawHarnessEvent) -> None:
            try:
                sensor.on_raw_event(event)
            except BaseException as exc:
                error_reporter.record(phase="raw_event", error=exc)

        self._event_hooks += (_on_raw_event,)
        self._idle_task = asyncio.create_task(
            idle_sidecar.run(
                sensor,
                ctx,
                error_reporter=error_reporter,
                detect_ttl=self._process_ports.detect_ttl,
                format_idle_prompt=self._process_ports.format_idle_prompt,
            )
        )

    async def _stop_idle_task(self) -> None:
        """Stop the sensor before tearing down resources it may still use."""

        idle_task = self._idle_task
        error_reporter = self._idle_error_reporter
        self._idle_task = None
        self._idle_error_reporter = None
        if idle_task is None:
            if error_reporter is not None:
                error_reporter.close()
            return
        idle_task.cancel()
        try:
            with suppress(asyncio.CancelledError, Exception):
                await idle_task
        finally:
            if error_reporter is not None:
                error_reporter.close()

    async def run(
        self,
        config: ConnectionConfig,
        spec: ResolvedLaunchSpec,
        cwd: Path,
        env: dict[str, str],
        on_running: Callable[[ProcessIdentity], None] | None = None,
    ) -> PrimaryAttachOutcome:

        if not self._durable:
            self._launch.dir.mkdir(parents=True, exist_ok=True)
        self._received_signal = None
        cancel_receiver = SignalCallbackReceiver(
            target_signals=STOP_SIGNALS,
            callback=self._request_signal_cancel,
            escalate_on_repeat=True,
        )
        signal_coordinator().register_receiver(cancel_receiver)
        connection_started = False
        session_id: str | None = None
        running_process: RunningProcess | None = None
        launch_task: asyncio.Future[LaunchedProcess] | None = None
        tui_lifecycle_finished = False
        telemetry = _StartupTelemetry()
        route_stack = AsyncExitStack()

        try:
            telemetry.update(_startup_phase_message(self._connection))

            config = await self._start_primary_observer_connection_with_retry(
                config=config,
                spec=spec,
            )
            connection_started = True
            session_id = self._connection.session_id
            startup_warnings: tuple[str, ...] = getattr(self._connection, "startup_warnings", ())
            append_delivered: bool = getattr(
                self._connection, "append_instructions_delivered", True
            )
            if startup_warnings:
                telemetry.clear()
                for warning in startup_warnings:
                    sys.stderr.write(f"warning: {warning}\n")
                sys.stderr.flush()
            if not append_delivered and self._durable:
                from meridian.lib.state import spawn_store

                record = spawn_store.get_spawn(self._launch.runtime_root, self._launch.spawn_id)
                snapshot = (
                    spawn_store.get_spawn_launch_policy_snapshot(self._launch.runtime_root, record)
                    if record is not None
                    else None
                )
                if snapshot is not None and snapshot.append_instructions is not None:
                    spawn_store.update_spawn(
                        self._launch.runtime_root,
                        self._launch.spawn_id,
                        launch_policy_snapshot=snapshot.model_copy(
                            update={"append_instructions": None}
                        ),
                    )

            with self._metadata_lock:
                self._metadata.backend_pid = self._connection.subprocess_pid
                self._metadata.backend_birth_epoch = (
                    _process_birth_epoch(self._connection.subprocess_pid)
                    if self._connection.subprocess_pid is not None
                    else None
                )
                self._metadata.backend_port = self._resolve_backend_port()
            self._write_metadata()

            self._fold.bind_scope(session_id)
            self._set_harness_session_id(session_id)
            self._record_backend_scope_from_connection(session_id)
            self._event_consumer_task = asyncio.create_task(self._consume_live_events())
            self._set_activity("idle")

            if session_id is None or not session_id.strip():
                raise RuntimeError(
                    f"Managed primary attach requires a harness session id "
                    f"(spawn_id={self._spawn_id})"
                )

            telemetry.update(f"Attaching {self._connection.harness_id.value.capitalize()} TUI...")
            command = tuple(self._tui_command_builder(session_id))
            running_callback = on_running if on_running is not None else self._on_running

            def _handle_running(identity: ProcessIdentity) -> None:
                self._set_tui_pid(identity.pid)
                if running_callback is not None:
                    running_callback(identity)
                self._record_tui_scope(identity, session_id)

            telemetry.clear()
            with (
                native_sigint_shield(self._process_launcher),
                tui_terminal_window(self._launch.launcher_log) as window,
            ):
                try:
                    running_process = self._process_launcher.start(
                        command=command,
                        cwd=cwd,
                        env=self._tui_env(env),
                        output_log_path=None,
                        terminal_fds=window.terminal_fds,
                    )
                    self._running_process = running_process
                    if self._received_signal is not None:
                        # A signal arrived during backend startup; honor it now that the
                        # TUI process exists.
                        running_process.cancel_wait()
                    try:
                        _handle_running(running_process.identity)
                    except BaseException:
                        running_process.terminate()
                        await _start_process_wait(running_process)
                        raise
                    launch_task = _start_process_wait(running_process)
                    self._start_idle_sensor(
                        session_id=session_id,
                        env=env,
                        launch_task=launch_task,
                    )
                    await self._bind_route(route_stack)
                    # The TUI owns the primary. Observer silence is not a quit.
                    launched = await asyncio.shield(launch_task)
                    # A pane close can make the TUI return zero. Observation order,
                    # not its exit code, distinguishes cancellation from normal quit.
                    signal_exit_code = signal_to_exit_code(self._received_signal)
                    cancelled = signal_exit_code is not None
                    if cancelled:
                        # The wait stopped on the signal; ensure the TUI scope is gone.
                        await self._stop_idle_task()
                        await self._stop_tui_launch_task(
                            running_process,
                            launch_task,
                            reason="signal_cancelled",
                        )
                    tui_lifecycle_finished = True
                finally:
                    try:
                        if (
                            running_process is not None
                            and launch_task is not None
                            and not tui_lifecycle_finished
                        ):
                            await self._stop_idle_task()
                            await self._stop_tui_launch_task(
                                running_process,
                                launch_task,
                                reason="primary_attach_shutdown",
                            )
                    finally:
                        # Unbind once the TUI is gone: nothing renders a message after that.
                        # Unbinding first would hold TUI termination behind a hung send.
                        await route_stack.aclose()

            return PrimaryAttachOutcome(
                facts=self._facts,
                exit_code=launched.exit_code if signal_exit_code is None else signal_exit_code,
                session_id=session_id,
                tui_pid=launched.pid,
                cancelled=cancelled,
                launcher_diagnostics_path=window.captured_path,
                append_instructions_delivered=getattr(
                    self._connection, "append_instructions_delivered", True
                ),
            )
        except Exception:
            telemetry.fail()
            if self._received_signal is not None:
                # A signal arrived before the TUI was interruptible (e.g. during
                # backend startup) and startup failed. Honor the cancellation
                # instead of surfacing a failure the fallback path would relaunch.
                logger.info(
                    "primary_attach.signal_cancel_during_startup",
                    spawn_id=str(self._spawn_id),
                )
                return PrimaryAttachOutcome(
                    facts=self._facts,
                    exit_code=signal_to_exit_code(self._received_signal),
                    session_id=session_id,
                    tui_pid=None,
                    cancelled=True,
                )
            raise
        finally:
            try:
                self._running_process = None
                if connection_started:
                    self._set_activity("finalizing")
                consumer_task = self._event_consumer_task
                if consumer_task is not None:
                    consumer_task.cancel()
                    try:
                        await consumer_task
                    except asyncio.CancelledError:
                        pass
                    except Exception:
                        # An observer failure must not mask cancellation or skip
                        # TUI/backend teardown.
                        logger.warning(
                            "primary_attach.observer_failed",
                            spawn_id=str(self._spawn_id),
                            exc_info=True,
                        )
                    self._event_consumer_task = None
                await self._stop_idle_task()
                if connection_started:
                    await self._connection.stop()
            finally:
                signal_coordinator().unregister_receiver(cancel_receiver)

    async def _bind_route(self, stack: AsyncExitStack) -> None:
        """Serve the control socket over the observer connection. A failure costs only
        the message route, never the launch."""

        try:
            await stack.enter_async_context(
                serving_route(
                    self._launch,
                    MessageRoute(lambda text, _: self._connection.send_user_message(text)),
                )
            )
        except Exception:
            logger.warning(
                "primary_attach.route_bind_failed", spawn_id=str(self._spawn_id), exc_info=True
            )

    async def _start_primary_observer_connection_with_retry(
        self,
        *,
        config: ConnectionConfig,
        spec: ResolvedLaunchSpec,
    ) -> ConnectionConfig:
        current_config = config
        for attempt in range(MAX_PORT_RETRY_ATTEMPTS):
            try:
                await self._start_primary_observer_connection(config=current_config, spec=spec)
                return current_config
            except PortBindError as exc:
                if attempt + 1 >= MAX_PORT_RETRY_ATTEMPTS:
                    raise PrimaryAttachError(
                        "Port bind failed after "
                        f"{MAX_PORT_RETRY_ATTEMPTS} attempts; managed primary startup failed"
                    ) from exc
                current_config = self._with_fresh_retry_port(current_config)
        raise PrimaryAttachError("Managed primary attach startup did not converge")

    async def _start_primary_observer_connection(
        self,
        *,
        config: ConnectionConfig,
        spec: ResolvedLaunchSpec,
    ) -> None:
        await self._connection.start_observer(config, spec)

    def _write_metadata(self) -> None:

        with self._metadata_lock:
            metadata = self._metadata.to_primary_metadata()
        write_primary_metadata(self._launch, metadata, guarded=self._durable)

    async def _consume_live_events(self) -> None:

        try:
            async for event in self._connection.events():
                self._update_activity_from_event(event)
                run_event_hooks(self._event_hooks, event)
        finally:
            self._clear_open_requests()
        error = RuntimeError("managed primary event stream ended before launcher teardown")
        if self._idle_error_reporter is not None:
            self._idle_error_reporter.record(phase="event_stream", error=error)
        logger.warning(
            "primary_attach.observer_ended",
            spawn_id=str(self._spawn_id),
            error=str(error),
        )

    def _clear_open_requests(self) -> None:
        """Drop the open requests once the stream is over, however it ended.

        Nothing can close them now: their close would arrive on that stream. Runs in a
        ``finally``, so a failed write is logged instead of hiding why the stream ended.
        """

        self._open_requests.clear()
        try:
            self._set_activity(self._stream_activity)
        except Exception:
            logger.warning(
                "primary_attach.activity_write_failed", spawn_id=str(self._spawn_id), exc_info=True
            )

    def _update_activity_from_event(self, event: RawHarnessEvent) -> None:

        normalized = normalize_event(
            event,
            primary_event_scope=self._connection.primary_event_scope,
        )
        self._connection.observe_event_semantics(normalized.semantics)
        activity = normalized.semantics.activity
        if activity is not None:
            self._stream_activity = activity
        request_id = event.payload.get("request_id")
        if isinstance(request_id, str):
            if event.event_type == RUNTIME_REQUEST_OPENED:
                self._open_requests.add(request_id)
            elif event.event_type in RUNTIME_REQUEST_CLOSED:
                self._open_requests.discard(request_id)
        self._set_activity("waiting" if self._open_requests else self._stream_activity)

    def _set_activity(self, activity: ActivityState) -> None:
        should_write = False
        with self._metadata_lock:
            if self._metadata.activity == "finalizing" and activity != "finalizing":
                return
            if self._metadata.activity != activity:
                self._metadata.activity = activity
                should_write = True
        if should_write:
            self._write_metadata()

    def _set_harness_session_id(self, session_id: str | None) -> None:
        if session_id is None:
            return
        if self._session_id_observer is not None:
            self._session_id_observer(session_id)
        should_write = False
        with self._metadata_lock:
            if (
                self._metadata.harness_session_id
                and self._metadata.harness_session_id != session_id
            ):
                return
            if self._metadata.harness_session_id != session_id:
                self._metadata.harness_session_id = session_id
                should_write = True
        if should_write:
            self._write_metadata()

    def _set_tui_pid(self, pid: int) -> None:
        should_write = False
        with self._metadata_lock:
            if self._metadata.tui_pid != pid:
                self._metadata.tui_pid = pid
                self._metadata.tui_birth_epoch = _process_birth_epoch(pid)
                should_write = True
        if should_write:
            self._write_metadata()

    def _record_backend_scope_from_connection(self, session_id: str | None) -> None:
        """Record backend scope using the connection's managed-backend handle.

        Managed observer mode records a provisional spawn_owned backend scope as
        soon as the process exists. This write upgrades that same concrete scope
        to session_owned once the harness session id is known.
        """
        backend_pid = self._connection.subprocess_pid
        if backend_pid is None or backend_pid <= 0:
            return

        scope_snapshot = self._connection.scope_snapshot
        if scope_snapshot is None:
            return

        session_key = (session_id or "").strip()
        owner_policy = "session_owned" if session_key else "spawn_owned"
        owner_id = session_key or str(self._spawn_id)
        if scope_snapshot.owner_policy != owner_policy or scope_snapshot.owner_id != owner_id:
            scope_snapshot = replace(
                scope_snapshot,
                owner_policy=owner_policy,
                owner_id=owner_id,
            )

        record_scope(self._launch, scope_snapshot)

    def _record_tui_scope(self, identity: ProcessIdentity, session_id: str | None) -> None:
        owner_id = (session_id or "").strip() or str(self._spawn_id)
        snapshot = scope_from_identity(
            identity,
            scope_id="tui",
            role="harness_tui",
            owner_id=owner_id,
            owner_policy="session_owned",
        )
        self._tui_scope_snapshot = snapshot
        record_scope(self._launch, snapshot)

    async def _stop_tui_launch_task(
        self,
        running_process: RunningProcess,
        launch_task: asyncio.Future[LaunchedProcess],
        *,
        reason: str,
    ) -> None:
        await self._terminate_tui_scope(reason=reason)
        running_process.terminate()
        try:
            async with launch_timeout(_TUI_LAUNCH_DRAIN_TIMEOUT_SECONDS, clock=self._clock):
                await asyncio.shield(launch_task)
        except TimeoutError:
            logger.warning(
                "primary_attach.tui_drain_timeout",
                spawn_id=str(self._spawn_id),
            )
            running_process.terminate()
            running_process.cancel_wait()
            try:
                async with launch_timeout(_TUI_WAIT_CANCEL_TIMEOUT_SECONDS, clock=self._clock):
                    await asyncio.shield(launch_task)
            except TimeoutError:
                logger.error(
                    "primary_attach.tui_wait_cancel_timeout",
                    spawn_id=str(self._spawn_id),
                )
                launch_task.cancel()
                with suppress(asyncio.CancelledError):
                    await launch_task
        except asyncio.CancelledError:
            raise
        except Exception:
            pass

    async def _terminate_tui_scope(self, *, reason: str) -> None:
        snapshot = self._tui_scope_snapshot
        if snapshot is None:
            return
        await asyncio.to_thread(
            terminate_scope_sync,
            snapshot,
            grace_seconds=TUI_TERMINATE_GRACE_SECONDS,
            reason=reason,
        )

    def _resolve_backend_port(self) -> int | None:
        endpoint = self._connection.observer_endpoint
        if endpoint is None:
            return None
        return endpoint.port

    def _tui_env(self, env: dict[str, str]) -> dict[str, str]:
        """Merge the harness-provided attach-client env overlay for the TUI.

        The backend may require auth (e.g. V2's ``OPENCODE_PASSWORD``) that the
        attach client reads from its environment. The overlay applies to the TUI
        child only and is never written to spawn artifacts.
        """

        endpoint = self._connection.observer_endpoint
        if endpoint is None or not endpoint.client_env:
            return env
        return {**env, **dict(endpoint.client_env)}

    def _with_fresh_retry_port(self, config: ConnectionConfig) -> ConnectionConfig:
        return replace(
            config,
            ws_port=_reserve_local_port(host=config.ws_bind_host),
        )


def _reserve_local_port(host: str) -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind((host, 0))
        return int(sock.getsockname()[1])


__all__ = [
    "MAX_PORT_RETRY_ATTEMPTS",
    "ActivityState",
    "PortBindError",
    "PrimaryAttachError",
    "PrimaryAttachLauncher",
    "PrimaryAttachOutcome",
    "PrimaryMetadata",
    "TuiCommandBuilder",
]
