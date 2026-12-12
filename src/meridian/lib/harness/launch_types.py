"""Neutral launch types shared between harness adapters and launch orchestration.

Placed in ``meridian.lib.harness`` (not ``meridian.lib.space``) to avoid
import-cycle pressure from ``space/__init__.py`` which eagerly imports
``space.launch``.
"""

from typing import Literal

from pydantic import BaseModel, ConfigDict, Field

from meridian.lib.core.execution_policy import ResolvedExecutionPolicy


class SessionSeed(BaseModel):
    """Adapter's session decisions, resolved early (before process starts)."""

    model_config = ConfigDict(frozen=True)

    session_id: str = ""
    session_args: tuple[str, ...] = ()


class PluginPrimaryLaunch(BaseModel):
    """Resolved primary launch settings handed to a plugin-hosted harness."""

    model_config = ConfigDict(frozen=True)

    project_root: str
    control_root: str
    task_cwd: str | None = None
    task_dir_pinned: bool = False
    work_id: str | None = None
    prompt: str = ""
    model: str | None = None
    agent: str | None = None
    agent_path: str = ""
    skills: tuple[str, ...] = ()
    skill_paths: tuple[str, ...] = ()
    context_from_chat_id: str | None = None
    context_from_history_id: str | None = None
    continue_spawn_id: str | None = None
    execution_policy: ResolvedExecutionPolicy = Field(default_factory=ResolvedExecutionPolicy)


class ManagedPrimaryPreview(BaseModel):
    """Non-executing description of the actual managed launch stages."""

    model_config = ConfigDict(frozen=True)
    backend_command: tuple[str, ...]
    bootstrap_method: Literal["GET", "POST"]
    bootstrap_path: str
    bootstrap_payload: dict[str, object]
    attach_command: tuple[str, ...]
    steps: tuple[str, ...]
    model: str | None = None
    requested_model: str | None = None
    native_observations: Literal["unavailable (dry-run)"] = "unavailable (dry-run)"
