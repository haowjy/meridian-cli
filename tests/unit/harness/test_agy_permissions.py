"""agy permission projection and report for sandbox, network, and rule handling."""

from __future__ import annotations

import json
from typing import TYPE_CHECKING

from meridian.lib.core.permission_policy import Allow, Host, Hosts, PermissionPolicy
from meridian.lib.core.tools import ToolAction, ToolRule
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.agy import permissions as agy_permissions
from meridian.lib.harness.agy.adapter import (
    AgyLaunchSpec,
    agy_permission_report,
    project_agy_spec_to_cli_args,
)
from meridian.lib.harness.agy.permissions import compile_agy_permissions

if TYPE_CHECKING:
    from pathlib import Path

    import pytest


def _rule(action: ToolAction, permission: str, *, pattern: str = "git reset") -> ToolRule:
    return ToolRule(
        capability="bash",
        native=("run_command",),
        action=action,
        pattern=pattern,
        native_permission=(permission,),
    )


def _spec(
    policy: PermissionPolicy,
    *,
    interactive: bool = False,
    extra_args: tuple[str, ...] = (),
) -> AgyLaunchSpec:
    return AgyLaunchSpec(
        harness=HarnessId.AGY,
        permission_policy=policy,
        interactive=interactive,
        extra_args=extra_args,
    )


def _bind(spec: AgyLaunchSpec, cwd: Path) -> AgyLaunchSpec:
    compiled = compile_agy_permissions(spec, cwd)
    return spec.model_copy(update={"permissions": compiled, "extra_args": compiled.extra_args})


def _report_by_element(spec: AgyLaunchSpec) -> dict[str, tuple[str, str]]:
    return {line.element: (line.status, line.note) for line in agy_permission_report(spec)}


def test_danger_full_access_default_approval_emits_tool_permission_only(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    def _must_not_read() -> Path:
        raise AssertionError("settings.json should not be read when no rules are carried")

    monkeypatch.setattr(agy_permissions, "user_settings_path", _must_not_read)
    spec = _bind(
        _spec(PermissionPolicy(sandbox="danger-full-access", approval="default")),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.unsandboxed is True
    assert spec.permissions.settings == '{"toolPermission":"always-proceed"}'
    assert "permissions" not in json.loads(spec.permissions.settings)

    report = _report_by_element(spec)
    assert report["sandbox: danger-full-access"][0] == "partial"
    assert "toolPermission=always-proceed" in report["sandbox: danger-full-access"][1]
    assert report["network: allow"][0] == "native"


def test_danger_full_access_default_approval_merges_deny_and_user_settings(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    user_settings = tmp_path / "settings.json"
    user_settings.write_text(json.dumps({"permissions": {"deny": ["command(rm -rf /)"]}}))
    monkeypatch.setattr(agy_permissions, "user_settings_path", lambda: user_settings)

    spec = _bind(
        _spec(
            PermissionPolicy(
                sandbox="danger-full-access",
                approval="default",
                rules=(_rule("deny", "command(git reset --hard)", pattern="git reset --hard"),),
            ),
            extra_args=("--settings", '{"customKey":true}'),
        ),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.unsandboxed is True
    assert spec.permissions.settings is not None
    payload = json.loads(spec.permissions.settings)
    assert payload == {
        "customKey": True,
        "permissions": {"deny": ["command(rm -rf /)", "command(git reset --hard)"]},
        "toolPermission": "always-proceed",
    }


def test_danger_full_access_default_approval_unreadable_user_settings(
    tmp_path: Path,
) -> None:
    spec = _bind(
        _spec(
            PermissionPolicy(sandbox="danger-full-access", approval="default"),
            extra_args=("--settings", "{bad json"),
        ),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.unsandboxed is False
    assert spec.permissions.settings == "{bad json"

    report = _report_by_element(spec)
    assert report["agy --settings"][0] == "partial"
    assert "toolPermission=always-proceed" in report["agy --settings"][1]
    assert "rules" not in report["agy --settings"][1]
    assert report["sandbox: danger-full-access"][0] == "unsupported"
    assert report["network: allow"][0] == "unsupported"


def test_danger_full_access_default_approval_ask_rules(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(agy_permissions, "user_settings_path", lambda: tmp_path / "missing.json")
    ask = _rule("ask", "command(git push)", pattern="git push")

    interactive = _bind(
        _spec(
            PermissionPolicy(
                sandbox="danger-full-access",
                approval="default",
                rules=(ask,),
            ),
            interactive=True,
        ),
        tmp_path,
    )
    assert interactive.permissions is not None
    assert interactive.permissions.settings == '{"toolPermission":"always-proceed"}'
    interactive_report = _report_by_element(interactive)
    assert interactive_report["tools: bash(git push) = ask"] == (
        "unsupported",
        "agy ignores ask rules under toolPermission: always-proceed",
    )

    headless = _bind(
        _spec(
            PermissionPolicy(
                sandbox="danger-full-access",
                approval="default",
                rules=(ask,),
            ),
            interactive=False,
        ),
        tmp_path,
    )
    assert headless.permissions is not None
    assert headless.permissions.settings is not None
    assert json.loads(headless.permissions.settings) == {
        "permissions": {"deny": ["command(git push)"]},
        "toolPermission": "always-proceed",
    }
    headless_report = _report_by_element(headless)
    assert headless_report["tools: bash(git push) = ask"][0] == "partial"


def test_danger_full_access_never_approval_uses_skip_permissions(tmp_path: Path) -> None:
    spec = _bind(
        _spec(PermissionPolicy(sandbox="danger-full-access", approval="never")),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.settings is None
    assert spec.permissions.unsandboxed is True
    argv = project_agy_spec_to_cli_args(spec, base_command=("agy",))
    assert argv == ["agy", "--dangerously-skip-permissions"]

    report = _report_by_element(spec)
    assert report["approval: never"][0] == "native"
    assert report["sandbox: danger-full-access"][0] == "native"
    assert report["network: allow"][0] == "native"


def test_danger_full_access_headless_auto_uses_always_proceed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """kb-lead / subagent shape: headless danger-full-access + auto overrides --mode auto."""

    def _must_not_read() -> Path:
        raise AssertionError("settings.json should not be read when no rules are carried")

    monkeypatch.setattr(agy_permissions, "user_settings_path", _must_not_read)
    spec = _bind(
        _spec(
            PermissionPolicy(sandbox="danger-full-access", approval="auto", network=Allow()),
            interactive=False,
        ),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.unsandboxed is True
    assert spec.permissions.settings == '{"toolPermission":"always-proceed"}'
    argv = project_agy_spec_to_cli_args(spec, base_command=("agy",))
    assert "--mode" not in argv
    assert "--sandbox" not in argv
    assert argv == ["agy", "--settings", '{"toolPermission":"always-proceed"}']

    report = _report_by_element(spec)
    assert report["approval: auto"][0] == "unsupported"
    assert "--mode auto" in report["approval: auto"][1]
    assert report["sandbox: danger-full-access"][0] == "partial"
    assert report["network: allow"][0] == "native"


def test_danger_full_access_interactive_auto_keeps_sandbox(tmp_path: Path) -> None:
    spec = _bind(
        _spec(
            PermissionPolicy(sandbox="danger-full-access", approval="auto", network=Allow()),
            interactive=True,
        ),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.settings is None
    assert spec.permissions.unsandboxed is False
    argv = project_agy_spec_to_cli_args(spec, base_command=("agy",))
    assert argv == ["agy", "--mode", "auto"]

    report = _report_by_element(spec)
    assert report["approval: auto"][0] == "native"
    assert report["sandbox: danger-full-access"][0] == "unsupported"
    assert report["network: allow"][0] == "unsupported"


def test_read_only_headless_default_uses_proceed_in_sandbox(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """explorer / cold-reader / prompt-reviewer shape: headless read-only + default + deny net."""

    def _must_not_read() -> Path:
        raise AssertionError("settings.json should not be read when no rules are carried")

    monkeypatch.setattr(agy_permissions, "user_settings_path", _must_not_read)
    spec = _bind(
        _spec(
            PermissionPolicy(sandbox="read-only", approval="default", network=Hosts()),
            interactive=False,
        ),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.unsandboxed is False
    assert spec.permissions.settings == '{"toolPermission":"proceed-in-sandbox"}'
    argv = project_agy_spec_to_cli_args(spec, base_command=("agy",))
    assert argv == ["agy", "--sandbox", "--settings", '{"toolPermission":"proceed-in-sandbox"}']

    report = _report_by_element(spec)
    assert report["sandbox: read-only"][0] == "partial"
    assert "proceed-in-sandbox" in report["sandbox: read-only"][1]
    assert report["network: deny"][0] == "partial"


def test_read_only_interactive_default_omits_proceed_in_sandbox(tmp_path: Path) -> None:
    spec = _bind(
        _spec(
            PermissionPolicy(sandbox="read-only", approval="default", network=Hosts()),
            interactive=True,
        ),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.unsandboxed is False
    assert spec.permissions.settings is None
    argv = project_agy_spec_to_cli_args(spec, base_command=("agy",))
    assert argv == ["agy", "--sandbox"]

    report = _report_by_element(spec)
    assert report["sandbox: read-only"][0] == "partial"
    assert "proceed-in-sandbox" not in report["sandbox: read-only"][1]
    assert report["network: deny"][0] == "partial"


def test_danger_full_access_keeps_users_tool_permission(tmp_path: Path) -> None:
    spec = _bind(
        _spec(
            PermissionPolicy(sandbox="danger-full-access", approval="default"),
            extra_args=("--settings", '{"toolPermission":"strict"}'),
        ),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.settings == '{"toolPermission":"strict"}'
    assert spec.permissions.unsandboxed is False
    report = _report_by_element(spec)
    assert report["sandbox: danger-full-access"][0] == "unsupported"
    assert report["network: allow"][0] == "unsupported"


def test_sandboxed_deny_only_hosts_is_partial(tmp_path: Path) -> None:
    network = Hosts(deny=frozenset({Host("example.com")}))
    spec = _bind(_spec(PermissionPolicy(sandbox="workspace-write", network=network)), tmp_path)
    assert _report_by_element(spec)["network: deny (deny=1 [example.com])"][0] == "partial"


def test_workspace_write_network_allow_default_approval_unsandboxes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    def _must_not_read() -> Path:
        raise AssertionError("settings.json should not be read when no rules are carried")

    monkeypatch.setattr(agy_permissions, "user_settings_path", _must_not_read)
    spec = _bind(
        _spec(PermissionPolicy(sandbox="workspace-write", approval="default", network=Allow())),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.unsandboxed is True
    assert spec.permissions.settings == '{"toolPermission":"always-proceed"}'
    assert "permissions" not in json.loads(spec.permissions.settings)
    argv = project_agy_spec_to_cli_args(spec, base_command=("agy",))
    assert "--sandbox" not in argv
    assert "--settings" in argv

    report_lines = agy_permission_report(spec)
    assert [line.element for line in report_lines].count("sandbox: workspace-write") == 1
    assert [line.element for line in report_lines].count("network: allow") == 1
    report = {line.element: (line.status, line.note) for line in report_lines}
    assert report["sandbox: workspace-write"][0] == "unsupported"
    assert "toolPermission=always-proceed" in report["sandbox: workspace-write"][1]
    assert report["network: allow"][0] == "native"


def test_workspace_write_network_allow_default_approval_with_deny_and_ask(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(agy_permissions, "user_settings_path", lambda: tmp_path / "missing.json")
    deny = _rule("deny", "command(git reset --hard)", pattern="git reset --hard")
    ask = _rule("ask", "command(git push)", pattern="git push")

    spec = _bind(
        _spec(
            PermissionPolicy(
                sandbox="workspace-write",
                approval="default",
                network=Allow(),
                rules=(deny, ask),
            ),
            interactive=False,
        ),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.unsandboxed is True
    assert spec.permissions.settings is not None
    assert json.loads(spec.permissions.settings) == {
        "permissions": {"deny": ["command(git reset --hard)", "command(git push)"]},
        "toolPermission": "always-proceed",
    }
    assert "--sandbox" not in project_agy_spec_to_cli_args(spec, base_command=("agy",))
    report = _report_by_element(spec)
    assert report["tools: bash(git push) = ask"][0] == "partial"
    assert report["sandbox: workspace-write"][0] == "unsupported"
    assert report["network: allow"][0] == "native"


def test_workspace_write_network_allow_keeps_users_tool_permission(tmp_path: Path) -> None:
    spec = _bind(
        _spec(
            PermissionPolicy(sandbox="workspace-write", approval="default", network=Allow()),
            extra_args=("--settings", '{"toolPermission":"strict"}'),
        ),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.settings == '{"toolPermission":"strict"}'
    assert spec.permissions.unsandboxed is False
    assert "--sandbox" in project_agy_spec_to_cli_args(spec, base_command=("agy",))

    report_lines = agy_permission_report(spec)
    assert [line.element for line in report_lines].count("sandbox: workspace-write") == 1
    assert [line.element for line in report_lines].count("network: allow") == 1
    report = {line.element: (line.status, line.note) for line in report_lines}
    assert report["sandbox: workspace-write"][0] == "partial"
    assert report["network: allow"][0] == "unsupported"
    assert report["agy --settings"][0] == "partial"
    assert "toolPermission=strict" in report["agy --settings"][1]


def test_workspace_write_network_allow_unreadable_user_settings(tmp_path: Path) -> None:
    spec = _bind(
        _spec(
            PermissionPolicy(sandbox="workspace-write", approval="default", network=Allow()),
            extra_args=("--settings", "{bad json"),
        ),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.unsandboxed is False
    assert "--sandbox" in project_agy_spec_to_cli_args(spec, base_command=("agy",))

    report_lines = agy_permission_report(spec)
    assert [line.element for line in report_lines].count("sandbox: workspace-write") == 1
    assert [line.element for line in report_lines].count("network: allow") == 1
    report = {line.element: (line.status, line.note) for line in report_lines}
    assert report["sandbox: workspace-write"][0] == "partial"
    assert report["network: allow"][0] == "unsupported"
    assert report["agy --settings"][0] == "partial"
    assert "toolPermission=always-proceed" in report["agy --settings"][1]


def test_workspace_write_network_allow_headless_auto_uses_always_proceed(tmp_path: Path) -> None:
    spec = _bind(
        _spec(
            PermissionPolicy(sandbox="workspace-write", approval="auto", network=Allow()),
            interactive=False,
        ),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.unsandboxed is True
    assert spec.permissions.settings == '{"toolPermission":"always-proceed"}'
    argv = project_agy_spec_to_cli_args(spec, base_command=("agy",))
    assert argv == ["agy", "--settings", '{"toolPermission":"always-proceed"}']

    report = _report_by_element(spec)
    assert report["approval: auto"][0] == "unsupported"
    assert report["sandbox: workspace-write"][0] == "unsupported"
    assert report["network: allow"][0] == "native"


def test_workspace_write_network_allow_interactive_auto_keeps_sandbox(tmp_path: Path) -> None:
    spec = _bind(
        _spec(
            PermissionPolicy(sandbox="workspace-write", approval="auto", network=Allow()),
            interactive=True,
        ),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.unsandboxed is False
    assert spec.permissions.settings is None
    argv = project_agy_spec_to_cli_args(spec, base_command=("agy",))
    assert argv == ["agy", "--mode", "auto", "--sandbox"]

    report = _report_by_element(spec)
    assert report["approval: auto"][0] == "native"
    assert report["sandbox: workspace-write"][0] == "partial"
    assert report["network: allow"][0] == "unsupported"


def test_workspace_write_network_allow_never_approval_omits_sandbox(tmp_path: Path) -> None:
    spec = _bind(
        _spec(PermissionPolicy(sandbox="workspace-write", approval="never", network=Allow())),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.unsandboxed is True
    assert spec.permissions.settings is None
    argv = project_agy_spec_to_cli_args(spec, base_command=("agy",))
    assert argv == ["agy", "--dangerously-skip-permissions"]

    report_lines = agy_permission_report(spec)
    assert [line.element for line in report_lines].count("sandbox: workspace-write") == 1
    assert [line.element for line in report_lines].count("network: allow") == 1
    report = {line.element: (line.status, line.note) for line in report_lines}
    assert report["sandbox: workspace-write"][0] == "unsupported"
    assert "--dangerously-skip-permissions" in report["sandbox: workspace-write"][1]
    assert report["network: allow"][0] == "native"


def test_hosts_allowlist_unsandboxes_and_reports_both_unsupported(tmp_path: Path) -> None:
    network = Hosts(allow=frozenset({Host("example.com")}))
    spec = _bind(
        _spec(PermissionPolicy(sandbox="workspace-write", approval="default", network=network)),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.unsandboxed is True
    assert spec.permissions.settings == '{"toolPermission":"always-proceed"}'
    argv = project_agy_spec_to_cli_args(spec, base_command=("agy",))
    assert "--sandbox" not in argv

    report = _report_by_element(spec)
    assert report["sandbox: workspace-write"][0] == "unsupported"
    assert report["network: allowlist (allow=1 [example.com])"][0] == "unsupported"


def test_hosts_empty_effective_allow_stays_sandboxed(tmp_path: Path) -> None:
    for network in (
        Hosts(),
        Hosts(allow=frozenset({Host("example.com")}), deny=frozenset({Host("example.com")})),
    ):
        spec = _bind(
            _spec(PermissionPolicy(sandbox="workspace-write", approval="default", network=network)),
            tmp_path,
        )
        assert spec.permissions is not None
        assert spec.permissions.unsandboxed is False
        argv = project_agy_spec_to_cli_args(spec, base_command=("agy",))
        assert "--sandbox" in argv
        assert spec.permissions.settings == '{"toolPermission":"proceed-in-sandbox"}'


def test_session_miner_shape_never_approval_omits_dead_sandbox(tmp_path: Path) -> None:
    """session-miner shape: read-only + never + network: deny must omit dead --sandbox."""

    spec = _bind(
        _spec(
            PermissionPolicy(sandbox="read-only", approval="never", network=Hosts()),
            interactive=False,
        ),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.unsandboxed is True
    assert spec.permissions.settings is None
    argv = project_agy_spec_to_cli_args(spec, base_command=("agy",))
    assert argv == ["agy", "--dangerously-skip-permissions"]

    report = _report_by_element(spec)
    assert report["approval: never"][0] == "native"
    assert report["sandbox: read-only"][0] == "unsupported"
    assert report["network: deny"][0] == "unsupported"


def test_yolo_approval_matches_never(tmp_path: Path) -> None:
    spec = _bind(
        _spec(PermissionPolicy(sandbox="read-only", approval="yolo", network=Hosts())),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.unsandboxed is True
    assert spec.permissions.settings is None
    argv = project_agy_spec_to_cli_args(spec, base_command=("agy",))
    assert argv == ["agy", "--dangerously-skip-permissions"]

    report = _report_by_element(spec)
    assert report["approval: yolo"] == ("native", "--dangerously-skip-permissions")
    assert report["sandbox: read-only"][0] == "unsupported"
    assert report["network: deny"][0] == "unsupported"


def test_user_settings_always_proceed_unsandboxes_offline_launch(tmp_path: Path) -> None:
    spec = _bind(
        _spec(
            PermissionPolicy(sandbox="read-only", approval="default", network=Hosts()),
            extra_args=("--settings", '{"toolPermission":"always-proceed"}'),
        ),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.unsandboxed is True
    assert spec.permissions.settings == '{"toolPermission":"always-proceed"}'
    argv = project_agy_spec_to_cli_args(spec, base_command=("agy",))
    assert "--sandbox" not in argv

    report = _report_by_element(spec)
    assert report["sandbox: read-only"][0] == "unsupported"
    assert "your --settings sets toolPermission=always-proceed" in report["sandbox: read-only"][1]
    assert report["network: deny"][0] == "unsupported"


def test_unreadable_user_settings_reports_rules_unsupported(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(agy_permissions, "user_settings_path", lambda: tmp_path / "missing.json")
    spec = _bind(
        _spec(
            PermissionPolicy(rules=(_rule("deny", "command(git reset)"),)),
            extra_args=("--settings", "{bad json"),
        ),
        tmp_path,
    )
    assert _report_by_element(spec)["tools: bash(git reset) = deny"][0] == "unsupported"


def test_interactive_ask_rule_kept_when_users_tool_permission_wins(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(agy_permissions, "user_settings_path", lambda: tmp_path / "missing.json")
    ask = _rule("ask", "command(git push)", pattern="git push")
    spec = _bind(
        _spec(
            PermissionPolicy(sandbox="workspace-write", network=Allow(), rules=(ask,)),
            interactive=True,
            extra_args=("--settings", '{"toolPermission":"strict"}'),
        ),
        tmp_path,
    )
    assert spec.permissions is not None
    assert spec.permissions.settings is not None
    assert json.loads(spec.permissions.settings) == {
        "toolPermission": "strict",
        "permissions": {"ask": ["command(git push)"]},
    }
    assert _report_by_element(spec)["tools: bash(git push) = ask"][0] == "native"


def test_exhaustive_policy_matrix_has_no_duplicate_lines_or_contradictory_flags(
    tmp_path: Path,
) -> None:
    sandboxes = ("default", "read-only", "workspace-write", "danger-full-access")
    networks = (
        Allow(),
        Allow(deny=frozenset({Host("evil.com")})),
        Hosts(),
        Hosts(allow=frozenset({Host("example.com")})),
    )
    approvals = ("default", "auto", "never", "yolo", "confirm")
    settings_variants: tuple[tuple[str, ...], ...] = (
        (),
        ("--settings", '{"customKey":true}'),
        ("--settings", '{"toolPermission":"always-proceed"}'),
        ("--settings", '{"toolPermission":"strict"}'),
        ("--settings", "{bad json"),
    )

    for sandbox in sandboxes:
        for network in networks:
            for approval in approvals:
                for interactive in (False, True):
                    for extra_args in settings_variants:
                        policy = PermissionPolicy(
                            sandbox=sandbox,
                            network=network,
                            approval=approval,
                        )
                        spec = _bind(
                            _spec(policy, interactive=interactive, extra_args=extra_args),
                            tmp_path,
                        )
                        assert spec.permissions is not None
                        case = (sandbox, network, approval, interactive, extra_args)
                        compiled_elements = [line.element for line in spec.permissions.lines]
                        assert len(compiled_elements) == len(set(compiled_elements)), (
                            f"Duplicate compiled elements for {case}: {compiled_elements}"
                        )
                        report_lines = agy_permission_report(spec)
                        report_elements = [line.element for line in report_lines]
                        assert len(report_elements) == len(set(report_elements)), (
                            f"Duplicate report elements for {case}: {report_elements}"
                        )
                        argv = project_agy_spec_to_cli_args(spec, base_command=("agy",))
                        if spec.permissions.unsandboxed:
                            assert "--sandbox" not in argv, (
                                f"Dead --sandbox emitted when unsandboxed for {case}: {argv}"
                            )
                            assert "--mode" not in argv, (
                                f"Dead --mode auto emitted when unsandboxed for {case}: {argv}"
                            )
                        if approval == "auto":
                            status = _report_by_element(spec)["approval: auto"][0]
                            assert status == ("native" if "--mode" in argv else "unsupported")
                        assert not ("--dangerously-skip-permissions" in argv and "--mode" in argv)
