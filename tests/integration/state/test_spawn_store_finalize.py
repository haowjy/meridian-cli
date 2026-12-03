# qa-validated: test-suite-redesign

"""Cross-process finalization must persist exactly one terminal result."""

from __future__ import annotations

from pathlib import Path

from meridian.lib.core.domain import TerminalSpawnStatus
from meridian.lib.state.spawn.repository import Applied
from meridian.lib.state.spawn_store import (
    finalize_spawn,
    get_spawn,
    start_spawn,
)
from tests.support.process_race import run_spawn_race_or_skip


def _state_root(tmp_path: Path) -> Path:
    state_dir = tmp_path / ".meridian"
    state_dir.mkdir(parents=True, exist_ok=True)
    return state_dir


def _start_test_spawn(runtime_root: Path) -> str:
    return str(
        start_spawn(
            runtime_root,
            chat_id="c1",
            model="gpt-5.4",
            agent="coder",
            harness="codex",
            prompt="hello",
        ).spawn_id
    )


def _finalize_spawn_worker(
    runtime_root_str: str,
    spawn_id: str,
    status: TerminalSpawnStatus,
    exit_code: int,
    duration_secs: float,
) -> tuple[bool, bool]:
    outcome = finalize_spawn(
        Path(runtime_root_str),
        spawn_id,
        status=status,
        exit_code=exit_code,
        origin="runner",
        duration_secs=duration_secs,
    )
    return (
        isinstance(outcome, Applied),
        isinstance(outcome, Applied)
        and outcome.before.status not in {"succeeded", "failed", "cancelled", "timed_out"},
    )


def test_cross_process_authoritative_finalizers_persist_one_winner(
    tmp_path: Path,
) -> None:
    """CR2.1: file-lock winner semantics hold across processes, not just threads."""
    runtime_root = _state_root(tmp_path)
    spawn_id = _start_test_spawn(runtime_root)
    outcomes = run_spawn_race_or_skip(
        _finalize_spawn_worker,
        [
            (runtime_root.as_posix(), spawn_id, "succeeded", 0, 10.0),
            (runtime_root.as_posix(), spawn_id, "failed", 1, 99.0),
        ],
    )
    row = get_spawn(runtime_root, spawn_id)

    assert sorted(outcomes) == [(False, False), (True, True)]
    assert row is not None
    assert row.status in {"succeeded", "failed"}
    assert row.terminal is not None
    assert row.terminal.duration_secs in {10.0, 99.0}
