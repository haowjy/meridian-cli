from __future__ import annotations

import asyncio
import json
import os
import shutil
from pathlib import Path

import pytest

from meridian.lib.core.delivery import DeliveryKind, MessageRoute
from meridian.lib.streaming import control_socket as control_socket_module
from meridian.lib.streaming.control_socket import ControlSocketServer, control_socket_path
from tests.conftest import posix_only


async def _send_raw(socket_path: Path, text: str) -> dict[str, object]:
    reader, writer = await asyncio.open_unix_connection(str(socket_path))
    try:
        payload = json.dumps({"type": "user_message", "text": text}).encode("utf-8") + b"\n"
        writer.write(payload)
        await writer.drain()
        line = await asyncio.wait_for(reader.readline(), timeout=5.0)
        return json.loads(line.decode("utf-8"))
    finally:
        writer.close()
        await writer.wait_closed()


async def _wait_for_socket(
    socket_path: Path, *, different_from: tuple[int, int] | None = None
) -> tuple[int, int]:
    deadline = asyncio.get_running_loop().time() + 5.0
    while asyncio.get_running_loop().time() < deadline:
        try:
            st = os.lstat(socket_path)
        except FileNotFoundError:
            pass
        else:
            identity = (st.st_dev, st.st_ino)
            if different_from is None or identity != different_from:
                return identity
        await asyncio.sleep(0.02)
    raise AssertionError(f"socket {socket_path} did not heal in time")


@posix_only
def test_socket_paths_are_short_and_deterministic_for_long_runtime_root(
    monkeypatch: pytest.MonkeyPatch,
    _isolate_control_sockets: Path,
) -> None:
    runtime_root = Path.cwd() / ("pathologically-long-runtime-root-" * 10)
    monkeypatch.setattr(control_socket_module, "_POSIX_SOCKET_ROOT", _isolate_control_sockets)
    first = control_socket_path(runtime_root, "spawn-one")
    repeated = control_socket_path(runtime_root, "spawn-one")
    second = control_socket_path(runtime_root, "spawn-two")

    assert first.parent == Path("/tmp") / f"meridian-{os.getuid()}"
    # Under macOS's 104-byte sun_path whatever the runtime root's length.
    assert len(os.fsencode(first)) < 100
    assert first != second
    assert first == repeated


@posix_only
@pytest.mark.asyncio
async def test_control_socket_heals_after_dir_removal_and_stop_leaves_no_file(
    monkeypatch: pytest.MonkeyPatch,
    _isolate_control_sockets: Path,
) -> None:
    monkeypatch.setattr(control_socket_module, "_HEAL_INTERVAL_SECONDS", 0.05)
    socket_path = _isolate_control_sockets / "heal-test" / "control.sock"
    inflight_started = asyncio.Event()
    release_inflight = asyncio.Event()
    received: list[str] = []

    async def deliver(text: str, _sender: object) -> DeliveryKind:
        received.append(text)
        if text == "inflight":
            inflight_started.set()
            await release_inflight.wait()
        return DeliveryKind.ACKNOWLEDGED

    server = ControlSocketServer(socket_path, MessageRoute(deliver=deliver))
    await server.start()
    try:
        initial_stat = os.lstat(socket_path)
        initial_identity = (initial_stat.st_dev, initial_stat.st_ino)

        inflight_task = asyncio.create_task(_send_raw(socket_path, "inflight"))
        await asyncio.wait_for(inflight_started.wait(), timeout=5.0)

        # Delete the entire socket directory while the first request is in flight.
        shutil.rmtree(socket_path.parent)
        assert not socket_path.exists()

        healed_identity = await _wait_for_socket(socket_path, different_from=initial_identity)
        assert healed_identity != initial_identity

        # A new request lands on the healed listener.
        after_heal = await _send_raw(socket_path, "after-heal")
        assert after_heal == {"ok": True, "delivery": "acknowledged"}

        # The in-flight request on the retired listener still finishes cleanly.
        release_inflight.set()
        inflight_response = await asyncio.wait_for(inflight_task, timeout=5.0)
        assert inflight_response == {"ok": True, "delivery": "acknowledged"}
        assert received == ["inflight", "after-heal"]
    finally:
        await server.stop()

    # Wait past a heal tick to prove stop() cancelled the watchdog and left no file.
    await asyncio.sleep(0.12)
    assert not socket_path.exists()


@posix_only
@pytest.mark.asyncio
async def test_control_socket_heal_retries_after_transient_error(
    monkeypatch: pytest.MonkeyPatch,
    _isolate_control_sockets: Path,
) -> None:
    monkeypatch.setattr(control_socket_module, "_HEAL_INTERVAL_SECONDS", 0.05)
    socket_path = _isolate_control_sockets / "retry-test" / "control.sock"

    async def deliver(_text: str, _sender: object) -> DeliveryKind:
        return DeliveryKind.ACKNOWLEDGED

    server = ControlSocketServer(socket_path, MessageRoute(deliver=deliver))
    await server.start()
    try:
        socket_path.unlink()
        # Obstruct the socket path with a directory so unlink() raises during heal.
        socket_path.mkdir()
        await asyncio.sleep(0.15)
        assert server._heal_task is not None and not server._heal_task.done()

        socket_path.rmdir()
        await _wait_for_socket(socket_path)
        response = await _send_raw(socket_path, "recovered")
        assert response == {"ok": True, "delivery": "acknowledged"}
    finally:
        await server.stop()

    assert not socket_path.exists()
