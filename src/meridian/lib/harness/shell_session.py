"""Harness adapter seam for shells that don't inherit a Meridian session."""

from collections.abc import Mapping
from pathlib import Path

from meridian.lib.core.types import SpawnId


def resolve_shell_session(
    environ: Mapping[str, str], project_root: Path | None
) -> tuple[SpawnId, str, Path] | None:
    from meridian.lib.harness.agy.shell_session import resolve

    return resolve(environ, project_root)
