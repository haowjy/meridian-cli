"""A native primary's activity: the runtime's turn edges and the runner's writes share one file."""

from __future__ import annotations

from pathlib import Path

import pytest

from meridian.lib.state import spawn_store
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.primary_meta import (
    ActivityState,
    PrimaryMetadata,
    read_primary_metadata,
    record_turn_activity,
    write_native_primary_metadata,
)
from tests.integration.state.conftest import _create_spawn


def _launch(tmp_path: Path) -> LaunchPaths:
    runtime_root, spawn_id = _create_spawn(tmp_path, kind="primary", harness="pi")
    row = spawn_store.get_spawn(runtime_root, spawn_id)
    assert row is not None
    return LaunchPaths.for_row(runtime_root, row)


def _runner_write(launch: LaunchPaths, activity: ActivityState | None) -> None:
    write_native_primary_metadata(
        launch, PrimaryMetadata(managed_backend=False, tui_pid=42, activity=activity)
    )


def _activity(launch: LaunchPaths) -> str | None:
    metadata = read_primary_metadata(launch)
    assert metadata is not None
    return metadata.activity


@pytest.mark.parametrize(
    ("starting", "late_activity", "runner_activity", "expected"),
    [
        pytest.param(True, "turn_active", None, "turn_active", id="tui-start-keeps-reported-turn"),
        pytest.param(True, None, None, None, id="tui-start-clears-starting-without-report"),
        pytest.param(
            False, "turn_active", "finalizing", "finalizing", id="late-report-cannot-reopen"
        ),
    ],
)
def test_runner_activity_preserves_turn_edges(
    tmp_path: Path,
    starting: bool,
    late_activity: ActivityState | None,
    runner_activity: ActivityState | None,
    expected: ActivityState | None,
) -> None:
    launch = _launch(tmp_path)
    if starting:
        _runner_write(launch, "starting")
    if late_activity is not None:
        assert record_turn_activity(launch, late_activity)
    _runner_write(launch, runner_activity)
    if runner_activity == "finalizing":
        assert not record_turn_activity(launch, "idle")
    assert _activity(launch) == expected
