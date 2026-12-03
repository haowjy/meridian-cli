# qa-validated: test-suite-redesign
# qa-validated: pi-rpc-quiescence
"""Streaming runner watchdog and finalization behavior."""

from __future__ import annotations

import asyncio
from dataclasses import dataclass, field
from pathlib import Path

import pytest

from meridian.lib.core.domain import Spawn
from meridian.lib.core.types import HarnessId, ModelId, SpawnId, TransportId
from meridian.lib.harness.connections.base import ConnectionConfig
from meridian.lib.harness.launch_spec import ResolvedLaunchSpec
from meridian.lib.harness.registry import HarnessRegistry
from meridian.lib.state import spawn_store
from meridian.lib.state.paths import resolve_project_runtime_root_for_write
from meridian.lib.state.spawn.model import FOREGROUND_LAUNCH_MODE
from meridian.lib.streaming import spawn_manager as spawn_manager_module
from tests.support.launch import LaunchClock
from tests.support.launch_paths import launch_paths
from tests.support.streaming_runner import (
    FakeControlSocketServer,
    _build_request,
    _execute_with_context,
    _pi_extension_projection_fixture,
    _ReportThenHangConnection,
    streaming_runner_module,
)

_pi_extension_projection_fixture = _pi_extension_projection_fixture


@dataclass
class _LifecycleRecorder:
    calls: list[str] = field(default_factory=list)

    def record_launch_facts(self, *_args: object, **_kwargs: object) -> None:
        self.calls.append("record_launch_facts")

    def record_exited(self, *_args: object, **_kwargs: object) -> None:
        self.calls.append("record_exited")


@dataclass
class _WatchdogManager:
    stop_calls: list[dict[str, object]] = field(default_factory=list)

    async def stop_spawn(self, spawn_id: SpawnId, **kwargs: object) -> None:
        self.stop_calls.append({"spawn_id": spawn_id, **kwargs})


@pytest.mark.asyncio
@pytest.mark.parametrize("report_exists", [False, True], ids=["before-report", "during-grace"])
async def test_report_watchdog_wakes_immediately_on_completion(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    report_exists: bool,
) -> None:
    report_path = tmp_path / "report.md"
    if report_exists:
        report_path.touch()
    completion_event = asyncio.Event()
    manager = _WatchdogManager()
    spawn_id = SpawnId("report-completion")
    clock = LaunchClock()
    monkeypatch.setattr(streaming_runner_module, "REPORT_WATCHDOG_POLL_SECONDS", 8.0)

    task = asyncio.create_task(
        streaming_runner_module._report_watchdog(
            report_path=report_path,
            completion_event=completion_event,
            manager=manager,
            spawn_id=spawn_id,
            clock=clock,
        )
    )
    await clock.wait_for_timer(8.0)
    completion_event.set()

    assert await task is False
    assert manager.stop_calls == []


@pytest.mark.asyncio
async def test_streaming_attempt_bounds_backend_startup_with_no_events(
    tmp_path: Path,
) -> None:
    start_cancelled = asyncio.Event()

    class HangingStartupManager:
        async def join_teardown(self, spawn_id):
            pass

        async def stop_spawn(self, spawn_id, **kwargs):
            pass

        async def start_spawn(
            self,
            _config: ConnectionConfig,
            _spec: ResolvedLaunchSpec,
            *,
            event_hook=None,
        ) -> object:
            try:
                await asyncio.Event().wait()
            finally:
                start_cancelled.set()
            raise AssertionError("unreachable")

    run = Spawn(
        spawn_id=SpawnId("startup-hang"),
        prompt="hello",
        model=ModelId("gpt-5.3-codex"),
        status="running",
    )
    clock = LaunchClock()
    task = asyncio.create_task(
        streaming_runner_module._run_streaming_attempt(
            run=run,
            launch=launch_paths(tmp_path, run.spawn_id),
            launch_mode=FOREGROUND_LAUNCH_MODE,
            manager=HangingStartupManager(),  # type: ignore[arg-type]
            config=ConnectionConfig(
                launch=launch_paths(tmp_path, run.spawn_id),
                harness_id=HarnessId.CODEX,
                prompt=run.prompt,
                control_root=tmp_path,
                child_env={},
            ),
            run_spec=ResolvedLaunchSpec(
                model=str(run.model),
                harness=HarnessId.CODEX,
            ),
            budget_tracker=None,
            signal_event=asyncio.Event(),
            received_signal=[None],
            timeout_seconds=None,
            startup_timeout_seconds=8.0,
            event_observer=None,
            stream_stdout_to_terminal=False,
            lifecycle_service=_LifecycleRecorder(),  # type: ignore[arg-type]
            clock=clock,
        ),
    )

    clock.advance_to(await clock.wait_for_timer(8.0))
    attempt = await task
    assert attempt.start_error == "startup phase timeout after 8.000s"
    assert start_cancelled.is_set()


class _EndMonotonicFailsClock(LaunchClock):
    finalizing = False

    def monotonic(self) -> float:
        if self.finalizing:
            raise RuntimeError("end monotonic unavailable")
        return super().monotonic()


@pytest.mark.asyncio
@pytest.mark.parametrize("clock_fails", [False, True], ids=["clock-works", "clock-fails"])
async def test_execute_with_streaming_succeeds_after_report_watchdog_cleanup(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    clock_fails: bool,
) -> None:
    runtime_root = resolve_project_runtime_root_for_write(tmp_path)
    registry = HarnessRegistry.with_defaults()
    fake_clock = (_EndMonotonicFailsClock if clock_fails else LaunchClock)(start=1_000.0)

    poll_seconds = 100.0
    monkeypatch.setattr(streaming_runner_module, "REPORT_WATCHDOG_POLL_SECONDS", poll_seconds)
    report_written = asyncio.Event()

    class ReportConnection(_ReportThenHangConnection):
        async def events(self):
            async for event in super().events():
                report_written.set()
                yield event

        async def stop(self, **kwargs):
            result = await super().stop(**kwargs)
            if isinstance(fake_clock, _EndMonotonicFailsClock):
                fake_clock.finalizing = True
            return result

    monkeypatch.setattr(spawn_manager_module, "ControlSocketServer", FakeControlSocketServer)
    monkeypatch.setattr(
        "meridian.lib.harness.connections.get_connection_class",
        lambda _harness_id, _transport_id=TransportId.STREAMING: ReportConnection,
    )

    run = Spawn(
        spawn_id=SpawnId("r-watchdog"),
        prompt="hello",
        model=ModelId("gpt-5.3-codex"),
        status="queued",
    )
    spawn_store.start_spawn(
        runtime_root,
        chat_id="test-chat-watchdog",
        model=str(run.model),
        agent="",
        harness=HarnessId.CODEX.value,
        kind="streaming",
        prompt=run.prompt,
        spawn_id=run.spawn_id,
        launch_mode="foreground",
        status="queued",
    )

    task = asyncio.create_task(
        _execute_with_context(
            run,
            request=_build_request(),
            project_root=tmp_path,
            runtime_root=runtime_root,
            registry=registry,
            clock=fake_clock,
        ),
    )

    await report_written.wait()
    # Before the report went down, the watchdog may already have armed its first poll.
    grace = asyncio.create_task(
        fake_clock.wait_for_timer(streaming_runner_module.REPORT_WATCHDOG_GRACE_SECONDS)
    )
    poll = asyncio.create_task(fake_clock.wait_for_timer(poll_seconds))
    first, _ = await asyncio.wait((poll, grace), return_when=asyncio.FIRST_COMPLETED)
    if poll in first:
        fake_clock.advance_to(poll.result())
    else:
        poll.cancel()
    await asyncio.gather(poll, return_exceptions=True)
    fake_clock.advance_to(await grace)
    assert await task == 0
    row = spawn_store.get_spawn(runtime_root, run.spawn_id)
    assert row is not None
    assert row.status == "succeeded"
    assert row.terminal.exit_code == 0
    assert row.terminal.error is None
    if clock_fails:
        assert row.terminal.duration_secs == 0.0
    report = launch_paths(runtime_root, str(run.spawn_id)).report.read_text(encoding="utf-8")
    assert "Watchdog fallback completed." in report
