"""agy projections for runner-owned spawns and plugin-held interactive sessions."""

from __future__ import annotations

import json
from collections.abc import Mapping
from dataclasses import replace
from pathlib import Path
from typing import TYPE_CHECKING, ClassVar

from meridian.lib.config.harness_models import AgyHarnessProfileBase
from meridian.lib.config.schema import declared_env_var
from meridian.lib.core.permission_policy import (
    Allow,
    EnforcementReport,
    Hosts,
    ReportLine,
    ReportStatus,
    complete_report,
    network_policy_element,
)
from meridian.lib.core.refs import is_chat_id
from meridian.lib.core.types import HarnessId, TransportId
from meridian.lib.harness.adapter import (
    BootstrapMode,
    HarnessCapabilities,
    HarnessContract,
    RunPromptPolicy,
    SpawnParams,
    WorkspaceRoots,
)
from meridian.lib.harness.adapter_base import BaseHarnessAdapter
from meridian.lib.harness.agy.billing_fallback import billing_fallback
from meridian.lib.harness.agy.content import project_headless_content
from meridian.lib.harness.agy.events import AGY_EXTRACTOR, AGY_SEMANTICS
from meridian.lib.harness.agy.idle import detect_ttl, format_idle_prompt
from meridian.lib.harness.agy.permissions import AgyPermissions, compile_agy_permissions
from meridian.lib.harness.agy.process_identity import agy_rows_dir
from meridian.lib.harness.agy.state import (
    ADOPT_ENV,
    AGENT_ENV,
    APPROVAL_ENV,
    PROJECT_ENV,
    RUNNER_ENV,
    format_adopt_handle,
    native_store,
    process_dir,
    read_json,
)
from meridian.lib.harness.agy.transcript import AgyReader
from meridian.lib.harness.agy.user_settings import agy_user_settings
from meridian.lib.harness.bundle import (
    HarnessProjectionPorts,
    LaunchPorts,
    PluginPrimaryPorts,
    ProcessPorts,
    register_harness,
)
from meridian.lib.harness.connections.agy_stdio import BASE_COMMAND_AGY_STREAMING, AgyConnection
from meridian.lib.harness.user_settings import UserSettings
from meridian.lib.launch.command import normalize_system_prompt_passthrough_args
from meridian.lib.launch.composition import (
    ComposedLaunchContent,
    ContentProjectionContext,
    ProjectedContent,
    ProjectionChannels,
    join_content_blocks,
)
from meridian.lib.launch.launch_types import CompositionWarning, ResolvedLaunchSpec
from meridian.lib.launch.permissions import meridian_tool_report
from meridian.lib.state.native_identity import LaunchIntent
from meridian.lib.utils.json_shapes import json_list, json_object

if TYPE_CHECKING:
    from meridian.lib.config.models import MeridianConfig

# The custom-agent setting, carried from the launch's config to bind and to descendants.
_CUSTOM_AGENT_ENV = declared_env_var(AgyHarnessProfileBase, "custom_agent")


class AgyLaunchSpec(ResolvedLaunchSpec):
    # The roots beyond the working directory the session may use (``SpawnParams``): the
    # command adds them with ``--add-dir``.
    workspace_roots: tuple[Path, ...] = ()
    # Resolved once at bind (``bind_agy_spec``): the one ``--settings`` value and the report
    # lines for it. ``None`` on a spec that did not pass through bind.
    permissions: AgyPermissions | None = None
    # Bound decision: the native agent carries the profile, rather than the first
    # message (spawns) or the hook (interactive launches).
    custom_agent: bool = True


def bind_agy_spec(
    spec: ResolvedLaunchSpec, env: Mapping[str, str], child_cwd: Path
) -> AgyLaunchSpec:
    """Compile the agent's rules and the person's own settings once for argv and the report;
    read the custom-agent setting, which the launch put in the env.

    Interactive launches refuse a missing native agent file. Spawns instead compose
    the profile into the first message when that file is absent.
    """

    assert isinstance(spec, AgyLaunchSpec)
    custom_agent = billing_fallback(env[_CUSTOM_AGENT_ENV] == "true") is None
    if custom_agent and spec.agent_name and not spec.continue_session_id:
        agent_file = _agent_file(child_cwd, spec.agent_name)
        if not agent_file.is_file():
            if spec.interactive:
                raise ValueError(
                    f"{agent_file} is missing; run `meridian mars sync` or set custom_agent = false"
                )
            custom_agent = False
    compiled = compile_agy_permissions(
        spec,
        child_cwd,
        agent_file=(
            _agent_file(child_cwd, spec.agent_name) if custom_agent and spec.agent_name else None
        ),
    )
    return spec.model_copy(
        update={
            "permissions": compiled,
            "extra_args": compiled.extra_args,
            "custom_agent": custom_agent,
        }
    )


def _agent_file(child_cwd: Path, agent: str) -> Path:
    return child_cwd / ".agy" / "agents" / f"{agent}.md"


def _split_roots(spec: ResolvedLaunchSpec) -> tuple[list[Path], list[Path]]:
    assert isinstance(spec, AgyLaunchSpec)  # the only spec this adapter resolves
    added: list[Path] = []
    skipped: list[Path] = []
    for root in spec.workspace_roots:
        has_own = _has_customizations(root)
        (skipped if has_own else added).append(root)
    return added, skipped


def _has_customizations(root: Path) -> bool:
    agents = root / ".agents"
    if any((agents / name).exists() for name in ("skills", "agents", "plugin.json", "hooks.json")):
        return True
    pointer = agents / "plugins.json"
    try:
        doc = json_object(json.loads(pointer.read_text()))
    except FileNotFoundError:
        return False
    except (OSError, ValueError):
        # An unreadable pointer cannot prove that adding this root loads no plugin.
        return True
    if doc is None or (entries := json_list(doc.get("entries"))) is None:
        return True
    for raw in entries:
        entry = json_object(raw)
        if (
            entry is not None
            and isinstance(path := entry.get("path"), str)
            and (root / path).is_dir()
        ):
            return True
    return False


class AgyAdapter(AgyReader, BaseHarnessAdapter[ResolvedLaunchSpec]):
    native_identity = True
    refused_identity_flags = frozenset(
        {
            f"{prefix}{name}"
            for prefix in ("-", "--")
            for name in ("conversation", "resume", "continue", "remote-agent")
        }
        | {"-c", "-r"}
    )
    BASE_COMMAND: ClassVar[tuple[str, ...]] = BASE_COMMAND_AGY_STREAMING
    PRIMARY_BASE_COMMAND: ClassVar[tuple[str, ...]] = ("agy",)
    _CONSUMED_FIELDS: ClassVar[frozenset[str]] = frozenset(
        {
            "model",
            "agent",
            "extra_args",
            "user_turn_content",
            "continue_harness_session_id",
            "workspace_roots",
            "interactive",
        }
    )

    @property
    def id(self) -> HarnessId:
        return HarnessId.AGY

    @property
    def capabilities(self) -> HarnessCapabilities:
        # A resume names its model with ``--model``; without it ``agy`` falls back to the
        # person's default.
        return HarnessCapabilities(
            supports_stdin_prompt=True,
            supports_session_resume=True,
            supports_named_primary_resume=True,
        )

    @property
    def contract(self) -> HarnessContract:
        return HarnessContract(
            capabilities=self.capabilities,
            transport_ids=(TransportId.STREAMING,),
            launch_spec_cls="AgyLaunchSpec",
            bootstrap_mode=BootstrapMode.SUBPROCESS_ONLY,
            workspace_roots=WorkspaceRoots.ADD_DIR_ARGS,
        )

    @property
    def consumed_fields(self) -> frozenset[str]:
        return self._CONSUMED_FIELDS

    @property
    def explicitly_ignored_fields(self) -> frozenset[str]:
        # Mars folds effort into the model slug; composed content already carries the
        # profile, skills and guidance in user_turn_content.
        return frozenset(SpawnParams.model_fields) - self._CONSUMED_FIELDS

    def native_store_for_launch(self, **kwargs: object) -> str:
        return str(native_store())

    def validate_intent(self, intent: LaunchIntent) -> None:
        if intent.operation == "fork":
            raise ValueError("agy cannot fork a conversation; use --from instead")

    def resolve_launch_spec(self, run: SpawnParams) -> AgyLaunchSpec:
        if not run.interactive:
            managed = {"agent", "input-format", "output-format", "print", "prompt", "p"}
            for arg in run.extra_args:
                if arg.startswith("-") and arg.split("=", 1)[0].lstrip("-") in managed:
                    raise ValueError(f"agy managed spawn refuses {arg} in passthrough extra_args")
        extra_args, fragments = normalize_system_prompt_passthrough_args(run.extra_args)
        return AgyLaunchSpec(
            harness=HarnessId.AGY,
            model=str(run.model).strip() if run.model else None,
            agent_name=(run.agent or "").strip() or None,
            continue_session_id=(run.continue_harness_session_id or "").strip() or None,
            user_turn_content=join_content_blocks(*fragments, run.user_turn_content or "") or None,
            extra_args=extra_args,
            workspace_roots=run.workspace_roots,
            interactive=run.interactive,
        )

    def run_prompt_policy(self) -> RunPromptPolicy:
        from meridian.lib.harness.agy.guidance import run_prompt_policy

        return run_prompt_policy()

    def project_content(
        self, content: ComposedLaunchContent, *, context: ContentProjectionContext | None = None
    ) -> ProjectedContent:
        """Instructions ride stdin for spawns; the plugin briefs interactive sessions."""

        if context is None:
            return project_headless_content(content)
        spec = context.spec
        assert isinstance(spec, AgyLaunchSpec)
        if not spec.interactive:
            if spec.custom_agent:
                content = replace(content, agent_profile_body="")
            return project_headless_content(content)

        prior_output = content.prior_output.strip()
        user_task_prompt = content.user_task_prompt.strip()
        message = (
            f"## User message\n{user_task_prompt}"
            if prior_output and user_task_prompt
            else user_task_prompt
        )
        user_turn = join_content_blocks(prior_output, message)
        return ProjectedContent(
            system_prompt="",
            user_turn_content=user_turn,
            reference_routing=(),
            channels=ProjectionChannels(
                system_instruction="none", user_task_prompt="user-turn", task_context="user-turn"
            ),
        )

    def launch_spec_warnings(self, spec: ResolvedLaunchSpec) -> tuple[CompositionWarning, ...]:
        skipped = _split_roots(spec)[1]
        if not skipped:
            return ()
        roots = [root.as_posix() for root in skipped]
        return (
            CompositionWarning(
                code="agy_workspace_root_skipped",
                message=(
                    "Skipped from the agy workspace (loads its own customizations): "
                    f"{', '.join(roots)}. "
                    "Their hooks and MCP servers do not load; the directories stay reachable "
                    "by absolute path; under --sandbox they may not be writable."
                ),
            ),
        )

    def user_settings(
        self, *, spec: ResolvedLaunchSpec, child_env: Mapping[str, str], child_cwd: Path
    ) -> tuple[UserSettings, ...]:
        return agy_user_settings()

    def launch_env_from_config(self, config: MeridianConfig) -> dict[str, str]:
        return {_CUSTOM_AGENT_ENV: str(config.harness.agy.custom_agent).lower()}

    def project_launch_env(
        self,
        *,
        spec: ResolvedLaunchSpec,
        system_prompt_path: Path,
        env: Mapping[str, str],
        primary_mode: bool,
    ) -> dict[str, str]:
        _ = system_prompt_path, primary_mode
        overlay: dict[str, str] = {}
        if not spec.interactive:
            overlay[RUNNER_ENV] = env["MERIDIAN_SPAWN_ID"]
        if project := env.get("MERIDIAN_PROJECT_DIR"):
            overlay[PROJECT_ENV] = project
        if spec.agent_name:
            overlay[AGENT_ENV] = spec.agent_name
        assert isinstance(spec, AgyLaunchSpec)
        fallback = billing_fallback(spec.custom_agent)
        if fallback is not None:
            overlay.update(fallback.launch_env(spec.agent_name))
        if spec.permission_policy.approval != "default":
            overlay[APPROVAL_ENV] = spec.permission_policy.approval
        return overlay


def project_agy_spec_to_cli_args(
    spec: ResolvedLaunchSpec, *, base_command: tuple[str, ...]
) -> list[str]:
    command = list(base_command)
    if spec.model:
        command += ["--model", spec.model]
    assert isinstance(spec, AgyLaunchSpec)
    # agy ignores --agent on a resumed conversation (and warns); the conversation keeps its
    # agent, and the row keeps it through the env.
    if spec.custom_agent and spec.agent_name and not spec.continue_session_id:
        command += ["--agent", spec.agent_name]
    if spec.continue_session_id:
        command += ["--conversation", spec.continue_session_id]
    approval = spec.permission_policy.approval
    if approval == "never":
        command.append("--dangerously-skip-permissions")
    elif approval == "auto":
        command += ["--mode", "auto"]
    unsandboxed = bool(spec.permissions and spec.permissions.unsandboxed) or (
        approval == "never" and isinstance(spec.permission_policy.network, Allow)
    )
    if spec.permission_policy.sandbox in {"workspace-write", "read-only"} and not unsandboxed:
        command.append("--sandbox")
    if spec.permissions is not None and spec.permissions.settings:
        command += ["--settings", spec.permissions.settings]
    for root in _split_roots(spec)[0]:
        command += ["--add-dir", root.as_posix()]
    command.extend(spec.extra_args)
    if spec.interactive and spec.user_turn_content:
        command += ["--prompt-interactive", spec.user_turn_content]
    return command


_APPROVAL_LINES: dict[str, tuple[ReportStatus, str]] = {
    "never": ("native", "--dangerously-skip-permissions"),
    "auto": ("native", "--mode auto"),
}


_FULL_ACCESS_LINES: dict[str, tuple[ReportStatus, str]] = {
    "never": ("native", "--dangerously-skip-permissions disables agy's terminal sandbox"),
    "auto": (
        "unsupported",
        "agy --mode auto requires the terminal sandbox; use approval: never or leave "
        "approval unset for full access",
    ),
    "confirm": ("unsupported", "agy has no unsandboxed mode that keeps approval: confirm"),
}


def agy_permission_report(spec: ResolvedLaunchSpec) -> EnforcementReport:
    policy = spec.permission_policy
    assert isinstance(spec, AgyLaunchSpec)
    unsandboxed = policy.approval == "never" or bool(
        spec.permissions and spec.permissions.unsandboxed
    )
    reported: list[ReportLine] = []
    if policy.approval in _APPROVAL_LINES:
        status, note = _APPROVAL_LINES[policy.approval]
        reported.append(ReportLine(f"approval: {policy.approval}", status, note))
    if policy.sandbox in {"workspace-write", "read-only"}:
        if spec.permissions and spec.permissions.unsandboxed:
            # Under approval: default the compile reports it: it knows what --settings carried.
            pass
        elif policy.approval == "never" and isinstance(policy.network, Allow):
            reported.append(
                ReportLine(
                    f"sandbox: {policy.sandbox}",
                    "unsupported",
                    "agy's terminal sandbox blocks all shell network; "
                    "--dangerously-skip-permissions disables it for network: allow",
                )
            )
        else:
            reported.append(
                ReportLine(
                    f"sandbox: {policy.sandbox}",
                    "partial",
                    "--sandbox confines shell commands; /tmp and the project remain writable; "
                    "file tools are unverified"
                    + (
                        "; Meridian write commands cannot reach ~/.meridian"
                        if not spec.interactive
                        else ""
                    ),
                )
            )
    elif policy.sandbox == "danger-full-access" and policy.approval in _FULL_ACCESS_LINES:
        # Under approval: default the compile reports it: it knows what --settings carried.
        status, note = _FULL_ACCESS_LINES[policy.approval]
        reported.append(ReportLine("sandbox: danger-full-access", status, note))
    if not unsandboxed:
        network = policy.network
        if isinstance(network, Hosts) and not network.allow - network.deny:
            reported.append(
                ReportLine(
                    network_policy_element(policy.network),
                    "partial",
                    "agy's terminal sandbox blocks shell network by default; "
                    "settings.json read_url rules can still allow domains",
                )
            )
        else:
            reported.append(
                ReportLine(
                    network_policy_element(policy.network),
                    "unsupported",
                    "agy's terminal sandbox blocks shell network by default; "
                    "Meridian does not project network rules for agy",
                )
            )
    if spec.permissions is not None:
        reported.extend(spec.permissions.lines)
    reported.append(
        meridian_tool_report(
            note="uses agy's user MCP config; interactive sessions also need the project hooks"
        )
    )
    return complete_report(policy, reported, harness="agy")


# Options without a channel or runner mechanism in a plugin-held interactive session.
_REFERENCE_REASON = "reference files are not passed to the launch command"
_NO_NETWORK_REASON = "agy has no network flag Meridian can set"
_NO_COMPACTION_REASON = "agy has no compaction flag"


def _resume_chats(pid: int) -> tuple[str, ...]:
    proc_dir = process_dir(pid)
    if proc_dir is None:
        return ()
    chats: set[str] = set()
    for path in agy_rows_dir(proc_dir).glob("*.json"):
        row = read_json(path)
        chat = row.get("chat_id") if row is not None else None
        if isinstance(chat, str) and is_chat_id(chat):
            chats.add(chat)
    return tuple(sorted(chats))


_PLUGIN_PRIMARY = PluginPrimaryPorts(
    refused_options={
        "-f": _REFERENCE_REASON,
        "--skills": "agy loads skills from the project's synced plugin, not from the command",
        "--goal": "a goal is a completion contract Meridian's runner enforces",
        "--network": _NO_NETWORK_REASON,
        "--network-allow": _NO_NETWORK_REASON,
        "--network-deny": _NO_NETWORK_REASON,
        "--autocompact": _NO_COMPACTION_REASON,
        "--autocompact-pct": _NO_COMPACTION_REASON,
        "--timeout": "a plugin-held session has no runner to enforce a timeout",
        "--approval confirm": "no agy --mode asks before every edit (accept-edits, auto, plan)",
    },
    refused_passthrough={
        "--append-system-prompt": "agy has no system-prompt flag to carry it",
    },
    resume_chats=_resume_chats,
    adopt_row_env=lambda spawn_id: {ADOPT_ENV: format_adopt_handle(spawn_id)},
)

register_harness(
    LaunchPorts[ResolvedLaunchSpec](
        harness_id=HarnessId.AGY,
        adapter=AgyAdapter(),
        spec_cls=AgyLaunchSpec,
        projections=HarnessProjectionPorts(
            subprocess_cli_args=project_agy_spec_to_cli_args,
            permission_report=agy_permission_report,
            bind_spec=bind_agy_spec,
        ),
        semantics=AGY_SEMANTICS,
        plugin_primary=_PLUGIN_PRIMARY,
    ),
    ProcessPorts(
        extractor=AGY_EXTRACTOR,
        connections={TransportId.STREAMING: AgyConnection},
        detect_ttl=detect_ttl,
        format_idle_prompt=format_idle_prompt,
    ),
)
