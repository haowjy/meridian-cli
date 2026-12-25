from pathlib import Path

import pytest

from meridian.lib.core.permission_policy import PermissionPolicy
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.agy.events import AGY_EXTRACTOR
from meridian.lib.harness.connections.base import RawHarnessEvent
from meridian.lib.launch.launch_types import ResolvedLaunchSpec


def _auto_spec() -> ResolvedLaunchSpec:
    return ResolvedLaunchSpec(
        harness=HarnessId.AGY,
        permission_policy=PermissionPolicy(approval="auto"),
    )


def test_agy_auto_init_request_review_emits_no_warning() -> None:
    fold = AGY_EXTRACTOR.create_fold()
    fold.bind_launch(_auto_spec(), env={}, cwd=Path("/"))
    fold(
        RawHarnessEvent(
            harness_id="agy",
            event_type="init",
            payload={
                "event": "init",
                "init": {
                    "model": "gemini-3.8-flash",
                    "cwd": "/tmp/project",
                    "tools": ["run_command", "read_file"],
                    "permission_mode": "request-review",
                },
            },
        )
    )

    assert fold.facts.warnings == []


@pytest.mark.parametrize(
    ("stderr_line", "expected_reason"),
    [
        (
            "warning: --mode auto is not available for this account; "
            "continuing in the default mode.\n",
            "not available for this account",
        ),
        (
            "warning: --mode auto is not available: disabled by admin policy; "
            "continuing in the default mode.\n",
            "not available: disabled by admin policy",
        ),
        (
            "warning: --mode auto is not available because the terminal sandbox is unavailable; "
            "continuing in the default mode.\n",
            "not available because the terminal sandbox is unavailable",
        ),
        (
            "warning: --mode auto is not supported in print mode; "
            "continuing in the default mode.\n",
            "not supported in print mode",
        ),
    ],
)
def test_agy_auto_stderr_fallback_emits_warning(
    tmp_path: Path, stderr_line: str, expected_reason: str
) -> None:
    stderr_log = tmp_path / "stderr.log"
    stderr_log.write_text(stderr_line, encoding="utf-8")

    fold = AGY_EXTRACTOR.create_fold()
    fold.bind_launch(_auto_spec(), env={}, cwd=Path("/"))
    fold.fold_stderr_log(stderr_log)

    assert fold.facts.warnings == [
        f"agy ran in default mode, not --mode auto ({expected_reason}): "
        "tools outside agy's allow list are refused headless"
    ]


def test_agy_auto_stderr_fallback_ignored_when_not_auto(tmp_path: Path) -> None:
    stderr_log = tmp_path / "stderr.log"
    stderr_log.write_text(
        "warning: --mode auto is not available for this account; continuing in the default mode.\n",
        encoding="utf-8",
    )

    fold = AGY_EXTRACTOR.create_fold()
    fold.bind_launch(ResolvedLaunchSpec(harness=HarnessId.AGY), env={}, cwd=Path("/"))
    fold.fold_stderr_log(stderr_log)

    assert fold.facts.warnings == []
