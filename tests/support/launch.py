from __future__ import annotations

import asyncio
import shlex
from collections.abc import Mapping
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING, Any

from meridian.lib.catalog.mars_cli import MarsAgentNotFoundError
from meridian.lib.catalog.model_aliases import MarsResultCache
from meridian.lib.config.loader import load_config
from meridian.lib.core.domain import AppendInstructionPiece, AvailableSkillEntry
from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.core.permission_policy import (
    NetworkPolicy,
    SandboxDerivedNetwork,
    resolve_network_policy,
)
from meridian.lib.core.tools import NativeStatus, ToolAction, ToolRule, split_native
from meridian.lib.core.types import HarnessId
from meridian.lib.diagnostics import capture_library_diagnostics
from meridian.lib.harness.registry import HarnessRegistry, get_default_harness_registry
from meridian.lib.launch import bundle_adapter
from meridian.lib.launch.bundle_adapter import LoadedSkillEntry
from meridian.lib.launch.composition_spawn import compose_spawn_launch_surface
from meridian.lib.launch.context import (
    LaunchContext,
    PreparedLaunchSurface,
    RuntimeBindings,
    bind_launch_context,
    prepare_prompt_payload,
)
from meridian.lib.launch.launch_types import (
    CompositionWarning,
    PreparedLaunchContent,
    PreparedLaunchRuntimeSeeds,
    ResolvedExecutionPolicy,
)
from meridian.lib.launch.policies import SpawnAccess
from meridian.lib.launch.policy_snapshot import build_launch_policy_snapshot
from meridian.lib.launch.reference import load_reference_items
from meridian.lib.launch.request import (
    LaunchArgvIntent,
    LaunchCompositionSurface,
    LaunchRuntime,
    SessionRequest,
    SpawnRequest,
)
from meridian.lib.state.native_identity import PrecreatedSession
from meridian.lib.state.paths import resolve_kb_dir
from tests.support.fakes import FakeClock
from tests.support.launch_paths import launch_paths

if TYPE_CHECKING:
    import pytest


@dataclass(frozen=True, kw_only=True)
class BuiltLaunchContext(LaunchContext):
    """Launch context plus the prepared surface required by the primary runner."""

    prepared: PreparedLaunchSurface


def tool_rule(
    capability: str,
    action: ToolAction,
    *native: str,
    pattern: str | None = None,
    status: NativeStatus = "known",
    tools: tuple[str, ...] | None = None,
) -> ToolRule:
    """One Mars-resolved tool rule; ``native`` are the harness's names, already scoped.

    ``tools`` is Mars's ``native_tools``; by default each native name unscoped, which is
    what Mars gives wherever the permission spelling names its own tool.
    """

    return ToolRule(
        capability=capability,
        pattern=pattern,
        action=action,
        native=native,
        native_tools=(
            tools if tools is not None else tuple(dict.fromkeys(split_native(n)[0] for n in native))
        ),
        native_status=status,
    )


@dataclass(frozen=True)
class FakeBundleResult:
    model: str
    model_token: str
    harness: HarnessId
    harness_model: str | None
    execution_policy: ResolvedExecutionPolicy
    provenance: dict[str, str]
    network: NetworkPolicy | SandboxDerivedNetwork = field(default_factory=SandboxDerivedNetwork)
    agent_source_path: str | None = None
    provider_constraint: str | None = None
    catalog_row: dict[str, object] | None = None
    selection_report: dict[str, object] | None = None
    warnings: tuple[str, ...] = ()
    tool_rules: tuple[ToolRule, ...] = ()
    platform_tool_rules: tuple[ToolRule, ...] = ()
    skills_loaded: tuple[LoadedSkillEntry, ...] = ()
    skills_available: tuple[AvailableSkillEntry, ...] = ()
    skills_missing: tuple[str, ...] = ()
    subagents: tuple[str, ...] = ()
    append_instructions: tuple[AppendInstructionPiece, ...] = ()


def _direct_prepared_surface(
    *,
    request: SpawnRequest,
    project_root: Path,
    reference_anchor: Path,
    harness_registry: HarnessRegistry,
) -> PreparedLaunchSurface:
    """Build the test-only DIRECT surface for an already-resolved request."""

    harness_name = (request.harness or "").strip()
    if not harness_name:
        raise ValueError("SpawnRequest.harness is required.")
    try:
        harness_id = HarnessId(harness_name)
    except ValueError as exc:
        raise ValueError(f"Unknown harness '{harness_name}'.") from exc

    execution_policy = request.execution_policy
    request = request.model_copy(
        update={
            "execution_policy": execution_policy.model_copy(
                update={
                    "network": resolve_network_policy(
                        execution_policy.network,
                        execution_policy.sandbox,
                    )
                }
            )
        }
    )

    resolved_project_root = project_root.expanduser().resolve()
    loaded_references = load_reference_items(
        request.reference_files,
        reference_anchor=reference_anchor.expanduser().resolve(),
        kb_dir=resolve_kb_dir(resolved_project_root),
    )
    resolved_request = (
        request
        if request.launch_policy_snapshot is not None
        else request.model_copy(
            update={
                "launch_policy_snapshot": build_launch_policy_snapshot(
                    request, skill_delivery="inline"
                )
            }
        )
    )
    request_warning = (request.warning or "").strip()
    warnings = (
        (CompositionWarning(code="request_warning", message=request_warning),)
        if request_warning
        else ()
    )
    return PreparedLaunchSurface(
        request=resolved_request,
        harness=harness_registry.get_subprocess_harness(harness_id),
        composition_warnings=warnings,
        content=PreparedLaunchContent(
            final_prompt=request.prompt,
            loaded_references=loaded_references,
            prompt_payload=prepare_prompt_payload(
                adhoc_agent_payload=request.prompt_payload.adhoc_agent_payload,
                appended_system_prompt=request.prompt_payload.appended_system_prompt,
                user_turn_content=request.prompt_payload.user_turn_content,
            ),
        ),
        runtime_seeds=PreparedLaunchRuntimeSeeds(
            seed_harness_session_id=(
                (request.session.requested_harness_session_id or "").strip() or None
            )
        ),
        profile_tool_rules=(),
        spawn_access=SpawnAccess(mode="subagent", offer=None),
        standing_context=True,
        model_selection=None,
        native_agent_copy=False,
        launch_request=resolved_request,
    )


def _attach_prepared(
    context: LaunchContext,
    prepared: PreparedLaunchSurface,
) -> BuiltLaunchContext:
    return BuiltLaunchContext(
        request=context.request,
        runtime=context.runtime,
        project_root=context.project_root,
        execution_cwd=context.execution_cwd,
        control_root=context.control_root,
        task_cwd=context.task_cwd,
        runtime_root=context.runtime_root,
        work_id=context.work_id,
        binding=context.binding,
        harness=context.harness,
        resolved_request=context.resolved_request,
        projected_content=context.projected_content,
        seed_harness_session_id=context.seed_harness_session_id,
        seed_harness_session_args=context.seed_harness_session_args,
        warnings=context.warnings,
        model_selection=context.model_selection,
        prepared=prepared,
    )


def build_launch_context(
    *,
    spawn_id: str,
    request: SpawnRequest,
    runtime: LaunchRuntime,
    harness_registry: HarnessRegistry,
    dry_run: bool = False,
    plan_overrides: Mapping[str, str] | None = None,
    runtime_work_id: str | None = None,
    precreated: PrecreatedSession | None = None,
    cache: MarsResultCache | None = None,
) -> BuiltLaunchContext:
    """Test facade over the production prepare and bind phases."""

    with capture_library_diagnostics():
        resolved_config_root = Path(runtime.resolved_config_root).expanduser().resolve()
        resolved_requested_task_cwd = (
            Path(runtime.resolved_requested_task_cwd).expanduser().resolve()
            if runtime.resolved_requested_task_cwd is not None
            else Path(runtime.resolved_control_root).expanduser().resolve()
        )
        prepared = (
            _direct_prepared_surface(
                request=request,
                project_root=resolved_config_root,
                reference_anchor=resolved_requested_task_cwd,
                harness_registry=harness_registry,
            )
            if runtime.composition_surface == LaunchCompositionSurface.DIRECT
            else compose_spawn_launch_surface(
                request=request,
                runtime=runtime,
                harness_registry=harness_registry,
                dry_run=dry_run,
                sync_mars=not dry_run,
                runtime_work_id=runtime_work_id,
                cache=cache,
            )
        )
        context = bind_launch_context(
            prepared=prepared,
            bindings=RuntimeBindings(
                launch=launch_paths(Path(runtime.runtime_root), spawn_id),
                runtime_work_id=runtime_work_id,
                precreated=precreated,
                plan_overrides=dict(plan_overrides or {}),
                dry_run=dry_run,
            ),
            runtime=runtime,
            project_root=resolved_config_root,
            harness_registry=harness_registry,
        )
    return _attach_prepared(context, prepared)


def stub_bundle_request_and_resolve(
    monkeypatch: Any,
    *,
    model: str,
    harness: HarnessId,
    model_token: str | None = None,
    harness_model: str | None = None,
    execution_policy: ResolvedExecutionPolicy | None = None,
    bundle_network: NetworkPolicy | SandboxDerivedNetwork | None = None,
    provenance: dict[str, str] | None = None,
    warnings: tuple[str, ...] = (),
    tool_rules: tuple[ToolRule, ...] = (),
    platform_tool_rules: tuple[ToolRule, ...] = (),
    skills_loaded: tuple[LoadedSkillEntry, ...] = (),
) -> list[bundle_adapter.BundleRequest]:
    captured_requests: list[bundle_adapter.BundleRequest] = []

    def _fake_request_and_resolve(
        request: bundle_adapter.BundleRequest,
        *,
        harness_registry: object,
    ) -> FakeBundleResult:
        _ = harness_registry
        captured_requests.append(request)
        # Mars's agent lookup, primary root only: tests install profiles under `.mars/agents/`.
        agent_source_path: str | None = None
        if request.agent:
            agent_file = request.project_root / ".mars" / "agents" / f"{request.agent}.md"
            if not agent_file.is_file():
                raise MarsAgentNotFoundError(
                    f"agent `{request.agent}` not found",
                    project=request.project_root,
                )
            agent_source_path = agent_file.as_posix()
        base_policy = execution_policy or ResolvedExecutionPolicy()
        policy_updates: dict[str, object] = {}
        if request.effort_override is not None:
            policy_updates["effort"] = request.effort_override
        if request.approval_override is not None:
            policy_updates["approval"] = request.approval_override
        if request.sandbox_override is not None:
            policy_updates["sandbox"] = request.sandbox_override
        resolved_policy = (
            base_policy.model_copy(update=policy_updates) if policy_updates else base_policy
        )
        resolved_provenance = dict(
            provenance or {"model_source": "cli", "harness_source": "provider"}
        )
        if provenance is None:
            if request.effort_override is not None:
                resolved_provenance["effort_source"] = "cli"
            if request.approval_override is not None:
                resolved_provenance["approval_source"] = "cli"
            if request.sandbox_override is not None:
                resolved_provenance["sandbox_source"] = "cli"
        resolved_model_token = (
            model_token if model_token is not None else request.model_override or model
        )
        resolved_harness_model = harness_model if harness_model is not None else model
        return FakeBundleResult(
            model=model,
            model_token=resolved_model_token,
            harness=harness,
            harness_model=resolved_harness_model,
            execution_policy=resolved_policy,
            provenance=resolved_provenance,
            network=(
                bundle_network
                if bundle_network is not None
                else resolved_policy.network or SandboxDerivedNetwork()
            ),
            agent_source_path=agent_source_path,
            warnings=warnings,
            tool_rules=tool_rules,
            platform_tool_rules=platform_tool_rules,
            skills_loaded=skills_loaded,
        )

    monkeypatch.setattr(bundle_adapter, "request_and_resolve", _fake_request_and_resolve)
    return captured_requests


def assert_task_cwd_instruction(system_prompt: str, task_dir: Path | str) -> None:
    """Assert the harness-aware task-dir guidance is present and unambiguous."""
    task_dir_posix = Path(task_dir).as_posix()
    assert "# Meridian capabilities" in system_prompt
    assert "task directory" in system_prompt
    assert task_dir_posix in system_prompt
    assert "MERIDIAN_TASK_DIR" in system_prompt
    assert "MERIDIAN_PROJECT_DIR" in system_prompt
    assert "shell cwd is" in system_prompt
    assert "absolute paths" in system_prompt
    assert '`cd "$MERIDIAN_TASK_DIR"`' not in system_prompt
    assert "set the work item's task directory with `meridian work task-dir`" in system_prompt
    assert "`meridian spawn --task-dir`" in system_prompt


class LaunchClock(FakeClock):
    """Fake clock whose callers can wait for particular timers to arm."""

    def __init__(self, start: float = 0.0) -> None:
        super().__init__(start)
        self._armed: dict[float, asyncio.Queue[float]] = {}

    async def sleep_until(self, deadline: float) -> None:
        delay = deadline - super().monotonic()
        self._armed.setdefault(delay, asyncio.Queue()).put_nowait(deadline)
        await super().sleep_until(deadline)

    async def wait_for_timer(self, delay: float) -> float:
        return await self._armed.setdefault(delay, asyncio.Queue()).get()

    def advance_to(self, deadline: float) -> None:
        self.advance(deadline - super().monotonic())


def write_minimal_mars_config(
    root: Path, *, target: str = ".claude", agent_copy_harness: HarnessId | None = None
) -> None:
    config = f'[settings]\ntargets = ["{target}"]\n'
    if agent_copy_harness is not None:
        config += f'\n[settings.native_agents]\nharnesses = ["{agent_copy_harness}"]\n'
    (root / "mars.toml").write_text(config, encoding="utf-8")


def primary_launch_context(
    monkeypatch: pytest.MonkeyPatch,
    *,
    project_root: Path,
    harness_id: HarnessId,
    model: str,
    agent: str | None = None,
    prompt: str = "primary prompt",
    extra_args: tuple[str, ...] = (),
    session: SessionRequest | None = None,
    execution_cwd: Path | None = None,
    agent_copy_harness: HarnessId | None = None,
    agent_opt_out: bool = False,
    snapshot_session_policy: bool = False,
    execution_policy: ResolvedExecutionPolicy | None = None,
    dry_run: bool = True,
) -> tuple[BuiltLaunchContext, HarnessRegistry]:
    stub_bundle_request_and_resolve(
        monkeypatch, model=model, harness=harness_id, execution_policy=execution_policy
    )
    write_minimal_mars_config(project_root, agent_copy_harness=agent_copy_harness)
    registry = get_default_harness_registry()
    config = load_config(project_root)
    launch_context = build_launch_context(
        spawn_id=f"dry-run-primary-{harness_id.value}",
        request=SpawnRequest(
            prompt=prompt,
            model=model,
            harness=harness_id.value,
            agent=agent,
            extra_args=extra_args,
            session=session or SessionRequest(),
            agent_opt_out=agent_opt_out,
            launch_policy_snapshot=(
                LaunchPolicySnapshot(model=model, harness=harness_id.value)
                if session is not None and snapshot_session_policy
                else None
            ),
        ),
        runtime=LaunchRuntime(
            argv_intent=LaunchArgvIntent.REQUIRED,
            composition_surface=LaunchCompositionSurface.PRIMARY,
            config_snapshot=config.model_dump(mode="json", exclude_none=True),
            runtime_root=(project_root / ".meridian").as_posix(),
            project_paths_project_root=project_root.as_posix(),
            project_paths_execution_cwd=(execution_cwd or project_root).as_posix(),
        ),
        harness_registry=registry,
        dry_run=dry_run,
    )
    return launch_context, registry


PI_HELP = (
    "--mode rpc --model --system-prompt --append-system-prompt --session --session-id --fork "
    "--session-dir --no-extensions -e --extension PI_CODING_AGENT_SESSION_DIR"
)


def install_pi_shim(root: Path, *, behavior: str = "ok") -> None:
    """Only external Pi is fake; bind, argv, journal, transport and exit are real."""
    scratch = root.parent
    shim = scratch / "fake-bin" / "pi"
    shim.write_text(
        "#!/bin/sh\n"
        'if [ "$1" = "--version" ]; then echo "1.1.0"; exit 0; fi\n'
        f'if [ "$1" = "--help" ]; then echo {shlex.quote(PI_HELP)}; exit 0; fi\n'
        f"cp {shlex.quote(str(root / '.meridian' / 'sessions.jsonl'))} "
        f"{shlex.quote(str(scratch / 'binding-at-exec'))}\n"
        f'printf "%s\\n" "$@" > {shlex.quote(str(scratch / "argv"))}\n'
        "id=; source=; session=; rpc=\n"
        'while [ "$#" -gt 0 ]; do\n'
        ' case "$1" in\n'
        " --session-id) shift; id=$1 ;;\n"
        " --session-dir) shift; store=$1 ;;\n"
        " --fork) shift; source=$1 ;;\n"
        " --session) shift; session=$1 ;;\n"
        " --mode) shift; rpc=$1 ;;\n"
        " esac; shift\ndone\n"
        + ("exit 7\n" if behavior == "fail" else "")
        + 'mkdir -p "$store"\n'
        + ("header_id=replacement\n" if behavior == "mismatch" else "header_id=$id\n")
        + ("source=wrong-parent\n" if behavior == "wrong-parent" else "")
        + 'if [ -n "$id" ]; then\n'
        ' printf \'{"type":"session","id":"%s","parentSession":"%s"}\\n\' '
        '"$header_id" "$source" > "$store/1_$id.jsonl"\nfi\n'
        # Concurrent unrelated writer must not influence the bound key.
        'printf \'{"type":"session","id":"unrelated-newest"}\\n\''
        ' > "$store/9_unrelated-newest.jsonl"\n'
        + (
            'if [ -n "$session" ]; then printf \'{"type":"session","id":"replacement"}\\n\' '
            '> "$session"; fi\n'
            if behavior == "mismatch"
            else ""
        )
        + 'if [ "$rpc" != "rpc" ]; then exit 0; fi\n'
        "while IFS= read -r line; do\n"
        ' case "$line" in\n'
        ' *\'"type":"prompt"\'*)\n'
        " printf '%s\\n' '{\"type\":\"agent_start\"}' "
        '\'{"type":"agent_end","messages":[{"role":"assistant","stopReason":"stop",'
        '"content":[{"type":"text","text":"done"}]}]}\' '
        '\'{"type":"agent_settled","aborted":false}\' ;;\n'
        ' *\'"type":"abort"\'*) exit 0 ;;\n'
        " esac\ndone\n"
    )


def pi_launch_context(
    root: Path,
    *,
    primary: bool = True,
    spawn_id: str = "p42",
    session: SessionRequest | None = None,
    extra_args: tuple[str, ...] = (),
):
    request = SpawnRequest(
        harness="pi",
        model="pi-test",
        prompt="hello",
        session=session or SessionRequest(),
        extra_args=extra_args,
        launch_policy_snapshot=(
            LaunchPolicySnapshot(model="pi-test", harness="pi") if session else None
        ),
    )
    return build_launch_context(
        spawn_id=spawn_id,
        request=request,
        runtime=LaunchRuntime(
            argv_intent=LaunchArgvIntent.REQUIRED,
            composition_surface=(
                LaunchCompositionSurface.PRIMARY if primary else LaunchCompositionSurface.DIRECT
            ),
            runtime_root=str(root / ".meridian"),
            project_paths_project_root=str(root),
            project_paths_execution_cwd=str(root),
        ),
        harness_registry=HarnessRegistry.with_defaults(),
        dry_run=primary,
    )
