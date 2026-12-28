import json
import shlex
from collections.abc import Sequence
from datetime import UTC, datetime
from pathlib import Path
from typing import Literal, NotRequired, TypedDict

from pydantic import BaseModel, ConfigDict, Field, computed_field, field_validator, model_serializer

from meridian.lib.core.domain import (
    FAILURE_SPAWN_STATUSES,
    SpawnStatus,
    is_active_spawn_status,
    is_terminal_spawn_status,
)
from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.core.permission_policy import EnforcementReport, format_report_lines
from meridian.lib.core.util import FormatContext
from meridian.lib.harness.launch_types import OutgoingRequest
from meridian.lib.launch.request import InheritedOverrides, NetworkOverrides, SessionRequest
from meridian.lib.machines.caller import command_for_reader
from meridian.lib.ops.mars import MarsModelRow, MarsRoute
from meridian.lib.ops.spawn.display import agent_label, duration_text, primary_status
from meridian.lib.platform import get_home_path
from meridian.lib.platform.mux import MuxTerminal
from meridian.lib.state.spawn.model import RunBoundaryOutcome
from meridian.lib.state.usage_limit import UsageLimit


def task_dir_line(task_cwd: str | None, work_id: str | None) -> str:
    """The line telling a reader where a spawn was told to edit; shared by every spawn header."""

    task_line = f"Spawn is instructed to implement in this task dir: {task_cwd}"
    work_value = (work_id or "").strip()
    if work_value:
        task_line += f"  (work: {work_value})"
    return task_line


# The Pi extension's per-report bound (``MAX_REPORT_BYTES``).
DELIVERY_MAX_BYTES = 64 * 1024
_REPORT_FRAME_BYTES = 160


def bound_delivery_reports(
    rows: Sequence["SpawnDetailOutput"],
) -> tuple["SpawnDetailOutput", ...]:
    """Fit a delivery's inline reports, with its headers, in ``DELIVERY_MAX_BYTES``.

    The reports share what the headers leave, equally; the Claude mod caps a collect's whole
    output at 1 MiB and the Pi extension caps a notification at 64 KiB. The same bound applies
    to ``spawn wait``'s owed spawns, so one rendering rule serves both.
    """

    with_reports = [row for row in rows if row.report_body is not None]
    if not with_reports:
        return tuple(rows)
    headers = len(
        render_delivery([row.model_copy(update={"report_body": None}) for row in rows]).encode()
    )
    share = max(0, (DELIVERY_MAX_BYTES - headers) // len(with_reports) - _REPORT_FRAME_BYTES)
    bounded: list[SpawnDetailOutput] = []
    for row in rows:
        body = row.report_body
        if body is not None and len(encoded := body.encode("utf-8")) > share:
            body = (
                encoded[:share].decode("utf-8", errors="ignore")
                + f"\n[Report truncated after {share} bytes]"
            )
            row = row.model_copy(update={"report_body": body})
        bounded.append(row)
    return tuple(bounded)


def render_delivery(rows: Sequence["SpawnDetailOutput"], *, inline_reports: bool = False) -> str:
    """Render terminal child details with any inline reports already fitted.

    By default only past runs carry a body, since ``spawn show`` would describe
    the next run. A caller requesting inline reports can also attach current bodies.
    """

    rendered: list[str] = []
    for row in rows:
        outcome: list[str] = []
        if row.duration_secs is not None:
            outcome.append(f"{row.duration_secs:.1f}s")
        outcome.append(f"exit {row.exit_code}")
        if row.failure_reason is not None:
            outcome.append("result error")
        lines = [
            f"{row.spawn_id} {row.status} ({', '.join(outcome)})",
            f"Worker: {row.model} ({row.harness})",
        ]
        lines.extend(row.failure_lines())
        if (
            row.authority_root is not None
            and row.task_cwd is not None
            and row.task_cwd != row.authority_root
        ):
            lines.append(task_dir_line(row.task_cwd, row.work_id))
        if row.report_body is None:
            lines.append(command_for_reader(f"meridian spawn show {row.spawn_id}"))
        else:
            lines.append(
                "Report:"
                if inline_reports
                else "Report of this run (the spawn has since continued):"
            )
            lines.append(row.report_body)
        rendered.append("\n".join(lines))
    return "\n\n".join(rendered)


def _spawn_wire(spawn: "SpawnDetailOutput") -> dict[str, object]:
    wire = spawn.to_cli_wire()
    transcript_command = spawn.transcript_command()
    if transcript_command is not None:
        wire["transcript_command"] = transcript_command
    return wire


def _empty_template_vars() -> dict[str, str]:
    return {}


def normalize_goal(goal: str | None) -> str | None:
    if goal is None:
        return None
    normalized = goal.strip()
    if not normalized:
        raise ValueError("--goal cannot be empty")
    return normalized


def build_goal_contract_preview(goal: str | None) -> str | None:
    normalized_goal = normalize_goal(goal)
    if normalized_goal is None:
        return None
    from meridian.lib.launch.prompt import build_goal_instruction

    return build_goal_instruction(normalized_goal)


def _truncate_cell(value: str, *, max_chars: int) -> str:
    compact = " ".join(value.split()).strip()
    if len(compact) <= max_chars:
        return compact
    return f"{compact[: max_chars - 3].rstrip()}..."


def _caller_wait_sentence(command: str) -> str:
    return f"Nothing will tell you when it finishes; to wait for it, run `{command}` here."


def _background_wait_note(spawn_id: str) -> str:
    return (
        f"Background spawn submitted.\n"
        f"Spawn id: {spawn_id}\n"
        f"\n"
        f"After spawning all subagents, you MUST run:\n"
        f"\n"
        f"  meridian spawn wait\n"
        f"\n"
        f"This waits for running spawns and returns owed finished results for this chat.\n"
        f"Or wait for this spawn only: meridian spawn wait {spawn_id}"
    )


class SpawnLaunchOptionUpdates(TypedDict):
    dry_run: bool
    verbose: bool
    quiet: bool
    stream: bool
    background: bool
    project_root: str | None
    timeout: float | None
    resident_rearm_budget: int | None
    approval: str | None
    autocompact: int | None
    autocompact_pct: NotRequired[int | None]
    effort: str | None
    sandbox: str | None
    network: NetworkOverrides
    harness: str | None
    passthrough_args: tuple[str, ...]
    debug: bool
    task_ping_interval: str | None
    task_ping_reset_on_activity: bool | None
    env: tuple[str, ...]
    ignore_direnv: bool | None


class SpawnLaunchOptions(BaseModel):
    model_config = ConfigDict(frozen=True)

    dry_run: bool = False
    verbose: bool = False
    quiet: bool = False
    stream: bool = False
    background: bool = False
    project_root: str | None = None
    timeout: float | None = None
    resident_rearm_budget: int | None = None
    approval: str | None = None
    autocompact: int | None = None
    autocompact_pct: int | None = None
    effort: str | None = None
    sandbox: str | None = None
    network: NetworkOverrides = NetworkOverrides()
    harness: str | None = None
    passthrough_args: tuple[str, ...] = ()
    debug: bool = False
    task_ping_interval: str | None = None
    task_ping_reset_on_activity: bool | None = None
    env: tuple[str, ...] = ()
    ignore_direnv: bool | None = None

    def launch_option_updates(self) -> SpawnLaunchOptionUpdates:
        return {
            "dry_run": self.dry_run,
            "verbose": self.verbose,
            "quiet": self.quiet,
            "stream": self.stream,
            "background": self.background,
            "project_root": self.project_root,
            "timeout": self.timeout,
            "resident_rearm_budget": self.resident_rearm_budget,
            "approval": self.approval,
            "autocompact": self.autocompact,
            "autocompact_pct": self.autocompact_pct,
            "effort": self.effort,
            "sandbox": self.sandbox,
            "network": self.network,
            "harness": self.harness,
            "passthrough_args": self.passthrough_args,
            "debug": self.debug,
            "task_ping_interval": self.task_ping_interval,
            "task_ping_reset_on_activity": self.task_ping_reset_on_activity,
            "env": self.env,
            "ignore_direnv": self.ignore_direnv,
        }


class SpawnCreateInput(SpawnLaunchOptions):
    prompt: str = ""
    goal: str | None = None
    model: str | None = None
    files: tuple[str, ...] = ()
    context_from: tuple[str, ...] = ()
    template_vars: tuple[str, ...] = ()
    agent: str | None = None
    agent_opt_out: bool = False
    skills: tuple[str, ...] = ()
    desc: str = ""
    work: str = ""
    task_dir: str | None = None
    caller_cwd: str | None = None
    session: SessionRequest = SessionRequest()
    inherited_overrides: InheritedOverrides = Field(default_factory=InheritedOverrides)
    launch_policy_snapshot: LaunchPolicySnapshot | None = None

    @field_validator("goal", mode="before")
    @classmethod
    def _normalize_goal(cls, value: object) -> object:
        if value is None or not isinstance(value, str):
            return value
        return normalize_goal(value)


# A continue runs a launch like a create, so its output reads the same.
_LAUNCH_COMMANDS = ("spawn.create", "spawn.continue")


class SpawnActionOutput(BaseModel):
    """Spawn action result: ``to_cli_wire()`` is its JSON contract."""

    model_config = ConfigDict(frozen=True)

    command: str
    status: str
    spawn_id: str | None = None
    message: str | None = None
    error: str | None = None
    current_depth: int | None = None
    max_depth: int | None = None
    model: str | None = None
    harness_id: str | None = None
    warning: str | None = None
    caller_wait_command: str | None = None
    """For a ``--bg`` spawn asked for from another machine or outside a session: the command
    that waits for it from there. Nothing tells that caller when it finishes."""
    agent: str | None = None
    agent_path: str | None = None
    skills: tuple[str, ...] = ()
    skill_paths: tuple[str, ...] = ()
    reference_files: tuple[str, ...] = ()
    template_vars: dict[str, str] = Field(default_factory=_empty_template_vars)
    context_from_resolved: tuple[str, ...] = ()
    report: str | None = None
    composed_prompt: str | None = None
    append_instructions: str | None = None
    goal: str | None = None
    model_selection_requested_token: str | None = None
    model_selection_canonical_id: str | None = None
    model_selection_harness_provenance: str | None = None
    matched_policy_rule: str | None = None
    selection_report: dict[str, object] | None = None
    terminal_surface_mode: str | None = None
    project_root: str | None = None
    project_root_source: str | None = None
    runtime_root: str | None = None
    runtime_root_source: str | None = None
    identity_created: bool = False
    authority_root: str | None = None
    task_cwd: str | None = None
    reference_anchor: str | None = None
    task_cwd_source: str | None = None
    task_cwd_work_item: str | None = None
    cli_command: tuple[str, ...] = ()
    harness_requests: tuple[OutgoingRequest, ...] = ()
    permission_report: EnforcementReport = ()
    exit_code: int | None = None
    duration_secs: float | None = None
    usage_limit: UsageLimit | None = None
    background: bool = False
    forked_from: str | None = None
    session_log_available: bool | None = None

    @computed_field
    @property
    def goal_contract_preview(self) -> str | None:
        return build_goal_contract_preview(self.goal)

    def _has_distinct_task_cwd(self) -> bool:
        if self.authority_root is None or self.task_cwd is None:
            return False
        return self.task_cwd != self.authority_root

    def _transcript_command(self) -> str | None:
        if self.command not in _LAUNCH_COMMANDS or self.spawn_id is None or self.background:
            return None
        if self.session_log_available is False:
            return None
        if self.session_log_available is not True and self.status == "failed":
            return None
        return command_for_reader(f"meridian session log {self.spawn_id}")

    def to_wire(self) -> dict[str, object]:
        wire: dict[str, object] = {"status": self.status}
        if self.identity_created:
            wire["identity_created"] = True
        if self.spawn_id is not None:
            wire["spawn_id"] = self.spawn_id
            if self.background and self.status == "running":
                wire.update(self._background_wait_fields(self.spawn_id))
        if self.forked_from is not None:
            wire["forked_from"] = self.forked_from
        if self.duration_secs is not None:
            wire["duration_secs"] = round(self.duration_secs, 2)
        if self.report is not None:
            wire["report"] = self.report
        if self.error is not None:
            wire["error"] = self.error
        if self.spawn_id is not None:
            wire.update(_usage_limit_wire(self.spawn_id, self.usage_limit))
        if (pointer := failure_pointer(self.agent, self.status)) is not None:
            wire["failure_pointer"] = pointer
        if self.status == "failed" and self.spawn_id is None:
            if self.message is not None:
                wire["message"] = self.message
            if self.model is not None:
                wire["model"] = self.model
            if self.harness_id is not None:
                wire["harness_id"] = self.harness_id
        if self.warning is not None:
            wire["warning"] = self.warning
            wire["warnings"] = self.warning.splitlines()
        if self.exit_code is not None:
            wire["exit_code"] = self.exit_code
        if self.context_from_resolved:
            wire["context_from_resolved"] = list(self.context_from_resolved)
        include_task_context = (
            self.status == "dry-run"
            or (self.status == "failed" and self.spawn_id is None)
            or self._has_distinct_task_cwd()
        )
        if include_task_context:
            if self.task_cwd is not None:
                wire["task_cwd"] = self.task_cwd
            if self.task_cwd_source is not None:
                wire["task_cwd_source"] = self.task_cwd_source
            if self.task_cwd_work_item is not None:
                wire["task_cwd_work_item"] = self.task_cwd_work_item
            if self.reference_anchor is not None:
                wire["reference_anchor"] = self.reference_anchor
        if self.selection_report is not None:
            wire["selection_report"] = self.selection_report
        transcript_command = self._transcript_command()
        if transcript_command is not None:
            wire["transcript_command"] = transcript_command
        if self.status == "dry-run":
            if self.project_root is not None or self.runtime_root is not None:
                wire["resolved_authority"] = {
                    key: value
                    for key, value in {
                        "project_root": self.project_root,
                        "project_root_source": self.project_root_source,
                        "runtime_root": self.runtime_root,
                        "runtime_root_source": self.runtime_root_source,
                    }.items()
                    if value is not None
                }
            if self.model is not None:
                wire["model"] = self.model
            if self.harness_id is not None:
                wire["harness_id"] = self.harness_id
            if self.agent is not None:
                wire["agent"] = self.agent
            if self.agent_path is not None:
                wire["agent_path"] = self.agent_path
            if self.skills:
                wire["skills"] = list(self.skills)
            if self.skill_paths:
                wire["skill_paths"] = list(self.skill_paths)
            if self.reference_files:
                wire["reference_files"] = list(self.reference_files)
            if self.template_vars:
                wire["template_vars"] = dict(self.template_vars)
            if self.composed_prompt is not None:
                wire["composed_prompt"] = self.composed_prompt
            if self.append_instructions:
                wire["append_instructions"] = self.append_instructions
            if self.goal is not None:
                wire["goal"] = self.goal
            goal_contract_preview = self.goal_contract_preview
            if goal_contract_preview is not None:
                wire["goal_contract_preview"] = goal_contract_preview
            if self.model_selection_requested_token is not None:
                wire["model_selection"] = {
                    "requested_token": self.model_selection_requested_token,
                    "canonical_model_id": self.model_selection_canonical_id,
                    "harness_provenance": self.model_selection_harness_provenance,
                }
            if self.matched_policy_rule is not None:
                wire["matched_policy_rule"] = self.matched_policy_rule
            if self.terminal_surface_mode is not None:
                wire["terminal_surface_mode"] = self.terminal_surface_mode
            if self.cli_command:
                wire["cli_command"] = list(self.cli_command)
            if self.harness_requests:
                wire["harness_requests"] = [
                    request.model_dump() for request in self.harness_requests
                ]
            if self.permission_report:
                wire["permission_report"] = [line.to_wire() for line in self.permission_report]
        return wire

    def _background_wait_fields(self, spawn_id: str) -> dict[str, object]:
        """How to wait for a running ``--bg`` spawn, as its caller can."""

        caller_command = self.caller_wait_command
        fields: dict[str, object] = {
            "note": _background_wait_note(spawn_id)
            if caller_command is None
            else _caller_wait_sentence(caller_command),
            "terminal": False,
            "wait_required": True,
            "wait_command": caller_command or "meridian spawn wait",
        }
        if caller_command is not None:
            fields["caller_wait_command"] = caller_command
        return fields

    def to_cli_wire(self) -> dict[str, object]:
        return self.to_wire()

    def to_cli_output(
        self,
        *,
        format: str,
    ) -> object:
        if format != "json":
            return self
        return self.to_cli_wire()

    def format_text(self, ctx: FormatContext | None = None) -> str:
        effective_ctx = ctx or FormatContext()
        if (
            self.command in _LAUNCH_COMMANDS
            and is_terminal_spawn_status(self.status)
            and not self.background
            and effective_ctx.verbosity == 0
        ):
            return self._format_terminal_text()
        return self._format_default_text()

    def _format_terminal_text(self) -> str:
        if self.spawn_id is None:
            return self._format_default_text()
        duration_suffix = ""
        if self.duration_secs is not None:
            duration_suffix = f" ({self.duration_secs:.1f}s)"
        lines = [f"{self.spawn_id} {self.status}{duration_suffix}"]
        if self.error:
            lines.append(f"Error: {self.error}")
        lines.extend(usage_limit_lines(self.spawn_id, self.usage_limit))
        pointer = failure_pointer(self.agent, self.status)
        if pointer is not None:
            lines.append(pointer)
        if self._has_distinct_task_cwd():
            task_line = f"Spawn is instructed to implement in this task dir: {self.task_cwd}"
            attribution: list[str] = []
            if self.task_cwd_work_item:
                attribution.append(f"work: {self.task_cwd_work_item}")
            if self.task_cwd_source:
                attribution.append(self.task_cwd_source)
            if attribution:
                task_line += "  (" + ", ".join(attribution) + ")"
            lines.append(task_line)
            if self.reference_anchor:
                lines.append(f"Reference anchor: {self.reference_anchor}")
        report_text = (self.report or "").strip()
        if report_text:
            lines.append("")
            lines.append(report_text)
        elif self.status == "succeeded":
            lines.append("")
            lines.append("(no report)")
        transcript_command = self._transcript_command()
        if transcript_command is not None:
            lines.append("")
            lines.append(f"Transcript: {transcript_command}")
        return "\n".join(lines)

    def _format_default_text(self) -> str:
        if self.background and self.status == "running" and self.spawn_id and not self.message:
            return _background_wait_note(self.spawn_id)

        lines: list[str] = []
        if self.message:
            lines.append(self.message)
        else:
            lines.append(f"Spawn {self.status}.")
        if self.spawn_id:
            lines.append(f"Spawn id: {self.spawn_id}")
        if self.forked_from:
            lines.append(f"Forked from: {self.forked_from}")
        if self.model and self.harness_id:
            lines.append(f"Model: {self.model} ({self.harness_id})")
        elif self.model:
            lines.append(f"Model: {self.model}")
        if self.status == "dry-run" and self.model_selection_harness_provenance:
            lines.append(f"Routing: {self.model_selection_harness_provenance}")
        if self.status == "dry-run" and self.matched_policy_rule:
            lines.append(f"Matched policy rule: {self.matched_policy_rule}")
        if self.status == "dry-run" and self.project_root:
            lines.append(f"Project root: {self.project_root}")
            if self.project_root_source:
                lines.append(f"Project root source: {self.project_root_source}")
        if self.status == "dry-run" and self.runtime_root:
            lines.append(f"Write root: {self.runtime_root}")
            if self.runtime_root_source:
                lines.append(f"Write root source: {self.runtime_root_source}")
        if self.authority_root and self.task_cwd and self.task_cwd != self.authority_root:
            task_line = f"Spawn is instructed to implement in this task dir: {self.task_cwd}"
            attribution: list[str] = []
            if self.task_cwd_work_item:
                attribution.append(f"work: {self.task_cwd_work_item}")
            if self.task_cwd_source:
                attribution.append(self.task_cwd_source)
            if attribution:
                task_line += "  (" + ", ".join(attribution) + ")"
            lines.append(task_line)
            if self.reference_anchor:
                lines.append(f"Reference anchor: {self.reference_anchor}")
        elif self.authority_root:
            lines.append(f"CWD: {self.authority_root}")
        if self.status == "dry-run" and self.goal is not None:
            lines.append(f"Goal: {self.goal}")
            goal_contract_preview = self.goal_contract_preview
            if goal_contract_preview is not None:
                lines.append("")
                lines.append("Completion contract preview:")
                lines.append("")
                lines.append(goal_contract_preview)
        if self.error:
            lines.append(f"Error: {self.error}")
        if self.spawn_id is not None:
            lines.extend(usage_limit_lines(self.spawn_id, self.usage_limit))
        if (pointer := failure_pointer(self.agent, self.status)) is not None:
            lines.append(pointer)
        if self.cli_command:
            lines.append(shlex.join(self.cli_command))
        if self.harness_requests:
            lines.append("Then sent to it:")
            lines.extend(
                f"  {request.method} {json.dumps(request.params, ensure_ascii=False)}"
                for request in self.harness_requests
            )
        if self.permission_report:
            lines.append("Permissions:")
            lines.extend(format_report_lines(self.permission_report))
        if self.status == "dry-run" and self.append_instructions:
            lines.append("")
            lines.append(self.append_instructions)
        if self.exit_code is not None:
            lines.append(f"Exit code: {self.exit_code}")
        transcript_command = self._transcript_command()
        if transcript_command is not None:
            report_text = (self.report or "").strip()
            if report_text:
                lines.append("")
                lines.append(report_text)
            lines.append(f"Transcript: {transcript_command}")
        if self.caller_wait_command is not None:
            lines.append(_caller_wait_sentence(self.caller_wait_command))
        return "\n".join(lines)


class SpawnListInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    status: SpawnStatus | None = None
    statuses: tuple[SpawnStatus, ...] | None = None
    model: str | None = None
    profile: str | None = None
    primary: bool = False
    work: str | None = None
    # With no status named, spawns of every status (of the running ones, across projects).
    # ``None`` lists every row there is.
    limit: int | None = 20
    failed: bool = False
    project_root: str | None = None
    # Running sessions in every project on this machine.
    all_projects: bool = False


class SpawnChildrenInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawn_id: str | None = None
    project_root: str | None = None


class SpawnStatsInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawn_id: str | None = None
    session: str | None = None
    flat: bool = False
    project_root: str | None = None


class SpawnStatsChild(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawn_id: str
    status: str
    model: str
    duration_secs: float | None
    cost_usd: float | None
    input_tokens: int | None
    output_tokens: int | None

    def as_row(self) -> list[str]:
        return [
            self.spawn_id,
            self.status,
            _truncate_cell(self.model, max_chars=18),
            f"{self.duration_secs:.1f}s" if self.duration_secs is not None else "-",
            f"${self.cost_usd:.4f}" if self.cost_usd is not None else "-",
        ]


class ModelStats(BaseModel):
    model_config = ConfigDict(frozen=True)

    total: int = 0
    succeeded: int = 0
    failed: int = 0
    cancelled: int = 0
    timed_out: int = 0
    running: int = 0
    finalizing: int = 0
    cost_usd: float = 0.0

    def success_rate(self) -> str:
        finished = self.succeeded + self.failed + self.cancelled + self.timed_out
        if finished == 0:
            return "-"
        return f"{self.succeeded / finished * 100:.0f}%"


class SpawnStatsOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    total_runs: int
    succeeded: int
    failed: int
    cancelled: int
    timed_out: int
    running: int
    finalizing: int = 0
    total_duration_secs: float
    total_cost_usd: float
    models: dict[str, ModelStats]
    children: tuple[SpawnStatsChild, ...] = ()

    def _pct(self, n: int) -> str:
        if self.total_runs == 0:
            return "0.0%"
        return f"{n / self.total_runs * 100:.1f}%"

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        lines = [
            f"total_runs: {self.total_runs}",
            f"succeeded: {self.succeeded} ({self._pct(self.succeeded)})",
            f"failed: {self.failed} ({self._pct(self.failed)})",
            f"cancelled: {self.cancelled} ({self._pct(self.cancelled)})",
            f"timed_out: {self.timed_out} ({self._pct(self.timed_out)})",
            f"running: {self.running}",
            f"finalizing: {self.finalizing}",
            f"total_duration: {self.total_duration_secs:.1f}s",
            f"total_cost: ${self.total_cost_usd:.4f}",
        ]
        if self.models:
            from meridian.lib.core.formatting import tabular

            lines.append("")
            rows = [["model", "total", "succeeded", "failed", "timed_out", "success%", "cost"]]
            for model, stats in self.models.items():
                label = model if model else "(unknown)"
                rows.append(
                    [
                        label,
                        str(stats.total),
                        str(stats.succeeded),
                        str(stats.failed),
                        str(stats.timed_out),
                        stats.success_rate(),
                        f"${stats.cost_usd:.2f}" if stats.cost_usd else "-",
                    ]
                )
            lines.append(tabular(rows))
        if self.children:
            from meridian.lib.core.formatting import tabular

            lines.append("")
            rows = [["spawn", "status", "model", "duration", "cost"]]
            rows.extend(child.as_row() for child in self.children)
            lines.append(tabular(rows))
        return "\n".join(lines)


class SpawnIdle(BaseModel):
    """An open idle stretch, as ``spawn list --json`` shows it."""

    model_config = ConfigDict(frozen=True)

    since: str
    warm_until: str | None
    ttl_estimated: bool


class SpawnLocation(BaseModel):
    """Where a listed spawn lives, so a list merged from several projects or machines says
    which each row is in. ``machine`` is ``None`` when this machine has no identity file."""

    model_config = ConfigDict(frozen=True)

    project_root: str | None
    project_id: str | None
    project_name: str
    machine: str | None


class PrimaryFacts(BaseModel):
    """What a listed primary adds: how to reach it and what runs under it."""

    model_config = ConfigDict(frozen=True)

    reachable: bool
    """A message to it would find a route: it runs and its control socket exists."""
    active_children: int
    """Running spawns under it, at any depth."""
    is_caller: bool
    """The session that ran the command."""
    mux_terminal: MuxTerminal | None
    harness: str | None = None
    cwd: str | None = None


class SpawnListEntry(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawn_id: str
    chat_id: str | None = None
    """The chat it is in now, the one a message to it names."""
    status: str
    model: str
    agent: str | None = None
    desc: str | None = None
    work_id: str | None = None
    idle: SpawnIdle | None = None
    kind: str | None = None
    activity: str | None = None
    managed_backend: bool = False
    duration_secs: float | None
    """Set once it finished; ``elapsed_secs`` also counts a running one, for tables."""
    elapsed_secs: float | None = None
    cost_usd: float | None
    located: SpawnLocation | None = None
    primary: PrimaryFacts | None = None


def format_spawn_identity_table(entries: Sequence[SpawnListEntry], *, detailed: bool) -> str:
    """The children table, and with ``detailed`` off the shorter one ``spawn wait`` prints."""

    from meridian.lib.core.formatting import tabular

    headers = ["spawn", "agent", "model", "status"]
    if detailed:
        headers.extend(["duration", "desc"])
    rows = [headers]
    for entry in entries:
        row = [
            entry.spawn_id,
            entry.agent or "-",
            entry.model or "-",
            entry.status,
        ]
        if detailed:
            row.append(f"{entry.duration_secs:.1f}s" if entry.duration_secs is not None else "-")
            row.append(entry.desc or "-")
        rows.append(row)
    if not detailed:
        return tabular(rows)
    # Narrow terminals lose duration, then model, before desc clips.
    return tabular(rows, free_text=(5,), drop=(4, 2), header=True)


def _format_list_table(entries: Sequence[SpawnListEntry], *, show_project: bool) -> str:
    from meridian.lib.core.formatting import tabular

    now = datetime.now(UTC)
    header = ["SPAWN", "CHAT", "AGENT", "WORK", "STATE", "DURATION", "DESC"]
    if show_project:
        header.insert(2, "PROJECT")
    table = [header]
    for entry in entries:
        live = entry.primary is not None and is_active_spawn_status(entry.status)
        row = [
            entry.spawn_id,
            entry.chat_id or "-",
            agent_label(entry),
            entry.work_id or "-",
            primary_status(entry, now).words if live else entry.status,
            duration_text(entry.elapsed_secs),
            entry.desc or "-",
        ]
        if show_project:
            row.insert(2, entry.located.project_name if entry.located else "-")
        table.append(row)
    column = {name: index for index, name in enumerate(header)}
    # Narrow terminals lose DURATION, WORK, CHAT, then AGENT; AGENT, WORK and DESC clip.
    return tabular(
        table,
        free_text=(column["AGENT"], column["WORK"], column["DESC"]),
        drop=(column["DURATION"], column["WORK"], column["CHAT"], column["AGENT"]),
        header=True,
    )


class SpawnListOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawns: tuple[SpawnListEntry, ...]
    total_count: int | None = None
    truncated: bool = False
    text_view: str = "list"
    # A list that spans projects names each row's project.
    show_project: bool = False

    @model_serializer(mode="plain")
    def _serialize(self) -> dict[str, object]:
        serialized_spawns: list[dict[str, object]] = []
        for entry in self.spawns:
            payload_entry: dict[str, object] = {
                "spawn_id": entry.spawn_id,
                "chat_id": entry.chat_id,
                "status": entry.status,
                "agent": entry.agent,
                "desc": entry.desc,
                "work_id": entry.work_id,
                "idle": entry.idle.model_dump() if entry.idle is not None else None,
                "model": entry.model,
                "duration_secs": entry.duration_secs,
                "cost_usd": entry.cost_usd,
            }
            if entry.kind is not None:
                payload_entry["kind"] = entry.kind
            if entry.activity is not None:
                payload_entry["activity"] = entry.activity
            if entry.managed_backend:
                payload_entry["managed_backend"] = True
            if entry.located is not None:
                payload_entry.update(entry.located.model_dump())
            if entry.primary is not None:
                payload_entry.update(entry.primary.model_dump())
            serialized_spawns.append(payload_entry)

        payload: dict[str, object] = {
            "spawns": serialized_spawns,
            "truncated": self.truncated,
        }
        if self.total_count is not None:
            payload["total_count"] = self.total_count
        return payload

    def format_text(self, ctx: FormatContext | None = None) -> str:
        if not self.spawns:
            if self.text_view == "children":
                return "(no children)"
            return "(no spawns)"
        if self.text_view == "children":
            result = format_spawn_identity_table(self.spawns, detailed=True)
        else:
            result = _format_list_table(self.spawns, show_project=self.show_project)
        if self.truncated and self.total_count is not None:
            result += (
                f"\n({len(self.spawns)} of {self.total_count} shown — use --limit to see more)"
            )
        return result


class SpawnShowInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawn_id: str
    include_report_body: bool = True
    observe: bool = False
    project_root: str | None = None


class SpawnSignalInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawn_id: str | None = None
    project_root: str | None = None


class SpawnRearmInput(SpawnSignalInput):
    long: bool = False
    reason: str


class SpawnStatusInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawn_id: str
    include_report_body: bool = False
    observe: bool = False
    project_root: str | None = None


class SpawnCancelInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawn_id: str
    project_root: str | None = None
    force: bool = False
    observe: bool = False


class SpawnCancelAllInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    work: str | None = None
    project_root: str | None = None
    include_primaries: bool = False
    include_others: bool = False
    observe: bool = False


class SpawnCancelAllOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    work: str | None = None
    total_running: int
    cancelled_count: int
    finalizing_count: int = 0
    failed_count: int = 0
    timed_out_count: int = 0
    results: tuple["SpawnActionOutput", ...] = ()

    def format_text(self, ctx: object | None = None) -> str:
        _ = ctx
        scope = f" for work {self.work}" if self.work else ""
        if self.total_running == 0:
            return f"No running spawns to cancel{scope}."

        lines = [f"Requested cancellation for {self.cancelled_count} running spawn(s){scope}."]
        if self.finalizing_count:
            lines.append(f"{self.finalizing_count} cancellation(s) still finalizing.")
        if self.failed_count:
            lines.append(f"{self.failed_count} cancellation(s) failed.")
            for result in self.results:
                if result.status == "failed":
                    lines.append(result.format_text())
        if self.timed_out_count:
            lines.append(f"{self.timed_out_count} cancellation(s) timed out.")
        return "\n".join(lines)


_DENIED_REQUEST_WHAT_LIMIT = 160


class DeniedRequestOutput(BaseModel):
    """A call the model made that was refused because nobody could approve it."""

    model_config = ConfigDict(frozen=True)

    request_id: str
    method: str
    summary: str | None = None
    reason: str | None = None

    def format_line(self) -> str:

        what = " ".join((self.summary or self.method).split())
        if len(what) > _DENIED_REQUEST_WHAT_LIMIT:
            what = what[: _DENIED_REQUEST_WHAT_LIMIT - 1] + "…"
        return f"{what} ({self.reason})" if self.reason else what


class RearmOutput(BaseModel):
    """One granted rearm of the latest run."""

    model_config = ConfigDict(frozen=True)

    at: str
    long: bool = False
    reason: str | None = None


class CheckpointHold(BaseModel):
    """What a held child waits on, read from its advisory `hold.json`."""

    model_config = ConfigDict(frozen=True)

    blockers: tuple[str, ...] = ()
    last_work_at: str | None = None
    idle_secs: float | None = None

    def format_line(self) -> str:
        waiting = ", ".join(self.blockers) or "nothing Meridian can see"
        line = f"    turn ended, waiting on: {waiting}"
        if self.idle_secs is None:
            return line
        if self.idle_secs >= 60:
            return f"{line}; last work {self.idle_secs / 60:.0f}m ago"
        return f"{line}; last work {self.idle_secs:.0f}s ago"


def failure_pointer(agent: str | None, status: str) -> str | None:
    """The line sent after a failed spawn that ran an agent.

    Meridian records no "finished its first turn" fact, so it shows on every such
    failure and its wording says when it applies.
    """
    name = (agent or "").strip()
    if not name or status not in FAILURE_SPAWN_STATUSES:
        return None
    return (
        "If the model or its harness is the problem "
        "(quota, outage, sign-in, won't start): "
        + command_for_reader(f"meridian spawn subagents {name}")
    )


def _continue_command(spawn_id: str) -> str:
    return command_for_reader(f'meridian spawn --continue {spawn_id} -p "continue"')


def usage_limit_lines(spawn_id: str, limit: UsageLimit | None) -> list[str]:
    if limit is None:
        return []
    return [
        f"Usage limit: {limit.message}",
        f"To continue this spawn: {_continue_command(spawn_id)}",
    ]


def _usage_limit_wire(spawn_id: str, limit: UsageLimit | None) -> dict[str, object]:
    if limit is None:
        return {}
    return {
        "usage_limit": limit.model_dump(mode="json", exclude_none=True),
        "continue_command": _continue_command(spawn_id),
    }


class SpawnDetailOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    boundary_summary: str | None = None
    chat_id: str | None = None
    continue_chat_id: str | None = None
    run_boundary: RunBoundaryOutcome | None = None
    spawn_id: str
    status: str
    model: str
    harness: str
    agent: str | None = None
    kind: str | None = None
    activity: str | None = None
    managed_backend: bool = False
    backend_pid: int | None = None
    tui_pid: int | None = None
    backend_port: int | None = None
    parent_id: str | None = None
    work_id: str | None = None
    authority_root: str | None = None
    task_cwd: str | None = None
    goal: str | None = None
    desc: str | None = None
    started_at: str
    finished_at: str | None
    duration_secs: float | None
    exit_code: int | None
    failure_reason: str | None
    usage_limit: UsageLimit | None = None
    input_tokens: int | None
    output_tokens: int | None
    cache_read_input_tokens: int | None = None
    cache_creation_input_tokens: int | None = None
    reasoning_tokens: int | None = None
    cost_usd: float | None
    cost_is_estimate: bool = False
    report_summary: str | None
    report_body: str | None
    harness_session_id: str | None = None
    pi_lifecycle_phase: str | None = None
    pi_cleanup_status: str | None = None
    pi_cleanup_phase: str | None = None
    pi_cleanup_reason: str | None = None
    pi_cleanup_error: str | None = None
    last_message: str | None = None
    last_attempt_exited_at: str | None = None
    last_attempt_exit_code: int | None = None
    session_config_dir: str | None = None
    session_log_available: bool = False
    denied_requests: tuple[DeniedRequestOutput, ...] = ()
    rearms: tuple[RearmOutput, ...] = ()

    def _normalized_report_body(self) -> str | None:
        report_text = (self.report_body or "").strip()
        if not report_text:
            return None
        return report_text

    def _status_for_compact_or_moderate(self) -> str:
        status_str = self.status
        if self.status == "finalizing":
            return "finalizing (cleanup in progress)"
        if self.exit_code is not None and self.status == "failed":
            status_str += f" (exit {self.exit_code})"
        return status_str

    def failure_pointer(self) -> str | None:
        return failure_pointer(self.agent, self.status)

    def failure_lines(self) -> list[str]:
        lines: list[str] = []
        if self.failure_reason is not None:
            label = "Warning" if self.status == "succeeded" else "Failure"
            lines.append(f"{label}: {self.failure_reason}")
        lines.extend(usage_limit_lines(self.spawn_id, self.usage_limit))
        pointer = self.failure_pointer()
        if pointer is not None:
            lines.append(pointer)
        return lines

    def _denied_requests_lines(self) -> list[str]:
        if not self.denied_requests:
            return []
        return [
            f"Denied requests ({len(self.denied_requests)}):",
            *(f"  - {request.format_line()}" for request in self.denied_requests),
        ]

    def _rearm_lines(self) -> list[str]:
        if not self.rearms:
            return []
        last = self.rearms[-1]
        form = " (--long)" if last.long else ""
        times = "once" if len(self.rearms) == 1 else f"{len(self.rearms)} times"
        return [f"Rearmed {times}; last{form}: {last.reason or 'no reason given'}"]

    def _report_suffix(self) -> str:
        report_text = self._normalized_report_body()
        if report_text is None:
            return ""
        return f"\n\n{report_text}"

    def _has_report(self) -> bool:
        return self.report_summary is not None or self.report_body is not None

    def _report_command(self) -> str:
        return command_for_reader(f"meridian spawn report show {self.spawn_id}")

    def report_section(self) -> str | None:
        report_text = self._normalized_report_body()
        if report_text is None:
            return None
        return f"Report for {self.spawn_id}\n{report_text}"

    def transcript_command(self) -> str | None:
        if not self.session_log_available:
            return None
        return command_for_reader(f"meridian session log {self.spawn_id}")

    def _has_distinct_task_cwd(self) -> bool:
        if self.authority_root is None or self.task_cwd is None:
            return False
        return self.task_cwd != self.authority_root

    def _task_dir_line(self) -> str:
        return task_dir_line(self.task_cwd, self.work_id)

    def to_cli_wire(self) -> dict[str, object]:
        wire: dict[str, object] = {
            "spawn_id": self.spawn_id,
            "status": self.status,
            "model": self.model,
            "harness": self.harness,
        }
        if self.boundary_summary is not None:
            wire["boundary_summary"] = self.boundary_summary
        wire["chat_id"] = self.chat_id
        wire["continue_chat_id"] = self.continue_chat_id
        wire["run_boundary"] = (
            self.run_boundary.model_dump(mode="json") if self.run_boundary is not None else None
        )
        if self.agent is not None:
            wire["agent"] = self.agent
        if self.kind is not None:
            wire["kind"] = self.kind
        if self.activity is not None:
            wire["activity"] = self.activity
        if self.managed_backend:
            wire["managed_backend"] = True
        if self.backend_pid is not None:
            wire["backend_pid"] = self.backend_pid
        if self.tui_pid is not None:
            wire["tui_pid"] = self.tui_pid
        if self.backend_port is not None:
            wire["backend_port"] = self.backend_port
        if self.pi_lifecycle_phase is not None:
            wire["pi_lifecycle_phase"] = self.pi_lifecycle_phase
        if self.pi_cleanup_status is not None:
            wire["pi_cleanup_status"] = self.pi_cleanup_status
        if self.pi_cleanup_phase is not None:
            wire["pi_cleanup_phase"] = self.pi_cleanup_phase
        if self.pi_cleanup_reason is not None:
            wire["pi_cleanup_reason"] = self.pi_cleanup_reason
        if self.pi_cleanup_error is not None:
            wire["pi_cleanup_error"] = self.pi_cleanup_error
        if self.parent_id is not None:
            wire["parent_id"] = self.parent_id
        if self.work_id is not None:
            wire["work_id"] = self.work_id
        if self._has_distinct_task_cwd() and self.task_cwd is not None:
            wire["task_cwd"] = self.task_cwd
        if self.desc is not None:
            wire["desc"] = self.desc
        if self.goal is not None:
            wire["goal"] = self.goal
        if self.duration_secs is not None:
            wire["duration_secs"] = round(self.duration_secs, 2)
        if self.exit_code is not None:
            wire["exit_code"] = self.exit_code
        if self.failure_reason is not None:
            wire["failure_reason"] = self.failure_reason
        wire.update(_usage_limit_wire(self.spawn_id, self.usage_limit))
        pointer = self.failure_pointer()
        if pointer is not None:
            wire["failure_pointer"] = pointer
        if self.cost_usd is not None:
            wire["cost_usd"] = round(self.cost_usd, 4)
            if self.cost_is_estimate:
                wire["cost_estimated"] = True
        if self.input_tokens is not None:
            wire["input_tokens"] = self.input_tokens
        if self.output_tokens is not None:
            wire["output_tokens"] = self.output_tokens
        if self.cache_read_input_tokens is not None:
            wire["cache_read_input_tokens"] = self.cache_read_input_tokens
        if self.cache_creation_input_tokens is not None:
            wire["cache_creation_input_tokens"] = self.cache_creation_input_tokens
        if self.reasoning_tokens is not None:
            wire["reasoning_tokens"] = self.reasoning_tokens
        if self.report_summary is not None:
            wire["report_summary"] = self.report_summary
        if self.report_body is not None:
            wire["report_body"] = self.report_body
        if self.session_config_dir is not None:
            wire["session_config_dir"] = self.session_config_dir
        if self.rearms:
            wire["rearms"] = [rearm.model_dump() for rearm in self.rearms]
        if self.denied_requests:
            wire["denied_requests"] = [
                request.model_dump(mode="json", exclude_none=True)
                for request in self.denied_requests
            ]
        return wire

    def to_cli_output(
        self,
        *,
        format: str,
    ) -> object:
        if format != "json":
            return self
        return self.to_cli_wire()

    def format_text(self, ctx: FormatContext | None = None) -> str:
        effective_ctx = ctx or FormatContext()
        text = (
            self._format_verbose_text(always_show_transcript=True)
            if effective_ctx.verbosity > 0
            else self._format_moderate_text()
        )
        return f"{self.boundary_summary}\n{text}" if self.boundary_summary else text

    def format_wait_text(self, ctx: FormatContext | None = None) -> str:
        effective_ctx = ctx or FormatContext()
        if effective_ctx.verbosity > 0:
            return self._format_verbose_text(always_show_transcript=True)
        return self._format_compact_text()

    def _format_compact_text(self) -> str:
        status_str = self._status_for_compact_or_moderate()

        meta_parts: list[str] = []
        if self.duration_secs is not None:
            meta_parts.append(f"{self.duration_secs:.1f}s")
        meta_suffix = f" ({', '.join(meta_parts)})" if meta_parts else ""

        lines = [f"{self.spawn_id} {status_str}{meta_suffix}"]
        lines.extend(self.failure_lines())
        if self._has_distinct_task_cwd():
            lines.append(self._task_dir_line())

        report_text = self._normalized_report_body()
        if report_text is not None:
            lines.append("")
            lines.append(report_text)
            lines.append("")
        else:
            lines.append("")
        transcript_command = self.transcript_command()
        if transcript_command is not None:
            lines.append(f"Transcript: {transcript_command}")

        return "\n".join(lines)

    def _format_moderate_text(self) -> str:
        status_str = self._status_for_compact_or_moderate()

        lines = [f"Spawn: {self.spawn_id}"]
        lines.append(f"Status: {status_str}")
        lines.append(f"Model: {self.model} ({self.harness})")
        agent_value = (self.agent or "").strip()
        if agent_value:
            lines.append(f"Agent: {agent_value}")
        if self.duration_secs is not None:
            lines.append(f"Duration: {self.duration_secs:.1f}s")
        work_value = (self.work_id or "").strip()
        if work_value:
            lines.append(f"Work: {work_value}")
        if self._has_distinct_task_cwd():
            lines.append(self._task_dir_line())
        if self._has_report():
            lines.append(f"Report: {self._report_command()}")
        lines.extend(self.failure_lines())
        lines.extend(self._denied_requests_lines())
        lines.extend(self._rearm_lines())

        report_text = self._normalized_report_body()
        if report_text is not None:
            lines.append("")
            lines.append(report_text)

        lines.append("")
        transcript_command = self.transcript_command()
        if transcript_command is not None:
            lines.append(f"Transcript: {transcript_command}")
        return "\n".join(lines)

    def _format_verbose_text(self, *, always_show_transcript: bool = False) -> str:
        from meridian.lib.core.formatting import kv_block

        status_str = self.status
        if self.status == "finalizing":
            status_str = "finalizing (cleanup in progress)"
        elif self.exit_code is not None:
            status_str += f" (exit {self.exit_code})"

        duration_value: str | None = (
            None if self.duration_secs is None else f"{self.duration_secs:.1f}s"
        )

        cost_value: str | None = None if self.cost_usd is None else f"${self.cost_usd:.4f}"
        if cost_value is not None and self.cost_is_estimate:
            cost_value = f"~{cost_value}"

        failure_label: str | None = None
        failure_value = self.failure_reason
        if failure_value is not None:
            failure_label = "Warning" if self.status == "succeeded" else "Failure"

        work_value = (self.work_id or "").strip() or None
        desc_value = (self.desc or "").strip() or None
        kind_value = (self.kind or "").strip() or None
        activity_value = (self.activity or "").strip() or None
        managed_backend_value: str | None = "true" if self.managed_backend else None
        harness_session_value: str | None = None
        if self.kind == "primary":
            harness_session_value = (self.harness_session_id or "").strip() or None

        parent_value = (self.parent_id or "").strip() or None
        active_status = is_active_spawn_status(self.status)

        pairs: list[tuple[str, str | None]] = [
            ("Spawn", self.spawn_id),
            ("Status", status_str),
            ("Kind", kind_value),
            ("Activity", activity_value),
            ("Managed backend", managed_backend_value),
            ("Backend pid", None if self.backend_pid is None else str(self.backend_pid)),
            ("TUI pid", None if self.tui_pid is None else str(self.tui_pid)),
            ("Backend port", None if self.backend_port is None else str(self.backend_port)),
            ("Harness session", harness_session_value),
            ("Pi phase", self.pi_lifecycle_phase),
            ("Pi cleanup status", self.pi_cleanup_status),
            ("Pi cleanup phase", self.pi_cleanup_phase),
            ("Pi cleanup reason", self.pi_cleanup_reason),
            ("Pi cleanup error", self.pi_cleanup_error),
            ("Last attempt exited at", None if active_status else self.last_attempt_exited_at),
            (
                "Last attempt exit code",
                None
                if (active_status or self.last_attempt_exit_code is None)
                else str(self.last_attempt_exit_code),
            ),
            ("Model", f"{self.model} ({self.harness})"),
            ("Agent", (self.agent or "").strip() or None),
            ("Duration", duration_value),
            ("Parent", parent_value),
            ("Work", work_value),
            (
                "Spawn is instructed to implement in this task dir",
                self.task_cwd if self._has_distinct_task_cwd() else None,
            ),
            ("Goal", self.goal),
            ("Desc", desc_value),
            (failure_label or "Failure", failure_value),
            ("Usage limit", self.usage_limit.message if self.usage_limit else None),
            ("To continue", _continue_command(self.spawn_id) if self.usage_limit else None),
            ("Input tokens", None if self.input_tokens is None else str(self.input_tokens)),
            ("Output tokens", None if self.output_tokens is None else str(self.output_tokens)),
            (
                "Cache read tokens",
                None if self.cache_read_input_tokens is None else str(self.cache_read_input_tokens),
            ),
            (
                "Cache creation tokens",
                None
                if self.cache_creation_input_tokens is None
                else str(self.cache_creation_input_tokens),
            ),
            (
                "Reasoning tokens",
                None if self.reasoning_tokens is None else str(self.reasoning_tokens),
            ),
            ("Cost", cost_value),
            (
                "Report",
                self._report_command() if self._has_report() else None,
            ),
            ("Last message", self.last_message),
            (
                "Progress",
                command_for_reader(f"meridian session log {self.spawn_id}")
                if is_active_spawn_status(self.status)
                else None,
            ),
            (
                "Transcript",
                self.transcript_command()
                if always_show_transcript or self.session_log_available
                else None,
            ),
        ]
        denied_lines = self._denied_requests_lines()
        denied_block = "\n" + "\n".join(denied_lines) if denied_lines else ""
        pointer = self.failure_pointer()
        pointer_block = f"\n{pointer}" if pointer is not None else ""
        return kv_block(pairs) + pointer_block + denied_block + self._report_suffix()


_LAUNCH_RULE_FOOTER = (
    "A primary gets its own session (meridian skills handoff__meridian); spawn one only "
    "when nobody will steer it. Use a native copy only for a short task you can lose."
)


class SpawnSubagentsInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    project_root: str | None = None
    # Every installed agent, hidden ones included, not just the caller's `subagents:` list.
    all: bool = False
    # One agent: what it runs on and what else it could.
    name: str | None = None


class SpawnSubagentEntry(BaseModel):
    model_config = ConfigDict(frozen=True)

    name: str
    scope: Literal["root", "fallback", "provided"] = "root"
    description: str = ""
    mode: Literal["primary", "subagent"] = "subagent"
    model_invocable: bool = True
    # Installed natively into the current session's harness: the harness's own agent tool
    # may run it for a short task.
    native: bool = False
    # False only under `--all`, for an agent outside the caller's `subagents:` list.
    declared: bool = True
    # What a spawn started now gets, from cached data.
    default: MarsRoute | None = None
    # Every entry of the agent's model list, as Mars evaluated it beside `default`.
    models: tuple[MarsModelRow, ...] = ()


# What the list shows of an agent's models is decided by the helpers below; the rows are all
# in `models`, so changing what the list shows touches nothing else.
def _listed_backups(agent: SpawnSubagentEntry) -> tuple[MarsModelRow, ...]:
    """The backups the list offers: entries a launch falls back to that can run, in order.

    Mars picked the running model as the first entry that runs, so a backup before it can't
    run and this leaves the ones after it.
    """

    if agent.default is None or agent.default.harness is None:
        return ()
    return tuple(
        row
        for row in agent.models
        if row.role == "backup" and row.runs and row.model != agent.default.model
    )


def _noted(agent: SpawnSubagentEntry) -> tuple[MarsModelRow, ...]:
    """The models the list says when to pick: entries with a `when` that can run, on-request
    ones included."""

    return tuple(row for row in agent.models if row.model and row.when and row.runs)


def _when_line(row: MarsModelRow) -> str:
    # The bracket already places the default and the backups; an on-request model is only here.
    marker = " (on request)" if row.role == "on-request" else ""
    return f"  {row.model}{marker}: {row.when}"


def _bracket(agent: SpawnSubagentEntry, route: MarsRoute) -> str:
    if route.harness is None:
        return f"{route.model} · can't run" if route.model else "can't run"
    model = route.model or "(harness default)"
    if route.fell_back_from:
        model = f"{route.fell_back_from} → {model}"
    backups = [row.model for row in _listed_backups(agent) if row.model]
    if not backups:
        return model
    return f"{model}; {'backup' if len(backups) == 1 else 'backups'} {', '.join(backups)}"


def _model_key(agents: Sequence[SpawnSubagentEntry]) -> list[str]:
    """``NAME: description note`` for each alias the agents' lines offer, once, in order of
    first mention. A model that can't run is not offered; a raw model ID has no description, so
    no line."""

    entries: dict[str, str] = {}
    for agent in agents:
        route = agent.default
        running = (
            [row for row in agent.models if row.model == route.model][:1]
            if route is not None and route.harness is not None
            else []
        )
        for row in (*running, *_listed_backups(agent), *_noted(agent)):
            if row.model is None or row.model in entries:
                continue
            text = " ".join(part for part in (row.description, row.note) if part)
            if text:
                entries[row.model] = text
    return [f"  {name}: {text}" for name, text in entries.items()]


def _decided_by(route: MarsRoute) -> str:
    deciding = route.decided_by or {}
    path = deciding.get("path")
    if path:
        home = str(get_home_path())
        return "~" + path[len(home) :] if path.startswith(home + "/") else path
    return deciding.get("layer") or ""


class SpawnSubagentsOutput(BaseModel):
    """The agents to delegate to, each with what a spawn started now gets, from cached data."""

    model_config = ConfigDict(frozen=True)

    agents: tuple[SpawnSubagentEntry, ...] = ()
    # Tell the caller about --all instead of showing nothing:
    # no_current_agent: no built-in agent is available.
    # no_declared_agents: the session's `subagents:` list names no installed agent.
    # cannot_spawn: the session may not spawn.
    empty: Literal["no_current_agent", "no_declared_agents", "cannot_spawn"] | None = None
    source: Literal["declared", "builtin"] | None = None
    # The project listed, for the commands a reader on another machine runs.
    project_root: Path | None = Field(default=None, exclude=True)

    def _all_command(self) -> str:
        return command_for_reader("meridian spawn subagents --all", project=self.project_root)

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        if self.empty == "cannot_spawn":
            return (
                f"This session may not spawn; run `{self._all_command()}` "
                "to inspect installed agents."
            )
        if self.empty == "no_current_agent":
            return (
                f"No built-in agents are available; run `{self._all_command()}` "
                "to list every installed agent."
            )
        if self.empty == "no_declared_agents":
            return (
                "Your `subagents:` list names no agent to offer; run "
                f"`{self._all_command()}` to list every installed agent."
            )
        lines: list[str] = []
        for agent in self.agents:
            markers: list[str] = []
            if agent.mode == "primary":
                markers.append("primary")
            if agent.native:
                markers.append("native copy available")
            if not agent.model_invocable:
                markers.append("model-invocable: false; spawn only when asked")
            if not agent.declared:
                markers.append("outside your subagents list")
            label = f"{agent.name} ({'; '.join(markers)})" if markers else agent.name
            if agent.default is not None:
                bracket = _bracket(agent, agent.default)
                label = f"{agent.name} [{bracket}]" + label[len(agent.name) :]
            lines.append(f"- {label}: {agent.description}" if agent.description else f"- {label}")
            lines.extend(_when_line(row) for row in _noted(agent))
        if key := _model_key(self.agents):
            lines.append("What each model alias is for:")
            lines.extend(key)
        if any(a.mode == "primary" or a.native for a in self.agents):
            lines.append(_LAUNCH_RULE_FOOTER)
        if self.source == "builtin":
            lines.append("Omit -a for a general bounded task.")
        if any(agent.default is not None for agent in self.agents):
            one = command_for_reader("meridian spawn subagents NAME", project=self.project_root)
            more = f"More: {one} (every model an agent lists, and why one can't run)"
            if self.source is not None:
                more += f", {self._all_command()} (every installed agent)"
            lines.append(
                "In brackets: the model a spawn runs on now (after an arrow, in place of "
                "the default before it), then its backups in the order tried (cached, not "
                "checked). -m MODEL runs one spawn on another model, listed here or not."
            )
            if any(_noted(agent) for agent in self.agents):
                lines.append(
                    "Under an agent: when to pick each model for it. One marked (on request) "
                    "runs only when you pass -m."
                )
            lines.append(more + ".")
        return "\n".join(lines)


class SpawnSubagentOutput(BaseModel):
    """What one agent runs on and what else it could: ``models`` rows are Mars's, evaluated
    as ``-m <entry>`` would launch them."""

    model_config = ConfigDict(frozen=True)

    name: str
    selected: MarsRoute
    models: tuple[MarsModelRow, ...] = ()
    # A primary is started with `meridian -a`, or spawned when nobody will steer it.
    mode: Literal["primary", "subagent"] = "subagent"
    # Categories in which a spawn avoids matching the spawner's model (e.g. `("lab",)`).
    cross_family: tuple[str, ...] = ()
    # For a primary agent, what a spawn from this session would select (text-only note).
    spawn_selected: MarsRoute | None = Field(default=None, exclude=True)
    # Whether Meridian knew the calling session's model when querying Mars.
    spawner_model_known: bool = Field(default=False, exclude=True)
    # `[spawn] deny_headless_harnesses`: what a spawn skips and `meridian -a` does not.
    skipped_harnesses: tuple[str, ...] = Field(default=(), exclude=True)
    # The project listed, for the commands a reader on another machine runs.
    project_root: Path | None = Field(default=None, exclude=True)

    def _reason_text(self, row: MarsModelRow) -> str:
        reason = row.reason
        if reason is None:
            return " ".join(part for part in (row.when, row.description, row.note) if part)
        # Mars blames `--exclude-harness`, a flag the agent never passed.
        text = self._excluded_text() if reason.code == "excluded_by_caller" else reason.message
        return text if row.runs else f"can't run: {text}"

    def _excluded_text(self) -> str:
        names = f" ({', '.join(self.skipped_harnesses)})" if self.skipped_harnesses else ""
        return f"excluded by [spawn] deny_headless_harnesses{names}"

    def _cant_run(self) -> str:
        # `selected.error` is Mars's prose with no code, and it blames `--exclude-harness`.
        # Rewrite it only when every row is excluded; a mixed set keeps Mars's text, and the
        # rows below say what each one hit.
        if self.models and all(
            row.reason is not None and row.reason.code == "excluded_by_caller"
            for row in self.models
        ):
            return self._excluded_text()
        return self.selected.error or "no harness can run it"

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        selected = self.selected
        if selected.harness is None:
            first = f"{self.name} can't run: {self._cant_run()}"
        else:
            model = _route_model_label(selected)
            first = f"{self.name} runs on {model} · {selected.harness}"
            if selected.fell_back_from:
                first += f", in place of its default {selected.fell_back_from}"
                if selected.fell_back_reason == "cross_family_lab":
                    first += " (same lab as your model)"
        if path := _decided_by(selected):
            first += f"   [{path}]"
        lines = [first]
        if selected.fell_back_reason == "model_disabled" and selected.fell_back_message:
            # Mars leaves a disabled model out of `models`, so no row below says why.
            lines.append(f"{selected.fell_back_from} is off: {selected.fell_back_message}")
        if self.mode == "primary":
            lines.append(f"Start it with `meridian -a {self.name}` (or a handoff).")
            if self.skipped_harnesses:
                lines.append(
                    f"A spawn of it skips {', '.join(self.skipped_harnesses)} "
                    "([spawn] deny_headless_harnesses) and may run another model."
                )
            if (
                self.spawn_selected is not None
                and self.spawn_selected.fell_back_reason == "cross_family_lab"
                and self.spawn_selected.harness is not None
            ):
                spawn_model = _route_model_label(self.spawn_selected)
                default_name = self.spawn_selected.fell_back_from or selected.model or "its default"
                lines.append(
                    f"A spawn of it from this session runs on {spawn_model}: "
                    f"{default_name} is from the same lab as your model."
                )
        if self.cross_family and not self.spawner_model_known and selected.harness is not None:
            categories = ", ".join(self.cross_family)
            lines.append(
                f"cross-family ({categories}) did not apply because this session's "
                "model is unknown."
            )
        if self.models:
            lines.append(
                "Change it for one launch with -m:"
                if self.mode == "primary"
                else "Change it for one spawn with -m:"
            )
            name_width = max(len(row.model or "") for row in self.models)
            role_width = max(len(_role_label(row)) for row in self.models)
            for row in self.models:
                cells = (
                    (row.model or "").ljust(name_width),
                    _role_label(row).ljust(role_width),
                    self._reason_text(row),
                )
                lines.append("  " + "  ".join(cells).rstrip())
        aliases = command_for_reader("meridian mars models aliases", project=self.project_root)
        harness_models = command_for_reader("meridian mars models list", project=self.project_root)
        lines.append(
            f"Any model a harness here runs works with -m, on this list or not: {aliases} "
            f"(aliases and what each is for), {harness_models} (harness models; --all adds "
            "hidden ones)."
        )
        return "\n".join(lines)


def _route_model_label(route: MarsRoute) -> str:
    model = route.model or "(harness default)"
    if route.model_id and route.model_id != model:
        return f"{model} ({route.model_id})"
    return model


def _role_label(row: MarsModelRow) -> str:
    return row.role.replace("-", " ")


class SpawnContinueInput(SpawnLaunchOptions):
    spawn_id: str
    prompt: str
    model: str | None = None
    files: tuple[str, ...] = ()
    template_vars: tuple[str, ...] = ()
    agent: str | None = None
    agent_opt_out: bool = False
    skills: tuple[str, ...] = ()
    goal: str | None = None
    desc: str = ""
    work: str = ""
    task_dir: str | None = None
    caller_cwd: str | None = None
    fork: bool = False

    @field_validator("goal", mode="before")
    @classmethod
    def _normalize_goal(cls, value: object) -> object:
        if value is None or not isinstance(value, str):
            return value
        return normalize_goal(value)


class SpawnForkInput(SpawnLaunchOptions):
    source_ref: str
    prompt: str
    model: str = ""
    files: tuple[str, ...] = ()
    template_vars: tuple[str, ...] = ()
    agent: str | None = None
    agent_opt_out: bool = False
    skills: tuple[str, ...] = ()
    fork_fresh: bool = False
    goal: str | None = None
    desc: str = ""
    work: str = ""
    task_dir: str | None = None
    caller_cwd: str | None = None

    @field_validator("goal", mode="before")
    @classmethod
    def _normalize_goal(cls, value: object) -> object:
        if value is None or not isinstance(value, str):
            return value
        return normalize_goal(value)


class SpawnWaitInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawn_ids: tuple[str, ...] = ()
    # Compatibility alias for MCP clients that still send `spawn_id`.
    spawn_id: str | None = None
    timeout: float | None = None
    yield_after_secs: float | None = None
    timeout_explicit: bool = False
    tool_wait_budget_secs: float | None = None
    poll_interval_secs: float | None = None
    fail_fast: bool = False
    verbose: bool = False
    quiet: bool = False
    include_report_body: bool = False
    observe: bool = True
    project_root: str | None = None


class SpawnWaitMultiOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawns: tuple[SpawnDetailOutput, ...] = ()
    owed_spawns: tuple[SpawnDetailOutput, ...] = ()
    since_started_spawns: tuple[SpawnDetailOutput, ...] = ()
    total_runs: int = 0
    succeeded_runs: int = 0
    failed_runs: int = 0
    cancelled_runs: int = 0
    timed_out_runs: int = 0
    any_failed: bool = False
    fail_fast: bool = False
    pending_ids: tuple[str, ...] = ()
    checkpoint: bool = False
    checkpoint_discovery_pending: bool = False
    checkpoint_pending_ids: tuple[str, ...] = ()
    checkpoint_descendants: dict[str, tuple[str, ...]] = Field(default_factory=dict)
    checkpoint_holds: dict[str, CheckpointHold] = Field(default_factory=dict)
    checkpoint_chat_id: str | None = None
    checkpoint_elapsed_secs: float | None = None
    # Compatibility fields for single-run callers.
    spawn_id: str | None = None
    status: str | None = None
    exit_code: int | None = None

    def format_text(self, ctx: FormatContext | None = None) -> str:
        effective_ctx = ctx or FormatContext()
        if self.checkpoint:
            return self._format_with_advisories(self._format_checkpoint_text())
        if self.fail_fast:
            failed_ids = ", ".join(
                spawn.spawn_id for spawn in self.spawns if spawn.status in {"failed", "timed_out"}
            )
            pending_ids = ", ".join(self.pending_ids)
            details = self.model_copy(update={"fail_fast": False, "pending_ids": ()}).format_text(
                effective_ctx
            )
            summary = f"Fail-fast: {failed_ids} failed or timed out. Still pending: {pending_ids}."
            return f"{summary}\n\n{details}" if details else summary
        return self._format_results_text(effective_ctx)

    def _format_results_text(self, ctx: FormatContext) -> str:
        sections: list[str] = []
        if len(self.spawns) == 1:
            sections.append(self.spawns[0].format_wait_text(ctx))
        elif self.spawns:
            sections.append(self._format_multiple_results_text(self.spawns))
        return self._format_with_advisories(*sections)

    def _format_with_advisories(self, *primary_sections: str) -> str:
        sections = [section for section in primary_sections if section]
        if self.owed_spawns:
            sections.append(render_delivery(self.owed_spawns))
        if self.since_started_spawns:
            lines = ["Since this wait started:"]
            for spawn in self.since_started_spawns:
                if is_active_spawn_status(spawn.status):
                    status = "running"
                elif spawn.status == "succeeded":
                    status = "finished"
                else:
                    status = spawn.status
                lines.append(f"{spawn.spawn_id} {status}")
            sections.append("\n".join(lines))
        return "\n\n".join(sections)

    @staticmethod
    def _format_multiple_results_text(spawns: tuple[SpawnDetailOutput, ...]) -> str:
        if not spawns:
            return ""

        from meridian.lib.core.formatting import tabular

        rows = [["spawn_id", "status", "duration", "exit"]]
        rows.extend(
            [
                run.spawn_id,
                run.status,
                f"{run.duration_secs:.1f}s" if run.duration_secs is not None else "-",
                str(run.exit_code) if run.exit_code is not None else "-",
            ]
            for run in spawns
        )
        table = tabular(rows)

        report_sections: list[str] = []
        for run in spawns:
            section = run.report_section()
            if section is not None:
                report_sections.append(section)
        limits = [
            "\n".join([run.spawn_id, *usage_limit_lines(run.spawn_id, run.usage_limit)])
            for run in spawns
            if run.usage_limit is not None
        ]
        pointers = dict.fromkeys(p for run in spawns if (p := run.failure_pointer()) is not None)
        return "\n\n".join([table, *limits, *pointers, *report_sections])

    def _format_checkpoint_text(self) -> str:
        if self.checkpoint_elapsed_secs is None:
            elapsed = ""
        elif self.checkpoint_elapsed_secs >= 60:
            elapsed = f" after {self.checkpoint_elapsed_secs / 60:.0f}m"
        else:
            elapsed = f" after {self.checkpoint_elapsed_secs:.0f}s"
        if self.checkpoint_discovery_pending:
            return (
                f"Wait checkpoint{elapsed}.\n"
                "Discovery still pending (history index busy); "
                f"run `{command_for_reader('meridian spawn wait')}` again."
            )
        lines = [f"Wait checkpoint{elapsed}. Still pending:"]
        for sid in self.checkpoint_pending_ids:
            detail = next((spawn for spawn in self.spawns if spawn.spawn_id == sid), None)
            status = detail.status if detail else "unknown"
            desc = (detail.desc or "").strip() if detail else ""
            line = f"  {sid}  {status}"
            if desc:
                line += f"  {desc}"
            lines.append(line)
            descendants = self.checkpoint_descendants.get(sid, ())
            if descendants:
                lines.append(f"    waiting for descendants: {', '.join(descendants)}")
            hold = self.checkpoint_holds.get(sid)
            if hold is not None:
                lines.append(hold.format_line())
        lines.append("")
        ids = "" if self.checkpoint_chat_id else " ".join(("", *self.checkpoint_pending_ids))
        lines.append(f"Run `{command_for_reader(f'meridian spawn wait{ids}')}` again to continue.")
        return "\n".join(lines)

    def to_cli_wire(self) -> dict[str, object]:
        wire: dict[str, object] = {
            "total_runs": self.total_runs,
            "succeeded_runs": self.succeeded_runs,
            "failed_runs": self.failed_runs,
            "cancelled_runs": self.cancelled_runs,
            "timed_out_runs": self.timed_out_runs,
            "any_failed": self.any_failed,
        }
        if self.fail_fast:
            wire["fail_fast"] = True
            wire["pending_ids"] = list(self.pending_ids)
        if self.checkpoint:
            wire["checkpoint"] = True
            if self.checkpoint_discovery_pending:
                wire["checkpoint_discovery_pending"] = True
            wire["checkpoint_pending_ids"] = list(self.checkpoint_pending_ids)
            if self.checkpoint_descendants:
                wire["checkpoint_descendants"] = {
                    spawn_id: list(descendants)
                    for spawn_id, descendants in self.checkpoint_descendants.items()
                }
            if self.checkpoint_holds:
                wire["checkpoint_holds"] = {
                    spawn_id: hold.model_dump(exclude_none=True)
                    for spawn_id, hold in self.checkpoint_holds.items()
                }
            if self.checkpoint_elapsed_secs is not None:
                wire["checkpoint_elapsed_secs"] = round(self.checkpoint_elapsed_secs, 2)
            if self.checkpoint_chat_id:
                wire["checkpoint_chat_id"] = self.checkpoint_chat_id
        # Compatibility fields for single-run callers
        if self.spawn_id is not None:
            wire["spawn_id"] = self.spawn_id
        if self.status is not None:
            wire["status"] = self.status
        if self.exit_code is not None:
            wire["exit_code"] = self.exit_code
        if len(self.spawns) == 1:
            single = self.spawns[0]
            transcript_command = single.transcript_command()
            if transcript_command is not None:
                wire["transcript_command"] = transcript_command
            if single.report_body is not None:
                wire["report_body"] = single.report_body
        # Sparse spawn details.
        wire["spawns"] = [_spawn_wire(spawn) for spawn in self.spawns]
        wire["owed_spawns"] = [_spawn_wire(spawn) for spawn in self.owed_spawns]
        wire["since_started_spawns"] = [_spawn_wire(spawn) for spawn in self.since_started_spawns]
        return wire

    def to_cli_output(
        self,
        *,
        format: str,
    ) -> object:
        if format != "json":
            return self
        return self.to_cli_wire()


__all__ = [
    "SpawnActionOutput",
    "SpawnCancelInput",
    "SpawnContinueInput",
    "SpawnCreateInput",
    "SpawnDetailOutput",
    "SpawnLaunchOptionUpdates",
    "SpawnLaunchOptions",
    "SpawnListEntry",
    "SpawnListInput",
    "SpawnListOutput",
    "SpawnShowInput",
    "SpawnSignalInput",
    "SpawnStatsInput",
    "SpawnStatsOutput",
    "SpawnStatusInput",
    "SpawnSubagentEntry",
    "SpawnSubagentOutput",
    "SpawnSubagentsInput",
    "SpawnSubagentsOutput",
    "SpawnWaitInput",
    "SpawnWaitMultiOutput",
    "bound_delivery_reports",
    "build_goal_contract_preview",
    "normalize_goal",
    "render_delivery",
    "task_dir_line",
]
