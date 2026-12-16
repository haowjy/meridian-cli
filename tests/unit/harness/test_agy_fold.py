from pathlib import Path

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
    fold.bind_launch(_auto_spec())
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


def test_agy_auto_stderr_fallback_emits_warning(tmp_path: Path) -> None:
    stderr_log = tmp_path / "stderr.log"
    stderr_log.write_text(
        "warning: --mode auto is not available for this account; continuing in the default mode.\n",
        encoding="utf-8",
    )

    fold = AGY_EXTRACTOR.create_fold()
    fold.bind_launch(_auto_spec())
    fold.fold_stderr_log(stderr_log)

    assert len(fold.facts.warnings) == 1
    warning = fold.facts.warnings[0]
    assert "default mode" in warning
    assert "allow list" in warning
    assert "--mode auto is not available for this account" in warning


def test_agy_auto_stderr_fallback_ignored_when_not_auto(tmp_path: Path) -> None:
    stderr_log = tmp_path / "stderr.log"
    stderr_log.write_text(
        "warning: --mode auto is not available for this account; continuing in the default mode.\n",
        encoding="utf-8",
    )

    fold = AGY_EXTRACTOR.create_fold()
    fold.bind_launch(ResolvedLaunchSpec(harness=HarnessId.AGY))
    fold.fold_stderr_log(stderr_log)

    assert fold.facts.warnings == []
