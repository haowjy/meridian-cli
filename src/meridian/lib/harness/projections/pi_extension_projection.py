from __future__ import annotations

import os
from dataclasses import dataclass
from pathlib import Path
from typing import Final, Literal

from meridian.lib.harness.pi_paths import (
    resolve_meridian_pi_extension_root,
    resolve_pi_default_user_extension_dir,
)

_EXTENSION_SOURCE_ROOT_OVERRIDE: Final[str] = "MERIDIAN_PI_EXTENSION_SOURCE_ROOT"


class PiExtensionProjectionError(RuntimeError):
    """Raised when required Pi extension artifacts cannot be projected."""


PiPromptMode = Literal["replace", "append", "none"]


@dataclass(frozen=True)
class PiExtensionLaunchProfile:
    """Resolved extension toggles for one Pi launch."""

    background_tasks_enabled: bool
    spawn_watch_enabled: bool
    interactive: bool
    prompt_mode: PiPromptMode
    session_boundary_enabled: bool = True


def resolve_pi_permissions_entrypoint() -> tuple[str, ...]:

    return (_resolve_bundle_entrypoint("meridian-permissions"),)


def resolve_pi_extension_entrypoints(
    profile: PiExtensionLaunchProfile,
) -> tuple[str, ...]:

    entrypoints: list[str] = []
    if profile.interactive:
        # Pi runs session_shutdown handlers one at a time in load order. Loaded first,
        # meridian-message closes its socket before a slow handler (managed-bash waits on
        # background tasks) can leave it accepting messages for a session being replaced.
        entrypoints.append(_resolve_bundle_entrypoint("meridian-message"))
    if profile.background_tasks_enabled:
        entrypoints.append(_resolve_bundle_entrypoint("managed-bash"))
    if profile.spawn_watch_enabled:
        entrypoints.append(_resolve_bundle_entrypoint("meridian-spawn-watch"))
    if profile.session_boundary_enabled:
        entrypoints.append(_resolve_bundle_entrypoint("session-boundary"))
    # Each one restores what Pi leaves out under the prompt flag this launch passes;
    # with no prompt flag Pi already discovers APPEND_SYSTEM.md and keeps its own rules.
    if profile.prompt_mode == "replace":
        entrypoints.append(_resolve_bundle_entrypoint("tool-rules"))
    elif profile.prompt_mode == "append":
        entrypoints.append(_resolve_bundle_entrypoint("user-append-prompt"))
    if profile.interactive:
        entrypoints.append(_resolve_bundle_entrypoint("meridian-idle"))
    return tuple(entrypoints)


def discover_pi_extension_entrypoints_under(root: Path) -> tuple[str, ...]:

    if not root.is_dir():
        return ()

    discovered: list[str] = []
    for child in sorted(root.iterdir()):
        if not child.is_dir():
            continue
        entrypoint = child / "index.js"
        if entrypoint.is_file():
            discovered.append(str(entrypoint.resolve()))
    return tuple(discovered)


def resolve_extra_pi_extension_entrypoints(
    extra_extension_paths: tuple[Path, ...],
) -> tuple[str, ...]:

    entrypoints: list[str] = []
    for root in extra_extension_paths:
        entrypoints.extend(discover_pi_extension_entrypoints_under(root))
    return tuple(entrypoints)


def _resolve_bundle_entrypoint(extension_name: str) -> str:
    source_root = _resolve_extension_source_root()
    source_path = source_root / extension_name / "index.js"
    if source_path.is_file():
        return str(source_path.resolve())

    install_root = resolve_meridian_pi_extension_root()
    install_path = install_root / extension_name / "index.js"
    if install_path.is_file():
        return str(install_path.resolve())

    raise PiExtensionProjectionError(
        "Missing Pi extension artifact: "
        f"{source_path}. Build Pi extensions first "
        "(cd src/meridian/pi_runtime && pnpm run build:extensions) "
        f"or install bundles under {install_root}."
    )


def _resolve_extension_source_root() -> Path:
    override = os.environ.get(_EXTENSION_SOURCE_ROOT_OVERRIDE)
    if override:
        return Path(override).expanduser().resolve()

    return Path(__file__).resolve().parents[3] / "pi_runtime" / "dist" / "extensions"


def default_extra_extension_path() -> Path:

    return resolve_pi_default_user_extension_dir()


__all__ = [
    "PiExtensionLaunchProfile",
    "PiExtensionProjectionError",
    "PiPromptMode",
    "default_extra_extension_path",
    "discover_pi_extension_entrypoints_under",
    "resolve_extra_pi_extension_entrypoints",
    "resolve_pi_extension_entrypoints",
    "resolve_pi_permissions_entrypoint",
]
