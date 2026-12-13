"""CLI translation for the harness-adapter ``meridian idle`` contract."""

from __future__ import annotations

import json
import os
import sys
from collections.abc import Callable
from dataclasses import dataclass
from typing import Annotated, Literal, Never, Protocol, cast, get_args

import structlog
from cyclopts import Parameter

from meridian.cli.app_tree import idle_app, idle_keepwarm_app
from meridian.cli.invocation import get_global_options
from meridian.lib.core.clock import RealClock
from meridian.lib.harness.idle_types import BackgroundTask
from meridian.lib.idle.activity import record_caller_activity
from meridian.lib.idle.service import IdleService
from meridian.lib.idle.timeline import epoch_ms
from meridian.lib.state.idle_store import Stage
from meridian.lib.state.primary_meta import TurnActivity

logger = structlog.get_logger(__name__)


def _option(name: str, help_text: str) -> Parameter:
    return Parameter(name=name, help=help_text)


HarnessOption = Annotated[str | None, _option("--harness", "Harness id.")]
SessionOption = Annotated[str, _option("--session", "Native session id.")]
MessageOption = Annotated[str, _option("--message", "Harness notification text.")]
StretchOption = Annotated[int, _option("--stretch", "Stretch number.")]
AnchorOption = Annotated[int, _option("--anchor", "Anchor version.")]
TtlOption = Annotated[int | None, _option("--ttl", "Detected cache TTL in seconds.")]
ProviderOption = Annotated[str | None, _option("--provider", "Harness model provider.")]
StageOption = Annotated[str, Parameter(help="Stage: push or warn.")]
ActivityArgument = Annotated[
    str,
    Parameter(
        help=(
            "turn_active when a turn starts or a wait is answered, waiting while a turn waits"
            " on the person, idle when it ends or the session starts."
        )
    ),
]
ImpliesReturnOption = Annotated[
    bool, _option("--implies-return", "This turn proves a user return.")
]
TurnIdOption = Annotated[str | None, _option("--turn-id", "Turn id used for deduplication.")]
UserTextOption = Annotated[
    str | None, _option("--user-text", "Last user message for notification excerpts.")
]
AssistantTextOption = Annotated[
    str | None,
    _option("--assistant-text", "Last assistant message for notification excerpts."),
]
UserPromptOption = Annotated[bool, _option("--user-prompt", "Confirm a user prompt.")]
BackgroundTasksOption = Annotated[
    str | None,
    _option(
        "--background-tasks",
        'Work the turn left running, as JSON: [{"kind": "agent|shell|watcher|other", '
        '"command": "..."}].',
    ),
]
PayloadArgument = Annotated[str | None, Parameter(help="Native event payload; stdin if omitted.")]
JsonOption = Annotated[bool, _option("--json", "Print open stretches as JSON.")]
InteractiveOption = Annotated[bool, _option("--interactive", "Assert adapter TUI ownership.")]
WakeOption = Annotated[
    bool, _option("--wake", "Non-return, non-prompt wake turn (message or finished spawn).")
]
PromptNonceOption = Annotated[
    str | None,
    _option("--prompt-nonce", "Nonce of the Meridian idle prompt observed in this turn."),
]
PromptReplyOption = Annotated[
    tuple[str, ...],
    Parameter(
        name="--prompt-reply",
        negative="",
        help="Non-tool assistant reply from a Meridian idle prompt turn (repeatable).",
    ),
]
ContextTokensOption = Annotated[
    int | None, _option("--context-tokens", "Latest response context token count.")
]
CanCompactOption = Annotated[
    bool,
    Parameter(
        name="--can-compact",
        negative="--no-can-compact",
        help="Whether the harness can compact this session right now.",
    ),
]
CompactUnavailableReasonOption = Annotated[
    str | None,
    _option("--compact-unavailable-reason", "Why the harness cannot compact this session."),
]
ReasonOption = Annotated[str, _option("--reason", "Why the stretch's idle prompts are ending.")]


class _WireResult(Protocol):
    def to_wire(self) -> dict[str, object]: ...


def _emit_json(payload: object) -> None:
    print(json.dumps(payload, separators=(",", ":"), sort_keys=True))


def _fail(exc: Exception) -> Never:
    if isinstance(exc, KeyError) and exc.args:
        message = str(exc.args[0])
    else:
        message = str(exc).strip() or exc.__class__.__name__
    _emit_json({"error": message})
    raise SystemExit(1)


def _json(
    harness: str | None,
    interactive: bool,
    operation: Callable[[IdleService, str], _WireResult | None],
    *,
    env_fallback: bool = False,
    checks: tuple[tuple[bool, str], ...] = (),
) -> None:
    try:
        normalized = _harness(harness, env_fallback=env_fallback)
        service = _service(normalized, interactive=interactive)
        for valid, error in checks:
            if not valid:
                raise ValueError(error)
        result = operation(service, normalized)
    except Exception as exc:
        _fail(exc)
    _emit_json({} if result is None else result.to_wire())


def _background_tasks(raw: str | None) -> tuple[BackgroundTask, ...]:
    if raw is None:
        return ()
    from pydantic import TypeAdapter

    return TypeAdapter(tuple[BackgroundTask, ...]).validate_json(raw)


def _event_payload(payload: str | None) -> str:
    return payload if payload is not None else sys.stdin.read()


def _harness(value: str | None, *, env_fallback: bool = False) -> str:
    from meridian.lib.core.types import HarnessId

    resolved = value or get_global_options().harness
    if resolved is None and env_fallback:
        resolved = os.environ.get("_MERIDIAN_HARNESS")
    if resolved is None:
        raise ValueError("--harness is required")
    try:
        return HarnessId(resolved.strip().lower()).value
    except ValueError as exc:
        raise ValueError(f"unknown harness: {resolved}") from exc


def _service(harness: str | None = None, *, interactive: bool = False) -> IdleService:
    clock = RealClock()

    def now_ms() -> int:
        return epoch_ms(clock)

    if harness is None:
        return IdleService(env=os.environ, interactive=interactive, now_ms=now_ms)

    from meridian.lib.core.types import HarnessId
    from meridian.lib.harness.registry import get_process_ports

    bundle = get_process_ports(HarnessId(harness))
    return IdleService(
        env=os.environ,
        interactive=interactive,
        detect_ttl=bundle.detect_ttl,
        format_idle_prompt=bundle.format_idle_prompt,
        native_idle_hook=bundle.native_idle_hook,
        now_ms=now_ms,
    )


@idle_app.command(name="config")
def cmd_idle_config(*, interactive: InteractiveOption = False) -> None:
    """Resolve idle policy and apply the adapter role gate."""

    _json(
        None,
        interactive,
        lambda service, harness: service.config_for(harness),
        env_fallback=True,
    )


@idle_app.command(name="arm")
def cmd_idle_arm(
    *,
    harness: HarnessOption = None,
    session: SessionOption,
    ttl: TtlOption = None,
    provider: ProviderOption = None,
    implies_return: ImpliesReturnOption = False,
    turn_id: TurnIdOption = None,
    user_text: UserTextOption = None,
    assistant_text: AssistantTextOption = None,
    background_tasks: BackgroundTasksOption = None,
    wake: WakeOption = False,
    prompt_nonce: PromptNonceOption = None,
    prompt_reply: PromptReplyOption = (),
    interactive: InteractiveOption = False,
) -> None:
    """Open or re-anchor; same stretch and anchor means keep your timers. An arm is a
    turn end, so it also records the primary idle, as `idle activity idle` does;
    `activity_error` in the reply means that record failed and the arm did not."""

    def arm(service: IdleService, normalized: str) -> _WireResult:
        return _ArmReply(
            service.arm(
                harness=normalized,
                session=session,
                ttl_seconds=ttl,
                provider=provider,
                implies_return=implies_return,
                turn_id=turn_id,
                last_user_text=user_text,
                last_assistant_text=assistant_text,
                background_tasks=_background_tasks(background_tasks),
                wake=wake,
                prompt_nonce=prompt_nonce,
                prompt_replies=prompt_reply,
            ),
            _record_idle(normalized),
        )

    _json(harness, interactive, arm)


def _record_idle(harness: str) -> str | None:
    """Records the turn end the arm proves; the failure's text, or None when it was fine.

    Activity is a projection the runtime can still report alone, so its failure must not
    become the arm's: the stretch is already open and the runtime must time it.
    """

    try:
        record_caller_activity(os.environ, harness=harness, activity="idle")
    except Exception as exc:
        logger.warning("idle_activity_record_failed", harness=harness, error=str(exc))
        return str(exc).strip() or exc.__class__.__name__
    return None


@dataclass(frozen=True)
class _ArmReply:
    result: _WireResult
    activity_error: str | None

    def to_wire(self) -> dict[str, object]:
        payload = self.result.to_wire()
        if self.activity_error is not None:
            payload["activity_error"] = self.activity_error
        return payload


@idle_app.command(name="activity")
def cmd_idle_activity(
    state: ActivityArgument,
    *,
    harness: HarnessOption = None,
) -> None:
    """Record whether the calling primary is mid-turn. Runs with idle notifications off."""

    try:
        normalized = _harness(harness)
        if state not in get_args(TurnActivity):
            raise ValueError(f"unknown activity: {state}")
        recorded = record_caller_activity(
            os.environ, harness=normalized, activity=cast("TurnActivity", state)
        )
    except Exception as exc:
        _fail(exc)
    _emit_json({"recorded": recorded})


@idle_app.command(name="return")
def cmd_idle_return(
    *,
    harness: HarnessOption = None,
    session: SessionOption,
    user_prompt: UserPromptOption = False,
    interactive: InteractiveOption = False,
) -> None:
    """Close an idle stretch after a positively identified user prompt."""

    _json(
        harness,
        interactive,
        lambda service, normalized: service.return_(harness=normalized, session=session),
        checks=((user_prompt, "--user-prompt is required"),),
    )


@idle_app.command(name="needs-permission")
def cmd_idle_needs_permission(
    *,
    harness: HarnessOption = None,
    message: MessageOption,
    interactive: InteractiveOption = False,
) -> None:
    """Forward a harness signal that a permission prompt is still waiting."""

    _json(
        harness,
        interactive,
        lambda service, normalized: service.needs_permission(
            harness=normalized,
            message=message,
        ),
    )


@idle_app.command(name="fire")
def cmd_idle_fire(
    stage: StageOption,
    *,
    harness: HarnessOption = None,
    session: SessionOption,
    stretch: StretchOption,
    anchor: AnchorOption,
    interactive: InteractiveOption = False,
) -> None:
    """Evaluate guards and claim one due stage."""

    _json(
        harness,
        interactive,
        lambda service, normalized: service.fire(
            cast("Stage", stage),
            harness=normalized,
            session=session,
            stretch=stretch,
            anchor=anchor,
        ),
        checks=(
            (stage in {"push", "warn"}, f"unknown idle stage: {stage}"),
            (stretch >= 1, "--stretch must be greater than zero"),
            (anchor >= 1, "--anchor must be greater than zero"),
        ),
    )


@idle_app.command(name="event")
def cmd_idle_event(
    payload: PayloadArgument = None,
    *,
    harness: HarnessOption = None,
    interactive: InteractiveOption = False,
) -> None:
    """Parse and apply one harness-native idle event."""

    _json(
        harness,
        interactive,
        lambda service, normalized: service.apply_native_event(
            _event_payload(payload),
            harness=normalized,
        ),
    )


def _print_status_table(rows: list[dict[str, object]]) -> None:
    if not rows:
        print("No open idle stretches.")
        return
    print(f"{'HARNESS':<10} {'SESSION':<24} {'STRETCH':>7} {'ANCHOR':>6} SCHEDULE")
    for row in rows:
        schedule = cast("dict[str, object]", row["schedule"])
        deadlines = ", ".join(
            f"{stage}={schedule[f'{stage}_at']}"
            for stage in ("push", "warn")
            if schedule.get(f"{stage}_at") is not None
        )
        print(
            f"{row['harness']!s:<10} {row['session']!s:<24} "
            f"{int(cast('int', row['stretch'])):>7} "
            f"{int(cast('int', row['anchor'])):>6} {deadlines}"
        )


@idle_app.command(name="status")
def cmd_idle_status(
    *,
    json_mode: JsonOption = False,
    interactive: InteractiveOption = False,
) -> None:
    """List open stretches with their stored schedules."""

    try:
        rows = [
            cast(
                "dict[str, object]",
                state.model_dump(
                    mode="json",
                    exclude={"last_user_text", "last_assistant_text"},
                ),
            )
            for state in _service(interactive=interactive).status()
        ]
        if json_mode or get_global_options().output.format == "json":
            _emit_json(rows)
        else:
            _print_status_table(rows)
    except Exception as exc:
        _fail(exc)


@idle_app.command(name="mod-path")
def cmd_idle_mod_path() -> None:
    """Print the bundled Claude idle mod directory."""

    try:
        from meridian.lib.core.types import HarnessId
        from meridian.lib.harness.command_ports import idle_mod_dir

        mod_dir = idle_mod_dir(HarnessId.CLAUDE)
        if mod_dir is None:
            raise FileNotFoundError("bundled Claude idle mod was not found")
        print(mod_dir)
    except Exception as exc:
        _fail(exc)


def _keepwarm_control(
    action: Literal["status", "on", "off", "toggle"],
    harness: str | None,
    session: str,
    interactive: bool,
) -> None:
    _json(
        harness,
        interactive,
        lambda service, normalized: service.keepwarm_control(
            harness=normalized, session=session, action=action
        ),
    )


@idle_keepwarm_app.command(name="status")
def cmd_idle_keepwarm_status(
    *, harness: HarnessOption = None, session: SessionOption, interactive: InteractiveOption = False
) -> None:
    """Show keepwarm status and any pending chained prompt for a session."""
    _keepwarm_control("status", harness, session, interactive)


@idle_keepwarm_app.command(name="on")
def cmd_idle_keepwarm_on(
    *, harness: HarnessOption = None, session: SessionOption, interactive: InteractiveOption = False
) -> None:
    """Enable keepwarm for a session."""
    _keepwarm_control("on", harness, session, interactive)


@idle_keepwarm_app.command(name="off")
def cmd_idle_keepwarm_off(
    *, harness: HarnessOption = None, session: SessionOption, interactive: InteractiveOption = False
) -> None:
    """Disable keepwarm for a session."""
    _keepwarm_control("off", harness, session, interactive)


@idle_keepwarm_app.command(name="toggle")
def cmd_idle_keepwarm_toggle(
    *, harness: HarnessOption = None, session: SessionOption, interactive: InteractiveOption = False
) -> None:
    """Toggle keepwarm for a session."""
    _keepwarm_control("toggle", harness, session, interactive)


@idle_keepwarm_app.command(name="claim")
def cmd_idle_keepwarm_claim(
    *,
    harness: HarnessOption = None,
    session: SessionOption,
    stretch: StretchOption,
    context_tokens: ContextTokensOption = None,
    can_compact: CanCompactOption = True,
    compact_unavailable_reason: CompactUnavailableReasonOption = None,
    interactive: InteractiveOption = False,
) -> None:
    """Claim the next due idle prompt slot and render its text."""

    _json(
        harness,
        interactive,
        lambda service, normalized: service.claim_prompt(
            harness=normalized,
            session=session,
            stretch=stretch,
            context_tokens=context_tokens,
            can_compact=can_compact,
            compact_unavailable_reason=compact_unavailable_reason,
        ),
        checks=(
            (stretch >= 1, "--stretch must be greater than zero"),
            (
                context_tokens is None or context_tokens >= 0,
                "--context-tokens must be zero or greater",
            ),
        ),
    )


@idle_keepwarm_app.command(name="end")
def cmd_idle_keepwarm_end(
    *,
    harness: HarnessOption = None,
    session: SessionOption,
    stretch: StretchOption,
    reason: ReasonOption,
    interactive: InteractiveOption = False,
) -> None:
    """End the active stretch's idle prompts (e.g. auto-compaction or cold deadline)."""

    _json(
        harness,
        interactive,
        lambda service, normalized: service.end_prompts(
            harness=normalized,
            session=session,
            stretch=stretch,
            reason=reason,
        ),
        checks=((stretch >= 1, "--stretch must be greater than zero"),),
    )
