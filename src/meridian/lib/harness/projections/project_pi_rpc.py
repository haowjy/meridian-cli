from __future__ import annotations

from meridian.lib.harness.projections._guards import (
    check_projection_drift as _check_projection_drift,
)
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
        "projected_roots",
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
        "prompt",
        "settings_file_path",
        "base_instructions",
        "developer_instructions",
        "user_turn_content",
        "skills",
        "reference_items",
        "task_cwd",
        "opencode_version",
    }
)


def project_pi_spec_to_cli_args(
    spec: ResolvedLaunchSpec,
    *,
    base_command: tuple[str, ...],
) -> list[str]:
    return project_pi_args(
        spec,
        base_command=base_command,
        ambient_extensions=spec.load_all_pi_extensions,
    )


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
