from __future__ import annotations

from meridian.lib.harness.projections._guards import (
    check_projection_drift as _check_projection_drift,
)
from meridian.lib.harness.projections._prompt_arg import check_prompt_argument
from meridian.lib.harness.projections.project_pi_common import project_pi_args
from meridian.lib.launch.launch_types import ResolvedLaunchSpec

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


def project_pi_native_tui_spec_to_cli_args(
    spec: ResolvedLaunchSpec,
    *,
    base_command: tuple[str, ...],
) -> list[str]:
    command = project_pi_args(spec, base_command=base_command, ambient_extensions=True)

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
    "project_pi_native_tui_spec_to_cli_args",
]
