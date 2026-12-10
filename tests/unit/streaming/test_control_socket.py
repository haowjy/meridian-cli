from __future__ import annotations

import os
from pathlib import Path
from tempfile import TemporaryDirectory
from typing import TYPE_CHECKING

from meridian.lib.streaming import control_socket as control_socket_module
from meridian.lib.streaming.control_socket import (
    candidate_socket_paths,
    control_socket_path,
    create_legacy_socket_link,
    legacy_control_socket_path,
    legacy_socket_directory,
    remove_legacy_socket_link,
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
    assert fallback == legacy_control_socket_path(runtime_root, "spawn-one")
    assert fallback.parent == Path("/tmp") / f"meridian-{os.getuid()}"
    assert socket_directory() == fallback.parent
    assert len(os.fsencode(fallback)) < 100


@posix_only
def test_candidate_socket_paths_requires_owned_real_legacy_directory(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    request: pytest.FixtureRequest,
) -> None:
    # Own short roots: the session-wide socket root's legacy dir may already exist.
    roots = TemporaryDirectory(prefix="mcsp-", dir="/tmp")
    request.addfinalizer(roots.cleanup)
    root = Path(roots.name)
    monkeypatch.setattr(control_socket_module, "_POSIX_SOCKET_ROOT", root / "legacy")
    (root / "legacy").mkdir()
    monkeypatch.setenv("MERIDIAN_HOME", str(root / "m"))
    runtime_root = tmp_path / "rt"
    runtime_root.mkdir()
    new_path = control_socket_path(runtime_root, "p1")
    legacy_dir = legacy_socket_directory()
    legacy_path = legacy_control_socket_path(runtime_root, "p1")
    assert legacy_path != new_path

    # Missing legacy dir -> only the new path.
    assert candidate_socket_paths(runtime_root, "p1") == (new_path,)

    # Symlink at legacy dir -> skipped, never trusted.
    real_target = tmp_path / "elsewhere"
    real_target.mkdir()
    legacy_dir.symlink_to(real_target)
    try:
        assert candidate_socket_paths(runtime_root, "p1") == (new_path,)
    finally:
        legacy_dir.unlink()

    # Real directory owned by us -> included.
    legacy_dir.mkdir(mode=0o700)
    assert candidate_socket_paths(runtime_root, "p1") == (new_path, legacy_path)

    # Owned by another uid -> skipped.
    other_uid = os.getuid() + 1
    monkeypatch.setattr(os, "getuid", lambda: other_uid)
    legacy_socket_directory().mkdir(mode=0o700)
    assert candidate_socket_paths(runtime_root, "p1") == (new_path,)


@posix_only
def test_remove_legacy_socket_link_only_unlinks_symlinks(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    _isolate_control_sockets: Path,
) -> None:
    monkeypatch.setenv("MERIDIAN_HOME", str(_isolate_control_sockets / "m"))
    runtime_root = tmp_path / "rt"
    runtime_root.mkdir()
    legacy_path = legacy_control_socket_path(runtime_root, "p1")

    create_legacy_socket_link(runtime_root, "p1")
    assert legacy_path.is_symlink()
    remove_legacy_socket_link(runtime_root, "p1")
    assert not legacy_path.exists() and not legacy_path.is_symlink()

    # A real file/socket at the legacy path must never be removed by remove_legacy_socket_link.
    legacy_path.parent.mkdir(mode=0o700, exist_ok=True)
    legacy_path.write_text("not-a-symlink", encoding="utf-8")
    remove_legacy_socket_link(runtime_root, "p1")
    assert legacy_path.exists()
