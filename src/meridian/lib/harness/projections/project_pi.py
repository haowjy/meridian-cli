"""Project a resolved launch spec into Pi CLI arguments (interactive TUI and RPC)."""

from __future__ import annotations

import logging
from collections.abc import Sequence

from meridian.lib.harness.pi_identity import project_identity
from meridian.lib.harness.projections._guards import (
    check_projection_drift as _check_projection_drift,
)
from meridian.lib.harness.projections._prompt_arg import check_prompt_argument
from meridian.lib.harness.projections.effort import project_pi_thinking_level
from meridian.lib.harness.projections.permissions_pi import (
    compile_pi_permissions,
    project_pi_permission_args,
    reject_passthrough_tool_flags,
)
from meridian.lib.harness.projections.pi_extension_projection import (
    resolve_pi_permissions_entrypoint,
)
from meridian.lib.launch.launch_types import ResolvedLaunchSpec

logger = logging.getLogger(__name__)

_PROJECTED_FIELDS: frozenset[str] = frozenset(
    {
        "native_identity",
        "model",
        "native_config",
        "autocompact",
        "autocompact_pct",
        "effort",
        "permission_policy",
        "extra_args",
        "interactive",
        "prompt",
        "agent_name",
        "appended_system_prompt",
        "prompt_file_path",
        "pi_extension_entrypoints",
        "load_all_pi_extensions",
    }
)

_DELEGATED_FIELDS: frozenset[str] = frozenset(
    {
        "continue_session_id",
        "continue_fork",
        "harness",
        "agents_payload",
        "claude_runtime",
        "codex_runtime",
        "settings_file_path",
        "user_turn_content",
        "base_instructions",
        "developer_instructions",
        "skills",
        "reference_items",
        "projected_roots",
        "task_cwd",
        "opencode_version",
    }
)

_MODEL_FLAGS = ("--model", "-m")
_THINKING_FLAGS = ("--thinking",)
# Passthrough may not set these: they would change the mode or drop Meridian's extensions.
_OWNED_FLAGS = (("--mode",), ("--no-extensions",), ("-e", "--extension"))


def _has_flag(args: Sequence[str], flags: Sequence[str]) -> bool:
    for token in args:
        for flag in flags:
            if token == flag or token.startswith(f"{flag}="):
                return True
            if flag == "-e" and token.startswith("-e"):
                return True
    return False


def _system_prompt_args(spec: ResolvedLaunchSpec) -> tuple[str, ...]:
    """An agent's prompt replaces Pi's own; without an agent Meridian's text is added to it."""

    if not spec.appended_system_prompt:
        return ()
    # Pi reads the argument as a file when one exists and as literal text otherwise,
    # so the file keeps the prompt off the command line.
    if not spec.prompt_file_path:
        raise ValueError("Pi launch has a system prompt but no prompt file path.")
    flag = "--system-prompt" if spec.agent_name else "--append-system-prompt"
    return (flag, spec.prompt_file_path)


def project_pi_spec_to_cli_args(
    spec: ResolvedLaunchSpec,
    *,
    base_command: tuple[str, ...],
) -> list[str]:
    command: list[str] = list(base_command)
    passthrough_tail = spec.extra_args
    for flags in _OWNED_FLAGS:
        if _has_flag(passthrough_tail, flags):
            raise ValueError(
                f"Meridian sets {'/'.join(flags)} on Pi launches; "
                "remove it from the passthrough arguments"
            )
    reject_passthrough_tool_flags(passthrough_tail, spec.permission_policy)

    model = (spec.model or "").strip()
    model_in_passthrough = _has_flag(passthrough_tail, _MODEL_FLAGS)
    if model:
        command.extend(("--model", model))

    # The effort was chosen for Meridian's model, not for one the passthrough names.
    thinking_level = None if model_in_passthrough else project_pi_thinking_level(spec.effort)
    if thinking_level is not None:
        command.extend(("--thinking", thinking_level))

    for flags, has_managed_value in (
        (_MODEL_FLAGS, bool(model)),
        (_THINKING_FLAGS, thinking_level is not None),
    ):
        if has_managed_value and _has_flag(passthrough_tail, flags):
            logger.debug(
                "Pi projection known managed flag %s also present in extra_args; "
                "user tail value wins by last-wins semantics",
                flags[0],
            )

    command.extend(_system_prompt_args(spec))
    command.extend(project_identity(spec.native_identity))
    permissions, _ = compile_pi_permissions(spec)
    command.extend(project_pi_permission_args(permissions))

    if not (spec.interactive or spec.load_all_pi_extensions):
        command.append("--no-extensions")
    permission_entrypoints = (
        resolve_pi_permissions_entrypoint() if permissions.extension_policy is not None else ()
    )
    for extension_entrypoint in dict.fromkeys(
        (*spec.pi_extension_entrypoints, *permission_entrypoints)
    ):
        command.extend(("-e", extension_entrypoint))

    command.extend(passthrough_tail)

    if spec.interactive and spec.prompt:
        # Pi treats a leading @ as a file reference even after --; a leading
        # space keeps the initial user message literal without changing content.
        prompt = check_prompt_argument(spec.prompt)
        if prompt.startswith("@"):
            prompt = f" {prompt}"
        command.extend(("--", prompt))

    return command


_check_projection_drift(
    ResolvedLaunchSpec,
    projected=_PROJECTED_FIELDS,
    delegated=_DELEGATED_FIELDS,
)


__all__ = [
    "_DELEGATED_FIELDS",
    "_PROJECTED_FIELDS",
    "_check_projection_drift",
    "project_pi_spec_to_cli_args",
]
