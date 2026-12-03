# qa-validated: test-suite-redesign
"""Claude primary launch identity, task directory, and interruption tests."""

from __future__ import annotations

from pathlib import Path
from typing import Any

import pytest

from meridian.lib.core.types import HarnessId
from meridian.lib.launch.process.runner import PrimaryProcessResult, run_harness_process
from meridian.lib.launch.session_links import session_task_link_path
from meridian.lib.platform.launch_gate import ProcessIdentity
from meridian.lib.state.spawn_store import list_spawns
from tests.support.launch import (
    assert_task_cwd_instruction,
    primary_launch_context,
)


@pytest.mark.slow
def test_run_harness_process_black_box_primary_uses_control_root_with_distinct_task_cwd(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    monkeypatch.delenv("MERIDIAN_CHAT_ID", raising=False)
    project_root = tmp_path / "claude-split-root"
    project_root.mkdir(parents=True)
    task_cwd = project_root / ".meridian" / "spawns" / "p-parent"
    task_cwd.mkdir(parents=True)
    launch_context, harness_registry = primary_launch_context(
        monkeypatch,
        project_root=project_root,
        harness_id=HarnessId.CLAUDE,
        model="claude-sonnet-4-5",
        execution_cwd=task_cwd,
    )
    harness_registry.get_subprocess_harness(HarnessId.CLAUDE)
    captured: dict[str, object] = {}

    def fake_run_primary_process_with_capture(
        command: Any,
        cwd: Any,
        env: Any,
        output_log_path: Any,
        process_launcher: Any,
        on_child_started: Any,
        launcher_diagnostics_path: Any,
    ) -> tuple[int, int, None]:
        _ = launcher_diagnostics_path
        _ = command, output_log_path
        captured["cwd"] = cwd
        captured["task_env"] = dict(env).get("MERIDIAN_TASK_DIR")
        captured["chat_env"] = dict(env).get("MERIDIAN_CHAT_ID")
        captured["project_env"] = dict(env).get("MERIDIAN_PROJECT_DIR")
        assert callable(on_child_started)
        on_child_started(ProcessIdentity(4445, 100.0, 4445))
        return PrimaryProcessResult(0, 4445, None)

    outcome = run_harness_process(
        launch_context,
        harness_registry,
        prepared=launch_context.prepared,
        run_primary_process_with_capture_fn=fake_run_primary_process_with_capture,
    )

    assert captured["cwd"] == project_root
    task_link = session_task_link_path(
        Path(launch_context.runtime_root),
        str(captured["chat_env"]),
    )
    assert captured["task_env"] == task_link.as_posix()
    assert captured["project_env"] == project_root.as_posix()
    # The preview has no chat, so its prompt names the launch's own checkout; the
    # run's environment names the per-chat link the session keeps using.
    assert_task_cwd_instruction(
        launch_context.binding.run_params.appended_system_prompt or "",
        task_cwd,
    )
    projected_roots = {path.resolve() for path in launch_context.binding.spec.projected_roots}
    assert task_cwd.resolve() not in projected_roots
    assert outcome.exit_code == 0


def test_keyboard_interrupt_in_black_box_wait_finalizes_cancelled_130(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    context, registry = primary_launch_context(
        monkeypatch, project_root=tmp_path, harness_id=HarnessId.CLAUDE, model="claude-sonnet-4-5"
    )

    def interrupted_child(
        command,
        cwd,
        env,
        output_log_path,
        process_launcher,
        on_child_started,
        launcher_diagnostics_path,
    ):
        _ = command, cwd, env, output_log_path, launcher_diagnostics_path
        on_child_started(ProcessIdentity(446, 100.0, 446))
        raise KeyboardInterrupt

    with pytest.raises(KeyboardInterrupt):
        run_harness_process(
            context,
            registry,
            prepared=context.prepared,
            run_primary_process_with_capture_fn=interrupted_child,
        )
    row = list_spawns(context.runtime_root).records[0]
    assert row.status == "cancelled"
    assert row.terminal.exit_code == 130
