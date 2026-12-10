"""A message sent right after a background launch waits for the real control endpoint."""

from __future__ import annotations

import asyncio
import os
import shutil
import sys
import tempfile
from pathlib import Path
from types import SimpleNamespace

import pytest

from meridian.lib.config.loader import load_config
from meridian.lib.core.delivery import DeliveryKind
from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.connections.base import ConnectionConfig, RawHarnessEvent, StopResult
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.launch.request import SpawnRequest
from meridian.lib.message import send as message_module
from meridian.lib.message.result import Delivered
from meridian.lib.ops import locate as locate_module
from meridian.lib.ops.runtime import (
    build_runtime_from_root_and_config,
    resolve_runtime_authority_for_write,
)
from meridian.lib.ops.spawn import execute as spawn_execute_module
from meridian.lib.ops.spawn.models import SpawnCreateInput
from meridian.lib.streaming.control_socket import control_socket_path
from meridian.lib.streaming.spawn_manager import SpawnManager
from tests.support.launch_paths import launch_paths


@pytest.mark.asyncio
@pytest.mark.skipif(sys.platform == "win32", reason="uses a POSIX control socket")
async def test_immediate_background_inject_waits_for_real_control_endpoint(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_root = Path(tempfile.mkdtemp(prefix="meridian-inject-", dir="/tmp"))
    received_messages: list[str] = []
    client_waiting = asyncio.Event()

    class _DelayedBackgroundConnection:
        harness_id = HarnessId.CODEX
        primary_event_scope = None
        resident_backend = None
        subprocess_pid = None
        session_id = "delayed-background"

        def native_task_source(self) -> None:
            return None

        def drain_plan(self, context: object) -> None:
            _ = context
            return None

        def __init__(self) -> None:
            self._events: asyncio.Queue[RawHarnessEvent | None] = asyncio.Queue()

        def observe_event_semantics(self, semantics: object) -> None:
            _ = semantics

        async def events(self):  # type: ignore[no-untyped-def]
            while True:
                event = await self._events.get()
                if event is None:
                    return
                yield event

        async def send_user_message(self, message: str) -> DeliveryKind:
            received_messages.append(message)
            await self._events.put(
                RawHarnessEvent(
                    event_type="turn/completed",
                    harness_id="codex",
                    payload={"status": "succeeded", "exit_code": 0},
                )
            )
            return DeliveryKind.ACKNOWLEDGED

        async def send_cancel(self) -> None:
            return None

        async def stop(self, **_kwargs: object) -> StopResult:
            await self._events.put(None)
            return StopResult()

    connection = _DelayedBackgroundConnection()

    async def _delayed_background_start(
        _config: ConnectionConfig,
        _spec: ResolvedLaunchSpec,
    ) -> _DelayedBackgroundConnection:
        await client_waiting.wait()
        return connection

    project_root = tmp_path / "repo"
    project_root.mkdir()
    monkeypatch.setenv("MERIDIAN_HOME", str(runtime_root / "home"))
    authority = resolve_runtime_authority_for_write(project_root)
    assert authority.runtime_root is not None
    runtime = build_runtime_from_root_and_config(
        project_root,
        load_config(project_root, authority=authority),
        authority=authority,
    )

    class _FakePopen:
        pid = 42424

    worker_handoff_fd: int | None = None

    def _fake_popen(
        *_args: object,
        pass_fds: tuple[int, ...],
        **_kwargs: object,
    ) -> _FakePopen:
        nonlocal worker_handoff_fd
        worker_handoff_fd = os.dup(pass_fds[0])
        return _FakePopen()

    monkeypatch.setattr(spawn_execute_module.subprocess, "Popen", _fake_popen)
    launch = spawn_execute_module.execute_spawn_background(
        payload=SpawnCreateInput(prompt="FIRST", background=True),
        request=SpawnRequest(
            prompt="FIRST",
            model="pi-test-model",
            harness=HarnessId.CODEX.value,
        ),
        runtime=runtime,
    )
    assert launch.status == "running"
    assert launch.spawn_id is not None
    spawn_id = SpawnId(launch.spawn_id)
    control_root = authority.runtime_root
    manager = SpawnManager(
        runtime_root=control_root,
        project_root=project_root,
        start_connection=_delayed_background_start,
    )
    monkeypatch.setattr(
        message_module,
        "resolve_project_authority",
        lambda: SimpleNamespace(project_root=project_root),
    )
    monkeypatch.setattr(message_module, "resolve_runtime_root_for_read", lambda _root: control_root)
    monkeypatch.setattr(
        locate_module,
        "resolve_runtime_root_for_read",
        lambda _root: control_root,
    )

    launch_task = asyncio.create_task(
        manager.start_spawn(
            ConnectionConfig(
                launch=launch_paths(runtime_root, spawn_id),
                harness_id=HarnessId.CODEX,
                prompt="FIRST",
                control_root=project_root,
                child_env={},
            ),
            ResolvedLaunchSpec(
                harness=HarnessId.CODEX,
                prompt="FIRST",
            ),
        )
    )

    endpoint = control_socket_path(control_root, spawn_id)
    real_open_unix_connection = asyncio.open_unix_connection

    async def open_unix_connection(path: str, *args: object, **kwargs: object):
        try:
            return await real_open_unix_connection(path, *args, **kwargs)
        except FileNotFoundError:
            if Path(path) == endpoint:
                client_waiting.set()
            raise

    monkeypatch.setattr(asyncio, "open_unix_connection", open_unix_connection)
    try:
        sent = await asyncio.wait_for(
            message_module.send_message(str(spawn_id), "SECOND"),
            timeout=10.0,
        )
        await asyncio.wait_for(launch_task, timeout=10.0)
        outcome = await asyncio.wait_for(manager.wait_for_completion(spawn_id), timeout=10.0)

        assert outcome is not None
        assert outcome.status == "succeeded"
        assert isinstance(sent, Delivered)
        assert sent.delivery == "acknowledged"
        assert received_messages == [
            "[Meridian] Message sent from outside any session (by Meridian, a person, or a "
            "script); it has no reply address.\n\nSECOND"
        ]
    finally:
        if not launch_task.done():
            launch_task.cancel()
        cleanup_task = manager._cleanup_tasks.get(spawn_id)
        if cleanup_task is not None:
            await asyncio.wait_for(cleanup_task, timeout=10.0)
        await manager.shutdown()
        if worker_handoff_fd is not None:
            os.close(worker_handoff_fd)
        shutil.rmtree(runtime_root, ignore_errors=True)
