"""File locks serialize spawn allocation, updates, and finalization."""

from pathlib import Path
from typing import TypedDict

from meridian.lib.core.domain import PrimarySessionMetadata, TerminalSpawnStatus
from meridian.lib.spawn.lifecycle import SpawnLifecycleService, SpawnReservation
from meridian.lib.state.launch_lock import LaunchSlot
from meridian.lib.state.spawn.repository import Applied, Declined
from meridian.lib.state.spawn_store import (
    finalize_spawn,
    get_spawn,
    reserve_launch,
    update_spawn,
)
from tests.support.process_race import run_spawn_race_or_skip
from tests.support.state_fixtures import spawn_row, state_root


class _ExecutionUpdatePayload(TypedDict):
    execution_cwd: str
    worker_pid: int


class _HarnessUpdatePayload(TypedDict):
    harness_session_id: str
    claude_config_dir: str


def _reserve_spawn_id_worker(runtime_root_str: str) -> str:
    return str(reserve_launch(Path(runtime_root_str)).spawn_id)


def _concurrent_update_worker(
    runtime_root_str: str,
    spawn_id: str,
    payload: _ExecutionUpdatePayload | _HarnessUpdatePayload,
) -> dict[str, object]:
    runtime_root = Path(runtime_root_str)
    if "worker_pid" in payload:
        update_spawn(
            runtime_root,
            spawn_id,
            execution_cwd=payload["execution_cwd"],
            worker_pid=payload["worker_pid"],
        )
    else:
        update_spawn(
            runtime_root,
            spawn_id,
            harness_session_id=payload["harness_session_id"],
            claude_config_dir=payload["claude_config_dir"],
        )
    row = get_spawn(runtime_root, spawn_id)
    assert row is not None
    return row.model_dump()


def test_cross_process_reserve_spawn_id_returns_unique_contiguous_ids(tmp_path: Path) -> None:
    runtime_root = state_root(tmp_path)
    process_count = 6

    reserved = run_spawn_race_or_skip(
        _reserve_spawn_id_worker,
        [(runtime_root.as_posix(),) for _ in range(process_count)],
    )

    reserved = sorted(reserved)
    assert reserved == [f"p{idx}" for idx in range(1, process_count + 1)]
    assert (runtime_root / "spawn-id-counter").read_text(encoding="utf-8").strip() == "0"


def test_concurrent_update_spawn_preserves_non_overlapping_fields(tmp_path: Path) -> None:
    runtime_root = state_root(tmp_path)
    spawn_id = spawn_row(runtime_root)

    payloads: list[_ExecutionUpdatePayload | _HarnessUpdatePayload] = [
        {"execution_cwd": "/tmp/job", "worker_pid": 101},
        {"harness_session_id": "sess-123", "claude_config_dir": "/tmp/claude"},
    ]
    snapshots = run_spawn_race_or_skip(
        _concurrent_update_worker,
        [(runtime_root.as_posix(), spawn_id, payload) for payload in payloads],
    )
    row = get_spawn(runtime_root, spawn_id)

    assert row is not None
    assert row.execution_cwd == "/tmp/job"
    assert row.worker_pid == 101
    assert row.harness_session_id == "sess-123"
    assert row.claude_config_dir == "/tmp/claude"

    assert any(snapshot["execution_cwd"] == "/tmp/job" for snapshot in snapshots)
    assert any(snapshot["harness_session_id"] == "sess-123" for snapshot in snapshots)


def test_owner_finalize_drops_stale_terminal_write_after_external_winner(tmp_path: Path) -> None:
    runtime_root = state_root(tmp_path)
    service = SpawnLifecycleService(runtime_root)
    with LaunchSlot() as launch_lock:
        spawn_id = service.start(
            SpawnReservation(
                chat_id="c1",
                session_metadata=PrimarySessionMetadata(
                    harness="codex",
                    model="gpt-5.4",
                    agent="coder",
                    agent_path="",
                    skills=(),
                    skill_paths=(),
                ),
                prompt="hello",
            ),
            launch_lock=launch_lock,
        ).spawn_id

    external = finalize_spawn(
        runtime_root,
        spawn_id,
        status="succeeded",
        exit_code=0,
        origin="runner",
        duration_secs=1.0,
    )
    stale_owner = service.finalize(
        spawn_id,
        status="failed",
        exit_code=1,
        origin="launcher",
        error="stale owner",
    )
    row = get_spawn(runtime_root, spawn_id)

    assert isinstance(external, Applied)
    assert isinstance(stale_owner, Declined)
    assert stale_owner.snapshot.status == "succeeded"
    assert row is not None
    assert row.status == "succeeded"
    assert row.terminal is not None
    assert row.terminal.error is None
    assert row.terminal.duration_secs == 1.0

    # A worker that never called start() reads the same winner from disk.
    restarted = SpawnLifecycleService(runtime_root)
    bootstrapped = restarted.bootstrap_from_disk(spawn_id)
    assert bootstrapped is not None
    assert bootstrapped.status == "succeeded"
    assert isinstance(restarted.finalize(spawn_id, "failed", 1, origin="runner"), Declined)
    persisted = get_spawn(runtime_root, spawn_id)
    assert persisted is not None
    assert persisted.terminal is not None
    assert persisted.terminal.duration_secs == 1.0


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
    runtime_root = state_root(tmp_path)
    spawn_id = spawn_row(runtime_root)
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
