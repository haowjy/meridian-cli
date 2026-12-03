# qa-validated: test-suite-redesign
"""Process capture, wait cancellation, and attach fallback."""

from __future__ import annotations

import os
import sys
import threading
from pathlib import Path
from typing import Any

import pytest

from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.adapter import BootstrapMode
from meridian.lib.harness.registry import get_default_harness_registry
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.launch.native_run import NativeRun
from meridian.lib.launch.process import runner as process_runner
from meridian.lib.launch.process.ports import (
    PRIMARY_STDERR_LOG_PATH_ENV,
    LaunchedProcess,
    TerminalFds,
)
from meridian.lib.launch.process.primary_attach import PrimaryAttachError
from meridian.lib.launch.process.subprocess_launcher import SubprocessProcessLauncher
from meridian.lib.launch.session_scope import SessionAttempt
from meridian.lib.platform.launch_gate import ProcessIdentity
from meridian.lib.state import session_store, spawn_store
from meridian.lib.state.native_identity import NativeKey, NativeKeyFields, NativeObservation
from tests.support.launch_paths import launch_paths


def test_subprocess_launcher_mirrors_logged_stderr_to_terminal_fd(tmp_path: Path) -> None:
    terminal_read_fd, terminal_write_fd = os.pipe()
    stderr_log_path = tmp_path / "stderr.log"
    env = dict(os.environ)
    env[PRIMARY_STDERR_LOG_PATH_ENV] = str(stderr_log_path)
    try:
        running = SubprocessProcessLauncher().start(
            command=(
                sys.executable,
                "-c",
                "import os; os.write(2, b'tui stderr\\n')",
            ),
            cwd=tmp_path,
            env=env,
            output_log_path=None,
            terminal_fds=TerminalFds(
                stdin=0,
                stdout=1,
                stderr=terminal_write_fd,
            ),
        )
        launched = running.wait()
    finally:
        os.close(terminal_write_fd)

    try:
        mirrored = os.read(terminal_read_fd, 4096)
    finally:
        os.close(terminal_read_fd)

    assert launched.exit_code == 0
    assert mirrored == b"tui stderr\n"
    assert stderr_log_path.read_bytes() == b"tui stderr\n"


@pytest.mark.parametrize("capture_output", (False, True))
def test_subprocess_launcher_cancel_wait_releases_pipe_relays(
    tmp_path: Path,
    capture_output: bool,
) -> None:
    env = dict(os.environ)
    output_log_path = tmp_path / "output.log" if capture_output else None
    if not capture_output:
        env[PRIMARY_STDERR_LOG_PATH_ENV] = str(tmp_path / "stderr.log")
    block_read, block_write = os.pipe()
    ready_path = tmp_path / "ready"
    os.mkfifo(ready_path)
    running = SubprocessProcessLauncher().start(
        command=(
            sys.executable,
            "-c",
            "import os, sys; open(sys.argv[1], 'wb').write(b'ready'); os.read(0, 1)",
            str(ready_path),
        ),
        cwd=tmp_path,
        env=env,
        output_log_path=output_log_path,
        terminal_fds=TerminalFds(stdin=block_read, stdout=1, stderr=2),
    )
    os.close(block_read)
    results: list[LaunchedProcess] = []
    wait_started = threading.Event()
    wait_finished = threading.Event()

    def _wait() -> None:
        wait_started.set()
        results.append(running.wait())
        wait_finished.set()

    wait_thread = threading.Thread(target=_wait)
    wait_thread.start()
    try:
        with ready_path.open("rb") as ready:
            assert ready.read() == b"ready"
        assert wait_started.wait(timeout=30.0)
        running.cancel_wait()
        assert wait_finished.wait(timeout=30.0)
        wait_thread.join()

        assert wait_thread.is_alive() is False
        assert [result.exit_code for result in results] == [130]
    finally:
        try:
            running.terminate()
            running.process.wait(timeout=30.0)
        finally:
            os.close(block_write)


def test_contract_attach_fallback_does_not_reuse_stale_launcher_diagnostics(
    tmp_path: Path,
) -> None:
    from meridian.lib.state.spawn_store import start_spawn

    start_spawn(
        tmp_path,
        spawn_id=SpawnId("p-contract-fallback"),
        chat_id="c1",
        model="test",
        agent="test",
        harness="codex",
        prompt="test",
        status="running",
    )
    launch = launch_paths(tmp_path, "p-contract-fallback")
    harness_registry = get_default_harness_registry()
    harness_contract = harness_registry.get_contract(HarnessId.CLAUDE).model_copy(
        update={
            "bootstrap_mode": BootstrapMode.MANAGED_PRIMARY_ATTACH,
            "primary_attach_failure_policy": "fallback_to_blackbox",
        }
    )
    black_box_calls = 0
    launcher_diagnostics_path = launch.launcher_log
    launcher_diagnostics_path.write_text("stale relay failure\n", encoding="utf-8")

    def _black_box(
        command: tuple[str, ...],
        cwd: Path,
        env: dict[str, str],
        output_log_path: Path | None,
        process_launcher: Any,
        on_child_started: Any,
        launcher_diagnostics_path: Path,
    ) -> process_runner.PrimaryProcessResult:
        nonlocal black_box_calls
        _ = (command, cwd, env, output_log_path)
        assert launcher_diagnostics_path == launch.launcher_log
        black_box_calls += 1
        if callable(on_child_started):
            on_child_started(ProcessIdentity(222, 100.0, 222))
        return process_runner.PrimaryProcessResult(0, 222, None)

    result = process_runner._execute_primary_process(
        harness_id=HarnessId.CLAUDE,
        launch=launch,
        control_root=tmp_path,
        launch_cwd=tmp_path,
        task_cwd=None,
        child_env={},
        launch_spec=ResolvedLaunchSpec(
            prompt="hello",
            interactive=True,
        ),
        command=("claude",),
        harness_contract=harness_contract,
        native_run=_native_run(tmp_path),
        run_primary_process_with_capture_fn=_black_box,
        usage_seed=None,
        route_payload=None,
        run_primary_attach_fn=lambda *args, **kwargs: (_ for _ in ()).throw(
            PrimaryAttachError("fallback please")
        ),
        on_running=lambda _pid: None,
    )

    assert black_box_calls == 1
    assert result.exit_code == 0
    assert result.managed_session_id is None
    assert result.cancelled is False
    assert result.launcher_diagnostics_path is None


def _native_run(root: Path) -> NativeRun:
    chat_id = session_store.start_session(root, "codex", "", "").chat_id
    record = session_store.chat_record(root, chat_id)
    assert record is not None
    attempt = SessionAttempt(root, chat_id, record.session_instance_id, None, record)
    return NativeRun(attempt, None, NativeKeyFields("codex"), None, None)


def test_native_publication_survives_a_diagnostic_failure(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    chat = session_store.start_session(tmp_path, "claude", "entry", "", native_store="/s").chat_id
    spawn_id = SpawnId("p1")
    spawn_store.start_spawn(
        tmp_path,
        spawn_id=spawn_id,
        chat_id=chat,
        harness="claude",
        kind="primary",
        harness_session_id="entry",
        model="",
        agent="",
        prompt="",
    )
    record = session_store.chat_record(tmp_path, chat)
    assert record is not None
    attempt = SessionAttempt(tmp_path, chat, record.session_instance_id, None, record, spawn_id)
    run = NativeRun(attempt, None, NativeKeyFields("claude", "/s", "entry"), None, None)

    def unavailable_diagnostic(self: NativeRun, chat_id: str) -> None:
        raise OSError("diagnostics unavailable")

    monkeypatch.setattr(NativeRun, "_warn_overlap", unavailable_diagnostic)
    run.apply_observation(NativeObservation(NativeKey("claude", "/s", "resumed"), None, 1))

    row = spawn_store.get_spawn(tmp_path, spawn_id)
    assert row is not None and row.current_chat_id is not None
    current = session_store.chat_record(tmp_path, row.current_chat_id)
    assert current is not None and current.harness_session_id == "resumed"
