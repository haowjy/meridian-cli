"""CLI contracts for commands whose JSON output has a curated projection."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import pytest

from meridian.lib.ops.work_lifecycle import WorkStartInput, work_start_sync
from meridian.lib.state import spawn_store
from meridian.lib.state.history_index import HistoryIndex
from tests.conftest import posix_only
from tests.support.cli import fake_harness_project, run_meridian_in_process, run_meridian_subprocess
from tests.support.launch_paths import launch_paths
from tests.support.process_observation import HANG_GUARD
from tests.support.runtime_corpus import runtime_root_for

_NOISY_KEYS = {
    "stdout",
    "stderr",
    "harness_session_id",
    "report_body",
    "report_path",
    "log_path",
}


@pytest.fixture
def cli_project(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> tuple[Path, dict[str, str], Path]:
    project, env = fake_harness_project(tmp_path, monkeypatch, "codex")
    return project, env, runtime_root_for(project)


def _run_json(
    project_root: Path,
    env: dict[str, str],
    *args: str,
    subprocess_: bool = False,
) -> dict[str, Any]:
    run = run_meridian_subprocess if subprocess_ else run_meridian_in_process
    result = run(project_root, env, "--format", "json", *args)
    assert result.returncode == 0, result.stderr
    payload = json.loads(result.stdout)
    assert isinstance(payload, dict)
    return payload


def _run_default_json(project_root: Path, env: dict[str, str], *args: str) -> dict[str, Any]:
    result = run_meridian_subprocess(project_root, env, *args)
    assert result.returncode == 0, result.stderr
    payload = json.loads(result.stdout)
    assert isinstance(payload, dict)
    return payload


def _assert_noisy_keys_absent(payload: object) -> None:
    if isinstance(payload, dict):
        assert _NOISY_KEYS.isdisjoint(payload)
        for value in payload.values():
            _assert_noisy_keys_absent(value)
    elif isinstance(payload, list):
        for value in payload:
            _assert_noisy_keys_absent(value)


def _seed_terminal_spawn(
    runtime_root: Path,
    project_root: Path,
    *,
    spawn_id: str = "p1",
) -> None:
    spawn_store.start_spawn(
        runtime_root,
        spawn_id=spawn_id,
        chat_id="c1",
        model="gpt-5.4",
        agent="implementer",
        harness="codex",
        kind="primary",
        prompt="Implement sparse JSON.",
        desc="Sparse JSON",
        work_id="sparse-json",
        harness_session_id="internal-session-id",
        task_cwd=project_root.as_posix(),
    )
    spawn_store.finalize_spawn(
        runtime_root,
        spawn_id,
        "succeeded",
        0,
        origin="runner",
        duration_secs=1.25,
    )
    report_path = launch_paths(runtime_root, spawn_id).report
    report_path.write_text("Completed the sparse JSON projection.\n", encoding="utf-8")


def _seed_work_spawn(runtime_root: Path, project_root: Path) -> None:
    spawn_store.start_spawn(
        runtime_root,
        spawn_id="p2",
        chat_id="c2",
        model="gpt-5.4",
        agent="implementer",
        harness="codex",
        prompt="Implement sparse JSON.",
        desc="Sparse JSON",
        work_id="sparse-json",
        task_cwd=project_root.as_posix(),
    )
    spawn_store.finalize_spawn(
        runtime_root,
        "p2",
        "succeeded",
        0,
        origin="runner",
        duration_secs=1.25,
    )


@pytest.mark.integration
@posix_only
def test_spawn_create_json_contract(
    cli_project: tuple[Path, dict[str, str], Path],
) -> None:
    project_root, env, _ = cli_project
    payload = _run_json(
        project_root,
        env,
        "--harness",
        "codex",
        "spawn",
        "--agent",
        "",
        "--background",
        "--dry-run",
        "Inspect the projection.",
        subprocess_=True,
    )

    assert {"status", "model", "harness_id", "composed_prompt"} <= payload.keys()
    _assert_noisy_keys_absent(payload)


@pytest.mark.integration
@posix_only
@pytest.mark.parametrize(
    ("args", "ids", "subprocess_"),
    [
        pytest.param(("show", "p1"), ("p1",), True, id="show"),
        pytest.param(("show", "p1", "p2"), ("p1", "p2"), True, id="show-multiple"),
        pytest.param(("status", "p1"), ("p1",), False, id="status"),
    ],
)
def test_spawn_summary_projection(
    cli_project: tuple[Path, dict[str, str], Path],
    args: tuple[str, ...],
    ids: tuple[str, ...],
    subprocess_: bool,
) -> None:
    project_root, env, runtime_root = cli_project
    for spawn_id in ids:
        _seed_terminal_spawn(runtime_root, project_root, spawn_id=spawn_id)

    run = run_meridian_subprocess if subprocess_ else run_meridian_in_process
    result = run(project_root, env, "--format", "json", "spawn", *args)
    assert result.returncode == 0, result.stderr
    payload = json.loads(result.stdout)

    # One ID prints an object; several print a list in the order asked.
    rows = payload if len(ids) > 1 else [payload]
    assert all(isinstance(row, dict) for row in rows)
    assert tuple(row["spawn_id"] for row in rows) == ids
    for row in rows:
        assert {"spawn_id", "status", "model", "harness", "report_summary"} <= row.keys()
    _assert_noisy_keys_absent(payload)


@pytest.mark.integration
@posix_only
def test_spawn_show_full_adds_the_report_body(
    cli_project: tuple[Path, dict[str, str], Path],
) -> None:
    project_root, env, runtime_root = cli_project
    _seed_terminal_spawn(runtime_root, project_root)

    payload = _run_json(project_root, env, "spawn", "show", "p1", "--full")

    assert payload["report_body"] == "Completed the sparse JSON projection."


@pytest.mark.integration
@posix_only
def test_spawn_wait_json_contract(
    cli_project: tuple[Path, dict[str, str], Path],
) -> None:
    project_root, env, runtime_root = cli_project
    _seed_terminal_spawn(runtime_root, project_root)

    payload = _run_json(project_root, env, "spawn", "wait", "p1", subprocess_=True)

    assert {
        "total_runs",
        "succeeded_runs",
        "failed_runs",
        "cancelled_runs",
        "timed_out_runs",
        "any_failed",
        "spawns",
        "owed_spawns",
        "since_started_spawns",
    } <= payload.keys()
    assert {"spawn_id", "status", "model", "harness"} <= payload["spawns"][0].keys()
    _assert_noisy_keys_absent(payload)


@pytest.mark.integration
@posix_only
def test_spawn_collect_and_ack_json_contract(
    cli_project: tuple[Path, dict[str, str], Path],
) -> None:
    project_root, env, runtime_root = cli_project
    spawn_store.start_spawn(
        runtime_root,
        spawn_id="p1",
        chat_id="c-owed",
        model="claude-haiku-5-5",
        agent="primary",
        harness="claude",
        kind="primary",
        prompt="Coordinate work.",
        launch_mode="foreground",
    )
    spawn_store.finalize_spawn(runtime_root, "p1", "succeeded", 0, origin="runner")
    spawn_store.start_spawn(
        runtime_root,
        spawn_id="p2",
        chat_id="c9012",
        owner_chat_id="c-owed",
        parent_id="p1",
        model="claude-haiku-5-5",
        agent="coder",
        harness="claude",
        prompt="Report a result.",
        launch_mode="background",
    )
    spawn_store.finalize_spawn(runtime_root, "p2", "succeeded", 0, origin="runner")
    launch_paths(runtime_root, "p2").report.write_text(
        "Delivered from the child.\n",
        encoding="utf-8",
    )
    spawn_store.start_spawn(
        runtime_root,
        spawn_id="p3",
        chat_id="c-child-2",
        owner_chat_id="c-owed",
        parent_id="p1",
        model="claude-haiku-5-5",
        agent="coder",
        harness="claude",
        prompt="Report another result.",
        launch_mode="background",
    )
    spawn_store.finalize_spawn(runtime_root, "p3", "failed", 1, origin="runner")
    launch_paths(runtime_root, "p3").report.write_text(
        "Another delivered child report.\n",
        encoding="utf-8",
    )
    env.update({"MERIDIAN_CHAT_ID": "c-owed", "MERIDIAN_SPAWN_ID": "p1"})

    delivered = _run_default_json(project_root, env, "spawn", "collect")
    assert set(delivered) == {"kind", "ids", "text"}
    assert delivered["kind"] == "delivery"
    assert set(delivered["ids"]) == {"p2", "p3"}
    assert "p2 succeeded" in delivered["text"]
    assert "Worker: claude-haiku-5-5 (claude)" in delivered["text"]
    assert "Delivered from the child." not in delivered["text"]
    assert "meridian spawn show p2" in delivered["text"]
    assert "meridian spawn show p3" in delivered["text"]

    acked = _run_default_json(project_root, env, "spawn", "ack", "p2")
    assert acked == {"acked": ["p2"]}

    fetched_text = run_meridian_in_process(
        project_root, env, "--format", "text", "spawn", "wait", "--no-observe"
    )
    assert fetched_text.returncode == 0, fetched_text.stderr
    assert fetched_text.stdout.strip() == (
        "p3 failed (exit 1)\nWorker: claude-haiku-5-5 (claude)\n"
        "If the model or its harness is the problem (quota, outage, sign-in, won't start): "
        "meridian spawn subagents coder\nmeridian spawn show p3"
    )

    fetched_json = _run_json(
        project_root,
        env,
        "spawn",
        "wait",
        "--no-observe",
        "--full",
    )
    assert fetched_json["spawns"] == []
    assert fetched_json["since_started_spawns"] == []
    assert fetched_json["owed_spawns"][0]["report_summary"] == ("Another delivered child report.")
    assert "report_body" not in fetched_json
    assert "report_body" not in fetched_json["owed_spawns"][0]
    assert fetched_json["total_runs"] == 0
    assert not fetched_json["any_failed"]

    waited = _run_json(project_root, env, "spawn", "wait", "--full")
    assert waited["spawns"] == []
    assert waited["since_started_spawns"] == []
    assert [spawn["spawn_id"] for spawn in waited["owed_spawns"]] == ["p3"]
    assert "report_body" not in waited
    assert "report_body" not in waited["owed_spawns"][0]
    assert waited["total_runs"] == 0
    assert not waited["any_failed"]
    assert _run_json(project_root, env, "spawn", "wait")["total_runs"] == 0
    assert _run_default_json(project_root, env, "spawn", "collect") == {
        "kind": "empty",
        "ids": [],
        "text": "",
    }


@pytest.mark.integration
@posix_only
def test_work_show_json_contract(
    cli_project: tuple[Path, dict[str, str], Path],
    live_launches,
) -> None:
    project_root, env, runtime_root = cli_project
    work_start_sync(
        WorkStartInput(
            label="sparse-json",
            description="Project noisy output.",
            goal="Keep the useful summary.",
            project_root=project_root.as_posix(),
        )
    )
    _seed_work_spawn(runtime_root, project_root)
    spawn_store.start_spawn(
        runtime_root,
        launch_lock=live_launches(),
        spawn_id="p3",
        chat_id="c3",
        model="claude-sonnet-5-5",
        agent="implementer",
        harness="codex",
        prompt="Still working on sparse JSON.",
        desc="Sparse JSON running",
        work_id="sparse-json",
        task_cwd=project_root.as_posix(),
    )

    HistoryIndex(runtime_root).rebuild(timeout=HANG_GUARD)
    payload = _run_json(project_root, env, "work", "show", "sparse-json", subprocess_=True)

    assert {
        "name",
        "status",
        "goal",
        "description",
        "created_at",
        "work_dir",
        "task_dir",
        "spawns",
        "spawn_counts",
        "sessions",
    } <= payload.keys()
    assert len(payload["spawns"]) == 1
    assert set(payload["spawns"][0]) == {"id", "status", "model", "desc"}
    assert payload["spawns"][0]["status"] == "running"
    assert payload["spawn_counts"] == {"running": 1, "succeeded": 1}
    assert {"worktree_path", "worktree_exists", "worktree_pending"}.isdisjoint(payload)
    _assert_noisy_keys_absent(payload)


@pytest.mark.integration
@posix_only
def test_hooks_run_json_contract(
    cli_project: tuple[Path, dict[str, str], Path],
) -> None:
    project_root, env, _ = cli_project
    with (Path(env["MERIDIAN_HOME"]) / "config.toml").open("a", encoding="utf-8") as config:
        config.write(
            "[[hooks]]\n"
            'name = "projection-test"\n'
            'event = "spawn.finished"\n'
            'command = "printf hook-output; printf hook-error >&2"\n'
        )

    payload = _run_json(project_root, env, "hooks", "run", "projection-test", subprocess_=True)

    assert {
        "hook",
        "event",
        "outcome",
        "success",
        "skipped",
        "skip_reason",
        "warning",
        "error",
        "exit_code",
        "duration_ms",
    } <= payload.keys()
    assert "identity_created" not in payload
    _assert_noisy_keys_absent(payload)

    with_output = _run_json(
        project_root,
        env,
        "hooks",
        "run",
        "projection-test",
        "--verbose",
    )
    assert with_output["stdout"] == "hook-output"
    assert with_output["stderr"] == "hook-error"
