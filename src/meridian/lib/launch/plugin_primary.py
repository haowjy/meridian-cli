"""Read-only startup hints and unsupported options for plugin-held primaries.

Startup can recognize a pinned harness or continue target before routing. Execution
uses the resolved harness instead: these primaries exec without a runner-owned row.
"""

from __future__ import annotations

from collections.abc import Mapping
from pathlib import Path

from meridian.lib.harness.bundle import PluginPrimaryPorts
from meridian.lib.harness.plugin_hosted import is_plugin_hosted


def is_plugin_primary_launch(
    *, harness: str | None, continue_ref: str | None, project_root: Path
) -> bool:
    """Whether startup can identify a plugin-held primary before routing.

    ``--continue`` is resolved read-only. A reference that does not resolve prints nothing
    here; the launch resolves it again and refuses with the real reason.
    """

    if harness is not None:
        return is_plugin_hosted(harness)
    if continue_ref is None or not continue_ref.strip():
        return False
    from meridian.lib.ops.reference import resolve_session_reference

    try:
        return is_plugin_hosted(
            resolve_session_reference(project_root, continue_ref.strip()).harness
        )
    except ValueError:
        return False


def refuse_unreachable_options(
    harness: str,
    given: Mapping[str, bool],
    passthrough: tuple[str, ...],
    ports: PluginPrimaryPorts,
) -> None:
    """Refuse the options the harness's launch command cannot honour, each with its reason."""

    problems = [
        f"{flag}: {ports.refused_options[flag]}"
        for flag, present in given.items()
        if present and flag in ports.refused_options
    ]
    problems.extend(
        f"{flag}: {reason}"
        for flag, reason in ports.refused_passthrough.items()
        if any(arg.split("=", 1)[0] == flag for arg in passthrough)
    )
    if problems:
        raise ValueError(
            f"`meridian {harness}` uses a plugin-held session and cannot honour:\n  "
            + "\n  ".join(problems)
        )


__all__ = ["is_plugin_primary_launch", "refuse_unreachable_options"]
