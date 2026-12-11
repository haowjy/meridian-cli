from __future__ import annotations

import os
from pathlib import Path
from typing import TYPE_CHECKING

from meridian.lib.streaming import control_socket as control_socket_module
from meridian.lib.streaming.control_socket import (
    control_socket_path,
    fallback_socket_directory,
    socket_directory,
)
from tests.conftest import posix_only

if TYPE_CHECKING:
    import pytest


@posix_only
def test_socket_paths_are_short_and_deterministic_for_long_runtime_root(
    monkeypatch: pytest.MonkeyPatch,
    _isolate_control_sockets: Path,
) -> None:
    runtime_root = Path.cwd() / ("pathologically-long-runtime-root-" * 10)
    monkeypatch.setattr(control_socket_module, "_POSIX_SOCKET_ROOT", _isolate_control_sockets)
    monkeypatch.setenv("MERIDIAN_HOME", "/tmp/m-home")
    first = control_socket_path(runtime_root, "spawn-one")
    repeated = control_socket_path(runtime_root, "spawn-one")
    second = control_socket_path(runtime_root, "spawn-two")

    assert first.parent == Path("/tmp/m-home/s")
    assert socket_directory() == Path("/tmp/m-home/s")
    # Under macOS's 104-byte sun_path whatever the runtime root's length.
    assert len(os.fsencode(first)) <= 96
    assert first != second
    assert first == repeated

    # A MERIDIAN_HOME that would push the socket past 96 bytes falls back to /tmp.
    long_home = "/tmp/" + ("long-home-" * 9)
    monkeypatch.setenv("MERIDIAN_HOME", long_home)
    fallback = control_socket_path(runtime_root, "spawn-one")
    assert fallback.parent == fallback_socket_directory()
    assert fallback.name.startswith("control-") and fallback.name.endswith(".sock")
    assert len(fallback.name) == len("control-") + 32 + len(".sock")
    assert socket_directory() == fallback.parent
    assert len(os.fsencode(fallback)) < 100
