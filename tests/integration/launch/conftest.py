"""Shared fixtures for launch integration tests.

Sets CWD and MERIDIAN_PROJECT_DIR to tmp_path so
resolve_cli_project_root() resolves for tests that depend on
project targeting without passing -C explicitly.

Tests that need a different project root can override CWD or env via
monkeypatch — this fixture only establishes the baseline.
"""

from __future__ import annotations

import signal
from collections.abc import Iterator
from pathlib import Path

import pytest

from meridian.lib.core.types import HarnessId
from tests.support.executables import prepend_fake_executables
from tests.support.launch import stub_bundle_request_and_resolve, write_minimal_mars_config
from tests.support.pi_extensions import configure_pi_extension_projection


@pytest.fixture(autouse=True)
def _launch_project_env(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """Pin CWD and inherited project dir for launch integration tests."""
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("MERIDIAN_PROJECT_DIR", tmp_path.as_posix())


@pytest.fixture(autouse=True)
def _default_sigint() -> Iterator[None]:
    """The launcher keeps an inherited SIG_IGN (backgrounded or nohup'd runs); start from the
    default so installed-handler assertions do not depend on how pytest was launched."""
    prior = signal.signal(signal.SIGINT, signal.default_int_handler)
    yield
    signal.signal(signal.SIGINT, prior)


@pytest.fixture
def pi_extension_projection(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    configure_pi_extension_projection(monkeypatch, tmp_path)


@pytest.fixture
def pi_runtime(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.setenv("HOME", str(tmp_path / "home"))
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path / "meridian-home"))
    monkeypatch.delenv("MERIDIAN_CHAT_ID", raising=False)
    monkeypatch.delenv("MERIDIAN_PI_BINARY", raising=False)
    monkeypatch.delenv("PI_CACHE_RETENTION", raising=False)
    configure_pi_extension_projection(monkeypatch, tmp_path)
    stub_bundle_request_and_resolve(monkeypatch, model="pi-test", harness=HarnessId.PI)
    prepend_fake_executables(monkeypatch, tmp_path, "pi")
    root = tmp_path / "repo"
    root.mkdir()
    write_minimal_mars_config(root, target=".pi")
    return root
