# qa-validated: test-suite-redesign
"""OpenCode projections, managed launch failures, and non-executing primary plans."""

from __future__ import annotations

from pathlib import Path

import pytest

from meridian.lib.core.types import HarnessId
from meridian.lib.harness.projections.project_opencode_streaming import (
    project_opencode_spec_to_session_payload,
)
from meridian.lib.harness.registry import get_default_harness_registry
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.launch.process import runner as runner_module
from meridian.lib.launch.process.primary_attach import (
    PrimaryAttachError,
)
from tests.support.launch import (
    primary_launch_context,
    stub_bundle_request_and_resolve,
    write_minimal_mars_config,
)
from tests.support.launch_paths import launch_paths


def test_opencode_streaming_logs_effort_warning_without_failure(
    caplog: pytest.LogCaptureFixture,
) -> None:
    caplog.set_level("DEBUG")
    payload = project_opencode_spec_to_session_payload(
        ResolvedLaunchSpec(model="google/gemini-2.5-pro", effort="medium")
    )

    assert payload["model"] == {"providerID": "google", "id": "gemini-2.5-pro"}
    assert "effort" not in payload
    assert (
        "OpenCode streaming does not support effort override; ignoring effort=medium" in caplog.text
    )


def test_managed_primary_dryrun_has_one_truthful_structured_plan(
    tmp_path: Path, monkeypatch
) -> None:
    from meridian.cli.primary_launch import PrimaryLaunchOutput
    from meridian.lib.launch import launch_primary
    from meridian.lib.launch.types import LaunchRequest

    monkeypatch.setenv("MERIDIAN_HARNESS_OPENCODE_VERSION", "v1")
    requests = stub_bundle_request_and_resolve(
        monkeypatch, model="google/gemini-2.5-pro", harness=HarnessId.OPENCODE
    )
    write_minimal_mars_config(tmp_path)
    result = launch_primary(
        project_root=tmp_path,
        request=LaunchRequest(model="google/gemini-2.5-pro", harness="opencode", dry_run=True),
        harness_registry=get_default_harness_registry(),
    )
    from meridian.lib.catalog.mars_cli import MarsLocation
    from meridian.lib.launch.bundle_adapter import _build_bundle_command

    assert requests and requests[0].no_refresh_models
    assert "--no-refresh-models" in _build_bundle_command(requests[0], MarsLocation(tmp_path))
    assert result.command == ()
    plan = result.launch_plan
    assert plan is not None
    assert plan.backend_command[:2] == ("opencode", "serve")
    assert plan.attach_command[:2] == ("opencode", "attach")
    assert plan.bootstrap_payload["model"] == {"id": "gemini-2.5-pro", "providerID": "google"}
    assert plan.requested_model == plan.model == "google/gemini-2.5-pro"
    assert plan.native_observations == "unavailable (dry-run)"
    output = PrimaryLaunchOutput(
        message="dry-run", exit_code=0, command=result.command, launch_plan=plan
    )
    assert output.model_dump(mode="json")["command"] == []
    assert "opencode serve" in output.format_text()
    assert "GET /config/providers" in output.format_text()
    assert "Native configuration and actual message model are unavailable" in output.format_text()


def test_project_config_opencode_version_selects_v2_without_env(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from meridian.lib.harness.connections.opencode_connection import OpenCodeConnection
    from meridian.lib.harness.connections.opencode_v2_http import OpenCodeV2Connection

    monkeypatch.delenv("MERIDIAN_HARNESS_OPENCODE_VERSION", raising=False)
    (tmp_path / "meridian.toml").write_text(
        '[project]\nid = "opencode-version-config"\n\n[harness.opencode]\nversion = "v2"\n',
        encoding="utf-8",
    )
    launch_context, _ = primary_launch_context(
        monkeypatch,
        project_root=tmp_path,
        harness_id=HarnessId.OPENCODE,
        model="google/gemini-2.5-pro",
    )
    final_env = launch_context.binding.environment.final_env
    assert final_env["MERIDIAN_HARNESS_OPENCODE_VERSION"] == "v2"

    assert launch_context.binding.spec.opencode_version == "v2"
    selected = OpenCodeConnection()._select(launch_context.binding.spec)
    assert isinstance(selected, OpenCodeV2Connection)


def test_run_primary_attach_preserves_startup_failure_cause(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    class FailingPrimaryAttachLauncher:
        def __init__(self, **_kwargs: object) -> None:
            pass

        async def run(self, **_kwargs: object) -> object:
            raise TimeoutError("OpenCode session endpoint did not become ready within 12.0s")

    monkeypatch.setattr(runner_module, "PrimaryAttachLauncher", FailingPrimaryAttachLauncher)

    with pytest.raises(PrimaryAttachError) as exc_info:
        runner_module.run_primary_attach(
            harness_id=HarnessId.OPENCODE,
            launch=launch_paths(tmp_path, "p-timeout-cause"),
            control_root=tmp_path,
            task_cwd=tmp_path,
            env={},
            spec=ResolvedLaunchSpec(),
            process_launcher=lambda **_kwargs: (1, None),
        )

    assert str(exc_info.value) == ("OpenCode session endpoint did not become ready within 12.0s")
    assert isinstance(exc_info.value.__cause__, TimeoutError)
