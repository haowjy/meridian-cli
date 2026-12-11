# qa-validated: test-suite-redesign
"""Launch environment, warning, reference, and session identity tests."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from meridian.lib.core.caller_boundary import (
    CALLER_BOUNDARY_ENV,
    CallerBoundary,
    sandbox_identity,
)
from meridian.lib.core.context_ref import SpawnContextRef
from meridian.lib.core.permission_policy import (
    Allow,
    EffectivePolicy,
    Host,
    Hosts,
    NetworkPolicy,
    SandboxMode,
)
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.bundle import project_effective_policy
from meridian.lib.harness.claude import project_slug
from meridian.lib.harness.registry import (
    get_default_harness_registry,
)
from meridian.lib.launch import LaunchRequest as PrimaryLaunchRequest
from meridian.lib.launch import launch_primary
from meridian.lib.launch.launch_types import ResolvedExecutionPolicy
from meridian.lib.launch.plan import (
    build_primary_launch_runtime,
    build_primary_spawn_request,
)
from meridian.lib.launch.request import (
    LaunchCompositionSurface,
    LaunchRuntime,
    SessionRequest,
    SpawnRequest,
)
from meridian.lib.launch.types import LaunchRequest, SessionMode
from meridian.lib.state import work_repository
from tests.support.fixtures import write_agent
from tests.support.launch import (
    build_launch_context,
    install_pi_shim,
    pi_launch_context,
    primary_launch_context,
    stub_bundle_request_and_resolve,
    write_minimal_mars_config,
)

pytestmark = pytest.mark.slow


@pytest.mark.parametrize("override", [None, False])
def test_launch_direnv_policy_uses_snapshot_and_propagates(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    override: bool | None,
) -> None:
    import meridian.lib.launch.context as context_module

    write_minimal_mars_config(tmp_path)
    stub_bundle_request_and_resolve(
        monkeypatch,
        model="claude-sonnet-4",
        harness=HarnessId.CLAUDE,
    )
    monkeypatch.setenv("MERIDIAN_IGNORE_DIRENV", "true")
    monkeypatch.setenv("ANTHROPIC_API_KEY", "fake-direnv-key")
    monkeypatch.setenv(CALLER_BOUNDARY_ENV, "inherited-boundary-must-not-survive")
    runtime = build_primary_launch_runtime(project_root=tmp_path)
    # A captured policy must not change when the ambient input disappears.
    monkeypatch.delenv("MERIDIAN_IGNORE_DIRENV")
    monkeypatch.setattr(
        context_module,
        "undo_direnv",
        lambda env: {key: value for key, value in env.items() if key != "ANTHROPIC_API_KEY"},
    )
    preview = build_launch_context(
        spawn_id="dry-run-direnv",
        request=build_primary_spawn_request(
            request=LaunchRequest(
                model="claude-sonnet-4",
                ignore_direnv=override,
            )
        ),
        runtime=runtime,
        harness_registry=get_default_harness_registry(),
        dry_run=True,
    )
    env = preview.binding.environment.final_env
    expected = override is not False
    assert env["MERIDIAN_IGNORE_DIRENV"] == str(expected).lower()
    boundary = CallerBoundary.from_env_value(env[CALLER_BOUNDARY_ENV])
    assert boundary == CallerBoundary.from_floor(
        project_effective_policy(
            preview.harness.id,
            preview.binding.spec.permission_policy,
            native_config=preview.binding.spec.native_config,
        ).floor,
        pid_namespace=sandbox_identity(),
        may_spawn=True,
        primary=True,
    )
    assert ("ANTHROPIC_API_KEY" not in env) == expected


@pytest.mark.parametrize("key", ["allowedDomains", "httpProxyPort", "socksProxyPort"])
def test_claude_user_network_config_warns_without_changing_projection(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, key: str
) -> None:
    write_minimal_mars_config(tmp_path)
    user_config = tmp_path / "claude-home"
    user_config.mkdir()
    settings_path = user_config / "settings.json"
    domain_case = key == "allowedDomains"
    settings_path.write_text(
        json.dumps(
            {
                "sandbox": {
                    "network": {
                        key: ["API.example.com.", "localhost"] if domain_case else 3128.0,
                        "deniedDomains": ["BLOCKED.example.com"],
                    }
                }
            }
        ),
        encoding="utf-8",
    )
    if domain_case:
        project_settings = tmp_path / ".claude" / "settings.json"
        project_settings.parent.mkdir()
        project_settings.write_text(
            json.dumps({"sandbox": {"network": {"allowedDomains": ["project.example.com"]}}}),
            encoding="utf-8",
        )
    stub_bundle_request_and_resolve(
        monkeypatch,
        model="claude-sonnet-4",
        harness=HarnessId.CLAUDE,
        execution_policy=ResolvedExecutionPolicy(
            sandbox="workspace-write",
            network="deny" if domain_case else {"allow": ["github.com"], "deny": ["evil.example"]},
        ),
    )
    monkeypatch.setenv("CLAUDE_CONFIG_DIR", user_config.as_posix())

    preview = build_launch_context(
        spawn_id="dry-run-claude-user-network",
        request=build_primary_spawn_request(request=LaunchRequest(model="claude-sonnet-4")),
        runtime=build_primary_launch_runtime(project_root=tmp_path),
        harness_registry=get_default_harness_registry(),
        dry_run=True,
    )

    boundary = CallerBoundary.from_env_value(
        preview.binding.environment.final_env[CALLER_BOUNDARY_ENV]
    )
    expected = (
        Hosts()
        if domain_case
        else Hosts(allow=frozenset((Host("github.com"),)), deny=frozenset((Host("evil.example"),)))
    )
    assert boundary.network == expected
    line_prefix = "network: deny" if domain_case else "network: allow"
    network_line = next(
        line for line in preview.enforcement_report() if line.element.startswith(line_prefix)
    )
    warning = next(warning for warning in preview.warnings if warning.code.endswith("may_widen"))
    assert settings_path.as_posix() in warning.message
    if domain_case:
        assert "beyond Meridian's projected policy" in warning.message
        assert "project.example.com" not in network_line.note
    else:
        assert key in warning.message
        assert settings_path.as_posix() not in network_line.note


@pytest.mark.parametrize("config_source", ["relative-home", "project", "parent"])
def test_codex_allow_domain_warns_without_changing_projection(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    config_source: str,
) -> None:
    project_root = tmp_path / "nested" / "project" if config_source == "parent" else tmp_path
    project_root.mkdir(parents=True, exist_ok=True)
    write_minimal_mars_config(project_root)
    codex_home = tmp_path / "codex-home"
    codex_home.mkdir()
    if config_source == "project":
        config_path = project_root / ".codex" / "config.toml"
    elif config_source == "parent":
        config_path = project_root.parent / ".codex" / "config.toml"
    else:
        config_path = codex_home / "config.toml"
    config_path.parent.mkdir(exist_ok=True)
    config_path.write_text(
        """[features.network_proxy.domains]
"example.com" = "allow"
"blocked.example" = "deny"
""",
        encoding="utf-8",
    )
    stub_bundle_request_and_resolve(
        monkeypatch,
        model="gpt-5.6-luna",
        harness=HarnessId.CODEX,
        execution_policy=ResolvedExecutionPolicy(
            sandbox="workspace-write",
            network={"allow": ["github.com"], "deny": ["evil.example"]},
        ),
    )
    monkeypatch.setenv(
        "CODEX_HOME",
        codex_home.name if config_source == "relative-home" else codex_home.as_posix(),
    )

    preview = build_launch_context(
        spawn_id="dry-run-codex-user-domains",
        request=build_primary_spawn_request(request=LaunchRequest(model="gpt-5.6-luna")),
        runtime=build_primary_launch_runtime(project_root=project_root),
        harness_registry=get_default_harness_registry(),
        dry_run=True,
    )

    boundary = CallerBoundary.from_env_value(
        preview.binding.environment.final_env[CALLER_BOUNDARY_ENV]
    )
    assert boundary.network == Hosts(
        allow=frozenset((Host("github.com"),)),
        deny=frozenset((Host("evil.example"),)),
    )
    network_line = next(
        line
        for line in preview.enforcement_report()
        if line.element.startswith("network: allowlist")
    )
    warning = next(warning for warning in preview.warnings if warning.code.endswith("may_widen"))
    assert config_path.as_posix() in warning.message
    assert "features.network_proxy.domains" in warning.message
    assert config_path.as_posix() not in network_line.note
    assert "example.com" not in " ".join(preview.binding.argv)
    assert "blocked.example" not in " ".join(preview.binding.argv)


@pytest.mark.parametrize("harness", [HarnessId.CLAUDE, HarnessId.CODEX])
def test_unreadable_user_network_config_warns_and_contributes_nothing(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    harness: HarnessId,
) -> None:
    write_minimal_mars_config(tmp_path)
    config_home = tmp_path / f"{harness.value}-home"
    config_home.mkdir()
    config_name = "settings.json" if harness == HarnessId.CLAUDE else "config.toml"
    config_path = config_home / config_name
    config_path.write_text("not valid config }", encoding="utf-8")
    monkeypatch.setenv(
        "CLAUDE_CONFIG_DIR" if harness == HarnessId.CLAUDE else "CODEX_HOME",
        config_home.as_posix(),
    )
    model = "claude-sonnet-4" if harness == HarnessId.CLAUDE else "gpt-5.6-luna"
    stub_bundle_request_and_resolve(
        monkeypatch,
        model=model,
        harness=harness,
        execution_policy=ResolvedExecutionPolicy(
            sandbox="workspace-write",
            network={"allow": ["github.com"], "deny": []},
        ),
    )

    preview = build_launch_context(
        spawn_id=f"dry-run-{harness.value}-unreadable-config",
        request=build_primary_spawn_request(request=LaunchRequest(model=model)),
        runtime=build_primary_launch_runtime(project_root=tmp_path),
        harness_registry=get_default_harness_registry(),
        dry_run=True,
    )

    boundary = CallerBoundary.from_env_value(
        preview.binding.environment.final_env[CALLER_BOUNDARY_ENV]
    )
    assert boundary.network == Hosts(allow=frozenset((Host("github.com"),)))
    warning = next(
        warning for warning in preview.warnings if warning.code.endswith("config_unreadable")
    )
    assert config_path.as_posix() in warning.message
    assert "may widen network access beyond Meridian's projected policy" in warning.message


def _prior(spawn_id: str = "p999", work_id: str | None = None) -> SpawnContextRef:
    """A resolved ``--from`` ref, as the cli or spawn prepare hands it to launch."""
    return SpawnContextRef(
        spawn_id=spawn_id,
        status="succeeded",
        agent="coder",
        desc="prior task",
        model="gpt-5.4-mini",
        harness="codex",
        report_text="prior context",
        work_id=work_id,
        work_here=work_id is not None,
    )


@pytest.mark.parametrize("anchor", ["work", "explicit"])
def test_primary_launch_resolves_reference_files_from_task_dir(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, anchor: str
) -> None:
    project_root = tmp_path / "project"
    task_dir = tmp_path / "task"
    project_root.mkdir()
    task_dir.mkdir()
    write_minimal_mars_config(project_root)
    (project_root / "task-only.txt").write_text("project shadow", encoding="utf-8")
    (task_dir / "task-only.txt").write_text("task marker", encoding="utf-8")
    stub_bundle_request_and_resolve(monkeypatch, model="gpt-5.4-mini", harness=HarnessId.CODEX)
    if anchor == "work":
        from_work_task_dir = tmp_path / "from-work-task"
        from_work_task_dir.mkdir()
        (from_work_task_dir / "task-only.txt").write_text("from-work marker", encoding="utf-8")
        state_dir = project_root / ".meridian"
        for work_id, directory in (("task-work", task_dir), ("from-work", from_work_task_dir)):
            work_repository.ensure_work_item_metadata(state_dir, work_id)
            work_repository.update_work_item_task_dir(
                state_dir, work_id, task_dir=directory.as_posix()
            )

    result = launch_primary(
        project_root=project_root,
        request=PrimaryLaunchRequest(
            model="gpt-5.4-mini",
            harness=HarnessId.CODEX.value,
            work_id="task-work" if anchor == "work" else "",
            context_refs=(_prior("p123", "from-work"),) if anchor == "work" else (),
            task_dir=task_dir.as_posix() if anchor == "explicit" else None,
            reference_files=("task-only.txt",),
            dry_run=True,
        ),
        harness_registry=get_default_harness_registry(),
    )

    assert result.launch_plan is not None
    prompt = result.launch_plan.attach_command[-1]
    assert (task_dir / "task-only.txt").as_posix() in prompt
    assert "task marker" in prompt
    if anchor == "work":
        assert from_work_task_dir.as_posix() not in prompt
        assert "from-work marker" not in prompt
    assert "project shadow" not in prompt


def test_opencode_from_creates_fresh_session_with_context_in_prompt(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """R7: ``--from`` starts a fresh session and injects context via the prompt."""

    (tmp_path / "mars.toml").write_text(
        '[settings]\ntargets = [".opencode"]\n',
        encoding="utf-8",
    )
    stub_bundle_request_and_resolve(
        monkeypatch,
        model="openai/gpt-5.5",
        harness=HarnessId.OPENCODE,
    )
    write_agent(tmp_path, name="dev-orchestrator", model="openai/gpt-5.5")

    preview = build_launch_context(
        spawn_id="dry-run-opencode-from",
        request=build_primary_spawn_request(
            request=LaunchRequest(
                model="openai/gpt-5.5",
                harness=HarnessId.OPENCODE.value,
                agent="dev-orchestrator",
                context_refs=(_prior(),),
            )
        ),
        runtime=build_primary_launch_runtime(project_root=tmp_path),
        harness_registry=get_default_harness_registry(),
        dry_run=True,
    )

    assert preview.harness.id is HarnessId.OPENCODE
    assert preview.binding.spec.continue_session_id is None
    assert preview.projected_content is not None
    assert "prior context" in preview.projected_content.user_turn_content
    assert "prior context" not in preview.projected_content.system_prompt


@pytest.mark.parametrize(
    ("floor", "sandbox", "expected_network"),
    [
        pytest.param(
            EffectivePolicy(sandbox="read-only", network=Hosts(deny=frozenset({Host("a.test")}))),
            None,
            Hosts(deny=frozenset({Host("a.test")})),
            id="inherit-narrower-floor",
        ),
        pytest.param(
            EffectivePolicy(sandbox="read-only", network=Hosts()),
            "workspace-write",
            None,
            id="refuse-weaker",
        ),
        pytest.param(
            EffectivePolicy(sandbox="workspace-write", network=Allow()),
            "read-only",
            Hosts(),
            id="keep-stricter-child",
        ),
        pytest.param(
            EffectivePolicy(sandbox="workspace-write", network=Allow()),
            None,
            Hosts(),
            id="derive-network-from-inherited-sandbox",
        ),
    ],
)
def test_child_launch_respects_caller_floor(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    floor: EffectivePolicy,
    sandbox: SandboxMode | None,
    expected_network: NetworkPolicy | None,
) -> None:
    write_minimal_mars_config(tmp_path)
    stub_bundle_request_and_resolve(monkeypatch, model="gpt-5.6-luna", harness=HarnessId.CODEX)
    monkeypatch.setenv(
        CALLER_BOUNDARY_ENV,
        CallerBoundary.from_floor(
            floor, pid_namespace=None, may_spawn=True, primary=True
        ).to_env_value(),
    )
    runtime = LaunchRuntime(
        runtime_root=tmp_path.as_posix(),
        config_root=tmp_path.as_posix(),
        control_root=tmp_path.as_posix(),
        composition_surface=LaunchCompositionSurface.SPAWN_PREPARE,
    )
    request = SpawnRequest(
        prompt="hello", execution_policy=ResolvedExecutionPolicy(sandbox=sandbox)
    )
    if expected_network is None:
        with pytest.raises(ValueError, match=r"weaker than caller floor.*--sandbox read-only"):
            build_launch_context(
                spawn_id="dry-run-floor",
                request=request,
                runtime=runtime,
                harness_registry=get_default_harness_registry(),
                dry_run=True,
            )
    else:
        preview = build_launch_context(
            spawn_id="dry-run-floor",
            request=request,
            runtime=runtime,
            harness_registry=get_default_harness_registry(),
            dry_run=True,
        )
        policy = preview.binding.spec.permission_policy
        assert (policy.sandbox, policy.network) == (sandbox or floor.sandbox, expected_network)


@pytest.mark.parametrize("operation", [SessionMode.RESUME, SessionMode.FORK])
def test_claude_plan_only_assigns_identity_for_resume(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, operation: SessionMode
) -> None:
    monkeypatch.delenv("MERIDIAN_CHAT_ID", raising=False)
    monkeypatch.setenv("HOME", str(tmp_path / "home"))
    project_root = tmp_path / "project"
    project_root.mkdir()
    resuming = operation == SessionMode.RESUME
    source = (
        tmp_path / "home" / ".claude" / "projects" / project_slug(project_root)
        if resuming
        else tmp_path / "source"
    )
    source.mkdir(parents=True)
    session_id = "source-native"
    (source / f"{session_id}.jsonl").write_text(json.dumps({"sessionId": session_id}) + "\n")
    context, _ = primary_launch_context(
        monkeypatch,
        project_root=project_root,
        harness_id=HarnessId.CLAUDE,
        model="claude-sonnet-4-5",
        snapshot_session_policy=True,
        session=SessionRequest(
            requested_harness_session_id=session_id,
            source_native_store=str(source),
            continue_chat_id="c42" if resuming else "",
            continue_fork=not resuming,
            primary_session_mode=operation.value,
        ),
    )
    plan = context.binding.spec.native_identity
    assert plan is not None
    assert plan.operation == operation.value
    if resuming:
        assert context.seed_harness_session_args == ()
        assert context.seed_harness_session_id == session_id
        assert plan.session_id == session_id
    else:
        assert plan.session_id is None
        assert plan.native_store
        assert "--session-id" not in context.binding.argv
        assert "--fork-session" in context.binding.argv
        assert context.binding.argv[context.binding.argv.index("--resume") + 1] == session_id


@pytest.mark.parametrize(
    ("primary", "configured_retention", "expected_retention"),
    [
        (True, None, "long"),
        (True, "short", "short"),
        (False, None, None),
    ],
)
def test_pi_cache_retention_default_is_primary_only(
    pi_runtime: Path,
    monkeypatch: pytest.MonkeyPatch,
    primary: bool,
    configured_retention: str | None,
    expected_retention: str | None,
) -> None:
    if configured_retention is not None:
        monkeypatch.setenv("PI_CACHE_RETENTION", configured_retention)

    child_env = pi_launch_context(pi_runtime, primary=primary).binding.environment.final_env

    assert child_env.get("PI_CACHE_RETENTION") == expected_retention


@pytest.mark.parametrize(("primary", "flag"), [(True, "--session-id"), (False, "--resume")])
def test_managed_passthrough_refuses_identity_flags(
    pi_runtime: Path, primary: bool, flag: str
) -> None:
    install_pi_shim(pi_runtime)
    with pytest.raises(ValueError, match="managed identity refuses"):
        pi_launch_context(pi_runtime, primary=primary, extra_args=(flag,))
    assert not (pi_runtime.parent / "argv").exists()
