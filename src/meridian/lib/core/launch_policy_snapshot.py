from __future__ import annotations

from pathlib import Path
from typing import Any, cast

from pydantic import BaseModel, ConfigDict, Field, model_validator

from meridian.lib.core.domain import (
    AppendInstructionPiece,
    AvailableSkillEntry,
    SkillContent,
    SkillDeliveryMode,
)
from meridian.lib.core.execution_policy import ResolvedExecutionPolicy
from meridian.lib.core.tools import ToolRule, ToolsField


class LaunchPolicySnapshot(BaseModel):
    """Durable JSON-safe resolved launch contract persisted with a spawn row."""

    model_config = ConfigDict(frozen=True)

    model: str
    harness: str
    agent: str | None = None
    agent_opt_out: bool = False
    agent_profile: dict[str, object] | None = None
    skills: tuple[str, ...] = ()
    # Caller's unexpanded ``--skills`` input (including carried skills on a fork), distinct from
    # ``skills`` which holds the expanded ``resolved_skills.skill_names``. None when not recorded
    # (snapshots an older build wrote): ``--fork`` falls back to ``skills`` then. An empty tuple
    # means no ``--skills`` were requested, so ``--fork`` does not pin agent-expanded skills.
    requested_skills: tuple[str, ...] | None = None
    # Subagents returned by Mars in the launch bundle (including skill-declared ones on profile-less
    # ``--skills`` launches). Empty on snapshots an older build wrote.
    subagents: tuple[str, ...] = ()
    loaded_skills: tuple[SkillContent, ...] = ()
    # On-demand skills the first launch listed under `# Available Skills`. Only names,
    # types and paths: an exact continue recomposes the same listing without
    # re-resolving the bundle. Empty on snapshots an older build wrote.
    available_skills: tuple[AvailableSkillEntry, ...] = ()
    extra_args: tuple[str, ...] = ()
    env: dict[str, str] = Field(default_factory=dict)
    execution_policy: ResolvedExecutionPolicy = Field(default_factory=ResolvedExecutionPolicy)
    tool_rules: tuple[ToolRule, ...] = ()
    # False when the row's writer did not record rules (the ``agy`` plugin's rows): a continue
    # then asks Mars for the agent's current rules instead of sending ``tool_rules``. A flag,
    # not ``tool_rules=None``, because session updates drop ``None`` fields when written.
    # A row from before the flag has no key and reads True: its rules are what it recorded.
    tool_rules_recorded: bool = True
    # Candidate platform denies named by Mars for this harness. A snapshot written before
    # this field replays with the names a fresh Mars bundle gives for the same harness.
    platform_tool_rules: tuple[ToolRule, ...] = ()
    # Pre-rules shape; only snapshots an older build wrote still carry it. Never written.
    tools: ToolsField | None = None
    # Legacy read-only compatibility. Older snapshots stored native permission
    # names here; replay deliberately ignores them because they are not MCP config.
    mcp_tools: tuple[str, ...] = ()
    matched_policy_rule: str | None = None
    model_selection_requested_token: str | None = None
    model_selection_selected_token: str | None = None
    model_selection_canonical_id: str | None = None
    model_selection_provider_constraint: str | None = None
    model_selection_harness_provenance: str | None = None
    model_selection_harness_model_id: str | None = None
    # The models.dev row Mars named for this launch (`routing.catalog_row`); prices the usage
    # at finalize. Absent on snapshots an older build wrote: those get no cost estimate.
    model_selection_catalog_row: dict[str, object] | None = None
    field_provenance: dict[str, str] = Field(default_factory=dict)
    selection_report: dict[str, object] | None = None
    # Older builds also wrote `bundle_inventory_prompt`; reads ignore it.
    # A snapshot an older build wrote has no mode; those launches delivered inline.
    skill_delivery: SkillDeliveryMode = "inline"
    # Per-model and per-agent instructions resolved by Mars. None when not recorded (snapshots
    # an older build or the agy plugin wrote): the next continue resolves and stores them.
    # An empty tuple means resolved with no instructions.
    append_instructions: tuple[AppendInstructionPiece, ...] | None = None
    # The per-model block the harness session holds, written only once the harness accepted it.
    # None is unknown: a launch set out to change the block and has not recorded that it did.
    # ``held_instructions_digest`` decides; this is kept true only for an older build that
    # continues the session and knows no other.
    held_append_instructions: str | None = ""
    # For a harness whose sessions keep the instructions they started with (Codex): which
    # ones this launch composed, and which ones the session holds. The second is written only
    # once the harness accepted them. None is unknown: an older build wrote the session, or a
    # launch set out to change them and has not recorded that it did.
    instructions_digest: str | None = None
    held_instructions_digest: str | None = None
    # The system prompt the harness recorded for this session is not this launch's: the session
    # is a copy of another one, or its model changed to one with its own instructions. Claude
    # reuses its record. It stays true on every continue, since the record is never replaced.
    ignore_recorded_prompt: bool = False

    @model_validator(mode="before")
    @classmethod
    def _name_agent_by_filename(cls, data: Any) -> Any:
        """Before 0.44 a snapshot named its agent by the profile's ``name:``. Mars finds an
        agent only by filename, so one that differs would replay without the agent's rules."""

        if not isinstance(data, dict):
            return cast("object", data)
        row = cast("dict[str, object]", data)
        profile = row.get("agent_profile")
        if not isinstance(profile, dict):
            return row
        profile_row = cast("dict[str, object]", profile)
        stem = Path(str(profile_row.get("path") or "")).stem
        if not stem or not row.get("agent") or row["agent"] != profile_row.get("name"):
            return row
        return {**row, "agent": stem, "agent_profile": {**profile_row, "name": stem}}


__all__ = ["LaunchPolicySnapshot"]
