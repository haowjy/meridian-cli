"""The hold's precedence table: one case per row and per send outcome."""

from __future__ import annotations

from dataclasses import replace
from pathlib import Path
from typing import Any

import pytest

from meridian.lib.core.domain import SpawnStatus
from meridian.lib.harness.attempt_facts import AttemptFacts
from meridian.lib.harness.semantics import TerminalEventOutcome, TerminalOutcomeCause
from meridian.lib.streaming.completion_contracts import (
    CompletionState,
    DiagnosticBlocker,
    EvidenceFailure,
    FinishedChild,
    ProfileAction,
    ProfileDecision,
    WorkAssessment,
)
from meridian.lib.streaming.drain_policy import DrainAction
from meridian.lib.streaming.hold_state import (
    BACKEND_DEAD_OUTCOME,
    AnswerWindow,
    AskPhase,
    HeldLease,
    HoldFacts,
    HoldState,
    Reply,
    SendResult,
    SpacedLease,
    TurnEnd,
    WindowLease,
    after_event,
    after_send,
    after_signals,
    decide,
    defers_close,
    message_ended,
    message_started,
    next_deadline,
    next_wake,
    nudge_text,
    outcome_at_close,
)

GOOD = TerminalEventOutcome(status=SpawnStatus.SUCCEEDED, exit_code=0)
BAD = TerminalEventOutcome(status=SpawnStatus.FAILED, exit_code=1, error="boom")
CLOSED = TerminalEventOutcome(
    status=SpawnStatus.FAILED,
    exit_code=1,
    error="closed",
    cause=TerminalOutcomeCause.REPLACEABLE_TRANSPORT_CLOSE,
)
UNREADABLE = TerminalEventOutcome(
    status=SpawnStatus.FAILED, exit_code=1, error="resident_evidence_unreadable"
)
TIMEOUT = ProfileDecision(
    action="cleanup",
    outcome=TerminalEventOutcome(status=SpawnStatus.TIMED_OUT, exit_code=1, error="expired"),
    cleanup_reason="expired",
)
READY = WorkAssessment(disposition="ready", blockers=(), generation=0)
UNKNOWN = WorkAssessment(
    disposition="unknown", blockers=(), generation=0, failure=EvidenceFailure(code="unreadable")
)
CHILD = DiagnosticBlocker(source="persisted_descendant", code="running", identity="p2")
TASK = DiagnosticBlocker(source="native_task", code="running", identity="t1")
FOLLOWUP = DiagnosticBlocker(source="native_task", code="awaiting_followup_result")
BLOCKED = WorkAssessment(disposition="blocked", blockers=(CHILD,), generation=0)
FIRST = FinishedChild("p2:1", "p2", "succeeded", Path("/r/p2/report.md"))
SECOND = FinishedChild("p3:1", "p3", "failed", Path("/r/p3/report.md"))
TERMINATE = DrainAction(terminate=True, emit_turn_boundary=False)
GOOD_END = TurnEnd(GOOD, TERMINATE)
CLOSED_END = TurnEnd(CLOSED, TERMINATE)
OPEN = AnswerWindow(retry_left=True)
SPENT = AnswerWindow(retry_left=False)
SENT = HoldState(ask=AskPhase.SENT, asked_at=99.0)
SETTLED = HoldState(ask=AskPhase.SETTLED, asked_at=90.0)
REFUSED = HoldState(ask=AskPhase.REFUSED, asked_at=90.0, answer=AnswerWindow(retry_left=True))
RESET = HoldState()
CHECKED = HoldState(reply=Reply.CHECK)
WAIT = ProfileDecision(action="wait")
WAIT_END = ProfileDecision(action="wait", emit_turn_boundary=True)
SETTLE = ProfileDecision(action="stabilize")
SETTLE_END = ProfileDecision(action="stabilize", emit_turn_boundary=True)
ASK = ProfileDecision(action="wait", nudge=True)
ASK_END = ProfileDecision(action="wait", emit_turn_boundary=True, nudge=True)
EXPIRY_ASK = ProfileDecision(action="wait", nudge=True, reset_deadline=True)
PUBLISH = ProfileDecision(action="complete", outcome=GOOD)
CLOSE = ProfileDecision(action="cleanup", outcome=GOOD, cleanup_reason="closed_by_child")
REPLY_FAILED = ProfileDecision(action="cleanup", outcome=BAD, cleanup_reason="reply_failed")
REPLIED = HoldState(ask=AskPhase.SETTLED, asked_at=90.0, reply_closes=True)
CUT_OFF = ProfileDecision(
    action="cleanup", outcome=CLOSED, cleanup_reason="transport_closed_during_turn"
)


def facts(**overrides: Any) -> HoldFacts:
    defaults: dict[str, Any] = {
        "now": 100.0,
        "end": None,
        "active_turn": False,
        "expired": False,
        "candidate": GOOD,
        "assessment": READY,
        "rearm": False,
        "rearm_long": False,
        "dead": False,
        "skips_ask": False,
        "unread": (),
        "wake_coming": False,
        "grace_seconds": 5.0,
        "timeout": TIMEOUT,
    }
    return HoldFacts(**(defaults | overrides))


# row, state before, facts, decision, state after (None: unchanged)
ROWS: list[tuple[str, HoldState, dict[str, Any], ProfileDecision, HoldState | None]] = [
    (
        "A1",
        SETTLED,
        {"end": TurnEnd(BAD, DrainAction(terminate=False, emit_turn_boundary=True))},
        ProfileDecision(action="clear", emit_turn_boundary=True),
        RESET,
    ),
    ("A2", SENT, {"end": CLOSED_END}, PUBLISH, None),
    # Past the deadline a turn cut off by the close is an ordinary timeout.
    ("A3", SENT, {"end": CLOSED_END, "active_turn": True, "expired": True}, TIMEOUT, RESET),
    # A turn cut off by the close outdates the candidate, whatever the evidence says.
    (
        "A3",
        SENT,
        {"end": CLOSED_END, "assessment": BLOCKED, "expired": True},
        TIMEOUT,
        RESET,
    ),
    ("A3b", SENT, {"end": CLOSED_END, "active_turn": True}, CUT_OFF, RESET),
    (
        "A3b",
        SENT,
        {"end": CLOSED_END, "active_turn": True, "assessment": UNKNOWN},
        CUT_OFF,
        RESET,
    ),
    (
        "A4",
        SENT,
        {"end": CLOSED_END, "assessment": UNKNOWN},
        WAIT_END,
        replace(SENT, ask=AskPhase.SETTLED),
    ),
    ("A4", RESET, {"end": CLOSED_END, "assessment": BLOCKED}, WAIT_END, RESET),
    (
        "A5",
        SETTLED,
        {"end": TurnEnd(BAD, TERMINATE)},
        ProfileDecision(action="fail", outcome=BAD),
        RESET,
    ),
    (
        "A5",
        SETTLED,
        {
            "end": CLOSED_END,
            "assessment": WorkAssessment(disposition="blocked", blockers=(TASK,), generation=0),
        },
        ProfileDecision(action="fail", outcome=CLOSED),
        RESET,
    ),
    # A failed reply keeps its failure, but the ask said closing cancels what runs.
    ("A5a", REPLIED, {"end": TurnEnd(BAD, TERMINATE), "assessment": BLOCKED}, REPLY_FAILED, RESET),
    # #902: a `done` read at the close itself, over a task that dies with the harness.
    (
        "A4b",
        HoldState(closing=True),
        {
            "end": CLOSED_END,
            "assessment": WorkAssessment(disposition="blocked", blockers=(TASK,), generation=0),
        },
        CLOSE,
        RESET,
    ),
    ("B1", replace(SENT, answer=SPENT), {"dead": True}, TIMEOUT, RESET),
    ("B1", replace(SETTLED, answer=SPENT), {"end": GOOD_END, "dead": True}, TIMEOUT, RESET),
    (
        "B1",
        replace(SETTLED, answer=SPENT),
        {"end": GOOD_END, "dead": True, "rearm": True},
        TIMEOUT,
        RESET,
    ),
    (
        "B2",
        SETTLED,
        {"rearm": True, "end": GOOD_END, "assessment": BLOCKED},
        ProfileDecision(action="abandon_candidate", emit_turn_boundary=True, reset_deadline=True),
        HoldState(rearmed=True, lease=HeldLease(frozenset({CHILD}))),
    ),
    # `--long` changes nothing while blockers show: only a change or the limit asks.
    (
        "B2",
        SETTLED,
        {"rearm": True, "rearm_long": True, "assessment": BLOCKED},
        ProfileDecision(action="abandon_candidate", reset_deadline=True),
        HoldState(rearmed=True, lease=HeldLease(frozenset({CHILD}))),
    ),
    (
        "B2",
        SETTLED,
        {"rearm": True, "rearm_long": True},
        ProfileDecision(action="abandon_candidate", reset_deadline=True),
        HoldState(rearmed=True, lease=WindowLease()),
    ),
    # A reply racing its own rearm: the rearm wins, and the pending close goes.
    (
        "B2",
        REPLIED,
        {"rearm": True, "end": GOOD_END},
        ProfileDecision(action="abandon_candidate", emit_turn_boundary=True, reset_deadline=True),
        HoldState(rearmed=True, lease=SpacedLease(370.0)),
    ),
    (
        "C1",
        HoldState(rearmed=True),
        {"candidate": None, "expired": True},
        EXPIRY_ASK,
        HoldState(rearmed=True, answer=OPEN),
    ),
    ("C2", HoldState(rearmed=True, lease=WindowLease()), {"candidate": None}, WAIT, None),
    # Unreadable evidence is not a clear.
    (
        "C2",
        HoldState(rearmed=True, lease=HeldLease(frozenset({CHILD}))),
        {"candidate": None, "assessment": UNKNOWN},
        WAIT,
        None,
    ),
    # A rearm's spacing runs out at no turn with nothing to publish: the ask with an answer
    # window, because only a reply or a rearm can end this.
    (
        "C1c",
        HoldState(rearmed=True, lease=SpacedLease(100.0)),
        {"candidate": None},
        EXPIRY_ASK,
        HoldState(rearmed=True, answer=OPEN),
    ),
    (
        "C1c",
        HoldState(rearmed=True, lease=HeldLease(frozenset({CHILD}))),
        {"candidate": None},
        EXPIRY_ASK,
        HoldState(rearmed=True, lease=HeldLease(frozenset({CHILD})), answer=OPEN),
    ),
    # Spacing ends with no turn running, and what is visible by then takes over its lease.
    (
        "C2",
        HoldState(rearmed=True, lease=SpacedLease(100.0)),
        {"candidate": None, "active_turn": True},
        WAIT,
        None,
    ),
    (
        "C2",
        HoldState(rearmed=True, lease=SpacedLease(100.0)),
        {"candidate": None, "assessment": BLOCKED},
        WAIT,
        HoldState(rearmed=True, lease=HeldLease(frozenset({CHILD}))),
    ),
    ("D0", REPLIED, {"end": GOOD_END, "assessment": UNKNOWN}, CLOSE, RESET),
    # Work in the turn closes `answer`, not the pending close.
    ("D0", replace(REPLIED, answer=None), {"end": GOOD_END, "expired": True}, CLOSE, RESET),
    ("E2", REPLIED, {"active_turn": True}, WAIT, None),
    (
        "D1",
        HoldState(closing=True),
        {"assessment": UNKNOWN, "expired": True},
        ProfileDecision(action="fail", outcome=UNREADABLE),
        RESET,
    ),
    ("D2", HoldState(closing=True), {"assessment": UNKNOWN}, WAIT, None),
    (
        "D2",
        HoldState(closing=True),
        {"assessment": UNKNOWN, "expired": True, "end": GOOD_END},
        WAIT_END,
        None,
    ),
    ("D3", HoldState(closing=True), {"assessment": BLOCKED}, CLOSE, RESET),
    # A wedged `done` is asked, not published.
    (
        "E1",
        HoldState(closing=True),
        {"active_turn": True, "expired": True},
        EXPIRY_ASK,
        HoldState(closing=True, answer=OPEN),
    ),
    ("E1", SETTLED, {"expired": True}, EXPIRY_ASK, replace(SETTLED, answer=OPEN)),
    (
        "E1",
        replace(SETTLED, answer=OPEN),
        {"expired": True},
        EXPIRY_ASK,
        replace(SETTLED, answer=SPENT),
    ),
    ("E1", replace(SETTLED, answer=SPENT), {"expired": True}, TIMEOUT, RESET),
    ("E1", SETTLED, {"expired": True, "dead": True}, TIMEOUT, RESET),
    ("E2", HoldState(closing=True), {"active_turn": True}, WAIT, None),
    (
        "E3",
        HoldState(rearmed=True),
        {"assessment": UNKNOWN, "end": GOOD_END},
        WAIT_END,
        None,
    ),
    ("E4", RESET, {"end": GOOD_END}, ASK_END, CHECKED),
    # A refused expiry ask gets one more ask at a turn end, none between them.
    ("E4", REFUSED, {"end": GOOD_END}, ASK_END, replace(REFUSED, reply=Reply.CHECK)),
    (
        "E4",
        HoldState(lease=HeldLease(frozenset({TASK}))),
        {"assessment": BLOCKED},
        ASK,
        CHECKED,
    ),
    # `decide` retires a lease at its time, so a past-due one cannot stay a wake.
    # Blockers cleared: the lease is over.
    ("E4", HoldState(lease=HeldLease(frozenset({CHILD}))), {}, ASK, CHECKED),
    ("E4", HoldState(lease=SpacedLease(100.0)), {}, ASK, CHECKED),
    ("E6", replace(SENT, lease=SpacedLease(100.0)), {}, WAIT, SENT),
    ("E5", REFUSED, {}, PUBLISH, None),
    # The grace ends at decide, so no timer goes past due.
    (
        "E5",
        replace(SENT, asked_at=95.0),
        {},
        PUBLISH,
        replace(SENT, ask=AskPhase.SETTLED, asked_at=95.0),
    ),
    # Delta 3: a turn end inside the grace waits and emits a boundary.
    ("E6", SENT, {"end": GOOD_END}, WAIT_END, None),
    ("E6", SETTLED, {"assessment": BLOCKED}, WAIT, None),
    (
        "E6",
        HoldState(lease=HeldLease(frozenset({CHILD}))),
        {
            "assessment": WorkAssessment(
                disposition="blocked", blockers=(CHILD, FOLLOWUP), generation=0
            )
        },
        WAIT,
        None,
    ),
    ("E6", HoldState(lease=SpacedLease(101.0)), {}, WAIT, None),
    ("E5", RESET, {"skips_ask": True, "end": GOOD_END}, PUBLISH, None),
    ("E6", RESET, {"skips_ask": True, "end": GOOD_END, "assessment": BLOCKED}, WAIT_END, None),
    ("E3", RESET, {"skips_ask": True, "end": GOOD_END, "assessment": UNKNOWN}, WAIT_END, None),
    (
        "E4",
        HoldState(rearmed=True, lease=HeldLease(frozenset({CHILD}))),
        {"skips_ask": True},
        ASK,
        HoldState(rearmed=True),
    ),
    (
        "E6",
        HoldState(rearmed=True, lease=HeldLease(frozenset({CHILD}))),
        {"skips_ask": True, "assessment": BLOCKED},
        WAIT,
        None,
    ),
    ("E5", HoldState(rearmed=True, ask=AskPhase.SETTLED), {"skips_ask": True}, PUBLISH, None),
    # A hold just cleared: the harness's own wake gets its settle before anything closes.
    ("E5a", RESET, {"skips_ask": True, "wake_coming": True}, SETTLE, None),
    ("E5a", RESET, {"skips_ask": True, "end": GOOD_END, "wake_coming": True}, SETTLE_END, None),
    ("E2", RESET, {"skips_ask": True, "wake_coming": True, "active_turn": True}, WAIT, None),
    # The turn end that answers a message uses the fact up, whatever it decides.
    (
        "E5",
        HoldState(ask=AskPhase.SETTLED, reply=Reply.MESSAGE),
        {"end": GOOD_END},
        PUBLISH,
        HoldState(ask=AskPhase.SETTLED),
    ),
    (
        "B2",
        HoldState(woken=frozenset({"p2:1"})),
        {"rearm": True},
        ProfileDecision(action="abandon_candidate", reset_deadline=True),
        HoldState(rearmed=True, lease=SpacedLease(370.0), woken=frozenset({"p2:1"})),
    ),
]


@pytest.mark.parametrize(("row", "before", "overrides", "decision", "after"), ROWS)
def test_row(
    row: str,
    before: HoldState,
    overrides: dict[str, Any],
    decision: ProfileDecision,
    after: HoldState | None,
) -> None:
    step = decide(before, facts(**overrides))
    assert step.decision == decision
    assert step.state == (before if after is None else after)
    assert step.leave_awaiting is (row in {"D2", "E2", "E3"} and "end" not in overrides)
    assert step.wake == ()


# state before, facts, children named, state after. Only a ready tree with no turn running
# wakes, because anything else still has a turn to come.
WOKEN_FIRST = HoldState(woken=frozenset({"p2:1"}))
WAKES_PARENT: list[tuple[HoldState, dict[str, Any], tuple[FinishedChild, ...], HoldState]] = [
    (
        HoldState(rearmed=True),
        {"unread": (FIRST,), "candidate": None},
        (FIRST,),
        HoldState(rearmed=True),
    ),
    # A rearm's quiet covers a turn end, not what the child has not read.
    (
        HoldState(lease=SpacedLease(200.0)),
        {"unread": (FIRST,)},
        (FIRST,),
        HoldState(lease=SpacedLease(200.0)),
    ),
    # Once each: a second child gets its own wake, naming only it.
    (
        WOKEN_FIRST,
        {"unread": (FIRST, SECOND)},
        (SECOND,),
        HoldState(woken=frozenset({"p2:1"})),
    ),
]


@pytest.mark.parametrize(("before", "overrides", "wake", "after"), WAKES_PARENT)
def test_wake_parent(
    before: HoldState,
    overrides: dict[str, Any],
    wake: tuple[FinishedChild, ...],
    after: HoldState,
) -> None:
    step = decide(before, facts(**overrides))
    assert step.decision == ASK
    assert step.wake == wake
    assert step.state == after


# The expiry ask names what no wake has, with blockers too, because a reply to it closes.
NAMED = HoldState(answer=AnswerWindow(retry_left=True))
ASKS_NAME: list[tuple[str, HoldState, dict[str, Any], tuple[FinishedChild, ...], HoldState]] = [
    ("E1", RESET, {"expired": True, "assessment": BLOCKED}, (SECOND,), NAMED),
    (
        "C1c",
        HoldState(rearmed=True, lease=HeldLease(frozenset({TASK}))),
        {"candidate": None, "assessment": BLOCKED},
        (SECOND,),
        replace(NAMED, rearmed=True, lease=HeldLease(frozenset({TASK}))),
    ),
    # A mid-turn expiry names them too; the running turn's reply is then the report.
    ("E1", RESET, {"expired": True, "active_turn": True}, (SECOND,), NAMED),
    # A refused ask's retry: nothing arrived, so nothing was marked.
    (
        "E1",
        HoldState(ask=AskPhase.REFUSED, answer=NAMED.answer),
        {"expired": True},
        (SECOND,),
        HoldState(
            ask=AskPhase.REFUSED,
            answer=SPENT,
        ),
    ),
    # A refused wake marked nothing, so the expiry ask names the child.
    (
        "E1",
        HoldState(ask=AskPhase.REFUSED, asked_at=90.0),
        {"expired": True},
        (SECOND,),
        HoldState(ask=AskPhase.REFUSED, asked_at=90.0, answer=OPEN),
    ),
    # Woken before: the ask has nothing new to name.
    (
        "E1",
        HoldState(woken=frozenset({"p3:1"})),
        {"expired": True},
        (),
        HoldState(woken=frozenset({"p3:1"}), answer=OPEN),
    ),
]


@pytest.mark.parametrize(("row", "before", "overrides", "wake", "after"), ASKS_NAME)
def test_expiry_ask_names(
    row: str,
    before: HoldState,
    overrides: dict[str, Any],
    wake: tuple[FinishedChild, ...],
    after: HoldState,
) -> None:
    step = decide(before, facts(unread=(SECOND,), **overrides))
    assert step.decision.nudge, row
    assert step.wake == wake
    assert step.state == after


# No wake: the row falls through to what the same state does without an owed child.
QUIET_PARENT: list[tuple[HoldState, dict[str, Any], ProfileDecision]] = [
    (RESET, {"assessment": BLOCKED}, ASK),  # a partial clear stays silent
    (RESET, {"assessment": BLOCKED, "skips_ask": True}, WAIT),
    (RESET, {"active_turn": True}, WAIT),
    (RESET, {"assessment": UNKNOWN}, WAIT),
    (SENT, {}, WAIT),
    (HoldState(closing=True), {}, CLOSE),  # `done` is the child's own word
    (WOKEN_FIRST, {"skips_ask": True}, PUBLISH),  # woken and said nothing more
    (WOKEN_FIRST, {}, ASK),
]


@pytest.mark.parametrize(("before", "overrides", "decision"), QUIET_PARENT)
def test_no_wake(before: HoldState, overrides: dict[str, Any], decision: ProfileDecision) -> None:
    step = decide(before, facts(unread=(FIRST,), **overrides))
    assert step.wake == ()
    assert step.decision == decision


# kind, before the send (as `decide` left it), result, after; every attempt stamps `asked_at`
EXPIRY = HoldState(answer=OPEN)
REFUSED_EXPIRY = HoldState(ask=AskPhase.REFUSED, answer=OPEN)
# Sends that name SECOND: only delivery, or a dead backend, marks it `woken`.
NAMING_SENDS: list[tuple[HoldState, SendResult, HoldState]] = [
    (RESET, SendResult.SENT, HoldState(ask=AskPhase.SENT, woken=frozenset({"p3:1"}))),
    (RESET, SendResult.REFUSED, HoldState(ask=AskPhase.REFUSED)),
    (RESET, SendResult.DEAD, HoldState(ask=AskPhase.SETTLED, woken=frozenset({"p3:1"}))),
    (
        NAMED,
        SendResult.SENT,
        HoldState(ask=AskPhase.SENT, answer=SPENT, woken=frozenset({"p3:1"})),
    ),
    (NAMED, SendResult.REFUSED, replace(NAMED, ask=AskPhase.REFUSED)),
]


@pytest.mark.parametrize(("before", "result", "after"), NAMING_SENDS)
def test_a_send_marks_only_what_it_delivered(
    before: HoldState, result: SendResult, after: HoldState
) -> None:
    folded = after_send(before, result, now=100.0, active_turn=True, wake=(SECOND,))
    assert folded == replace(after, asked_at=100.0)


def test_a_refused_wake_holds_quietly_until_the_expiry_ask() -> None:
    owed = {"unread": (FIRST,)}
    woke = decide(RESET, facts(**owed))
    refused = after_send(
        woke.state, SendResult.REFUSED, now=100.0, active_turn=False, wake=woke.wake
    )

    # The re-evaluation a failed send triggers neither repeats the wake nor publishes.
    assert decide(refused, facts(**owed)).decision == WAIT
    assert decide(refused, facts(**owed, candidate=None)).decision == WAIT
    # With nothing left unread, a ready tree publishes as it would after any refused ask.
    assert decide(refused, facts()).decision == PUBLISH

    # A turn end is a new chance.
    assert decide(refused, facts(**owed, end=GOOD_END)).decision == ASK_END
    assert decide(refused, facts(**owed, end=GOOD_END)).wake == (FIRST,)

    asked = decide(refused, facts(**owed, expired=True))
    assert asked.decision == EXPIRY_ASK
    assert asked.wake == (FIRST,)


SENDS: list[tuple[str, HoldState, SendResult, HoldState]] = [
    ("mid-turn expiry", EXPIRY, SendResult.SENT, HoldState(ask=AskPhase.SENT, answer=SPENT)),
    ("turn end delivered", RESET, SendResult.SENT, HoldState(ask=AskPhase.SENT)),
    ("expiry refused, unasked", EXPIRY, SendResult.REFUSED, REFUSED_EXPIRY),
    (
        "expiry refused, asked before",
        replace(SETTLED, answer=OPEN),
        SendResult.REFUSED,
        replace(SETTLED, answer=OPEN),
    ),
    ("turn end refused", RESET, SendResult.REFUSED, HoldState(ask=AskPhase.SETTLED)),
    ("expiry dead", EXPIRY, SendResult.DEAD, HoldState(ask=AskPhase.SETTLED, answer=SPENT)),
]


@pytest.mark.parametrize(("kind", "before", "result", "after"), SENDS)
def test_send(kind: str, before: HoldState, result: SendResult, after: HoldState) -> None:
    del kind
    assert after_send(before, result, now=100.0, active_turn=True) == replace(after, asked_at=100.0)


def test_only_an_expiry_ask_between_turns_closes_on_its_reply() -> None:
    landed = HoldState(ask=AskPhase.SENT, asked_at=100.0, answer=SPENT, reply_closes=True)
    assert after_send(EXPIRY, SendResult.SENT, now=100.0, active_turn=False) == landed
    assert after_send(EXPIRY, SendResult.REFUSED, now=100.0, active_turn=False) == replace(
        REFUSED_EXPIRY, asked_at=100.0
    )
    assert after_send(RESET, SendResult.SENT, now=100.0, active_turn=False) == HoldState(
        ask=AskPhase.SENT, asked_at=100.0
    )
    # A later mid-turn ask does not cancel a pending close.
    assert after_send(
        replace(landed, answer=OPEN), SendResult.SENT, now=101.0, active_turn=True
    ) == (replace(landed, asked_at=101.0))


def test_grace_starts_when_the_send_ends() -> None:
    folded = after_send(RESET, SendResult.SENT, now=100.0, active_turn=False)
    assert folded.asked_at == 100.0
    assert decide(folded, facts()).decision == WAIT


def completion(**overrides: Any) -> CompletionState:
    defaults: dict[str, Any] = {
        "phase": "waiting",
        "candidate": GOOD,
        "assessment": READY,
        "deadline_at": None,
        "stabilization_at": None,
        "stabilization_generation": None,
    }
    return CompletionState(**(defaults | overrides))


TASK_BLOCKED = WorkAssessment(disposition="blocked", blockers=(TASK,), generation=0)
STREAM_CLOSED = TerminalEventOutcome(
    status=SpawnStatus.FAILED, exit_code=1, error="stream_closed_while_awaiting_done"
)
# coordinator state, intentional stop, dead, outcome
CLOSES: list[tuple[dict[str, Any], bool, bool, TerminalEventOutcome | None]] = [
    ({"candidate": None}, False, False, None),
    ({}, False, True, GOOD),
    ({"active_turn": True}, False, False, STREAM_CLOSED),
    ({"active_turn": True}, False, True, BACKEND_DEAD_OUTCOME),
    ({"assessment": BLOCKED}, True, True, STREAM_CLOSED),
    ({"assessment": None}, False, False, STREAM_CLOSED),
]


@pytest.mark.parametrize(("state", "intentional", "dead", "outcome"), CLOSES)
def test_close(
    state: dict[str, Any], intentional: bool, dead: bool, outcome: TerminalEventOutcome | None
) -> None:
    closed = outcome_at_close(completion(**state), intentional_stop=intentional, dead=dead)
    assert closed == outcome


# coordinator state, dead, defers
DEFERS: list[tuple[dict[str, Any], bool, bool]] = [
    ({"assessment": BLOCKED}, False, True),
    ({"assessment": BLOCKED}, True, False),
    ({"assessment": TASK_BLOCKED}, False, False),
    ({"assessment": BLOCKED, "candidate": None}, False, False),
    ({"assessment": None}, False, False),
]


@pytest.mark.parametrize(("state", "dead", "defers"), DEFERS)
def test_defer_close(state: dict[str, Any], dead: bool, defers: bool) -> None:
    assert defers_close(completion(**state), dead=dead) is defers


# state, done, rearm, state after, rearm stands
CLOSING = HoldState(closing=True)
SIGNALS: list[tuple[HoldState, bool, bool, HoldState, bool]] = [
    (RESET, True, False, CLOSING, False),
    (RESET, True, True, RESET, True),
    (CLOSING, False, True, RESET, True),
    # A `done` after a rearm: the state a rearm leaves still takes it.
    (HoldState(rearmed=True), True, False, HoldState(rearmed=True, closing=True), False),
    (SENT, True, False, replace(SENT, closing=True), False),
]


@pytest.mark.parametrize(("before", "done", "rearm", "after", "stands"), SIGNALS)
def test_signals(
    before: HoldState, done: bool, rearm: bool, after: HoldState, stands: bool
) -> None:
    assert after_signals(before, done=done, rearm=rearm) == (after, stands)


# state, a turn running, wake. The grace is 5 s.
WAKES: list[tuple[HoldState, bool, float | None]] = [
    (SETTLED, False, None),
    (SENT, False, 104.0),
    # Spacing restarts at the turn's end, so a due lease must not spin through the turn.
    (HoldState(lease=SpacedLease(50.0)), True, None),
    (replace(SENT, lease=SpacedLease(101.0)), False, 101.0),
    (replace(SENT, lease=SpacedLease(200.0)), False, 104.0),
]


@pytest.mark.parametrize(("state", "active_turn", "wake"), WAKES)
def test_wake(state: HoldState, active_turn: bool, wake: float | None) -> None:
    assert next_wake(state, 5.0, active_turn=active_turn) == wake


def test_spacing_restarts_at_each_turn_end() -> None:
    state = HoldState(rearmed=True, lease=SpacedLease(50.0))
    assert decide(state, facts(end=GOOD_END)).state.lease == SpacedLease(370.0)


# state, blockers, has a candidate, skips the ask, a turn running; what must and must not show.
# The children named are the ones `state.answer` owes.
ASK_TEXT: list[
    tuple[
        HoldState, tuple[DiagnosticBlocker, ...], bool, bool, bool, tuple[str, ...], tuple[str, ...]
    ]
] = [
    # The ask names what a reply would close over, with its report, before what runs.
    (
        NAMED,
        (CHILD,),
        True,
        False,
        False,
        ("p3 (failed), report at /r/p3/report.md", "Read them", "spawns p2"),
        ("Nothing Meridian can see is running. Spawns",),
    ),
    # The ask between turns names what runs and what closing stops.
    (
        EXPIRY,
        (CHILD, TASK),
        True,
        True,
        False,
        ("spawns p2", "background tasks t1", "cancels those spawns", "stops those background"),
        ("spawn wait", "spawn done"),
    ),
    (EXPIRY, (), False, False, False, ("your reply is this spawn's report", "--long"), ()),
    # A mid-turn expiry keeps #886's nudge: the reply closes nothing there.
    (EXPIRY, (CHILD,), True, True, True, ("spawn done", "Finishing cancels"), ("spawn wait",)),
    # With nothing running, the turn-end ask has the child check its report against the request.
    (CHECKED, (), True, False, False, ("against what you were asked", "is kept", "spawn done"), ()),
    # The turn-end ask keeps its report rule, and loses `spawn wait`.
    (CHECKED, (CHILD,), True, False, False, ("is kept", "spawn done"), ("spawn wait",)),
]


@pytest.mark.parametrize(
    ("state", "blockers", "candidate", "skips", "active", "shown", "hidden"), ASK_TEXT
)
def test_nudge_text(
    state: HoldState,
    blockers: tuple[DiagnosticBlocker, ...],
    candidate: bool,
    skips: bool,
    active: bool,
    shown: tuple[str, ...],
    hidden: tuple[str, ...],
) -> None:
    wake = (SECOND,) if "Read them" in shown else ()
    text = nudge_text(
        state, blockers, wake, has_candidate=candidate, skips_ask=skips, active_turn=active
    )
    assert all(part in text for part in shown), text
    assert not any(part in text for part in hidden), text


def test_nudge_identifies_the_unread_child_needed_before_finish() -> None:
    text = nudge_text(RESET, (), (SECOND,), has_candidate=True, skips_ask=False, active_turn=False)

    assert SECOND.spawn_id in text
    assert "meridian spawn done" in text


# state, action, deadline: 300 s after now while `answer` is open, otherwise the window
DEADLINES: list[tuple[HoldState, ProfileAction, float | None]] = [
    (RESET, "wait", 900.0),
    (HoldState(answer=OPEN), "wait", 400.0),
    (HoldState(answer=OPEN), "fail", None),
]


@pytest.mark.parametrize(("state", "action", "deadline"), DEADLINES)
def test_deadline(state: HoldState, action: ProfileAction, deadline: float | None) -> None:
    assert next_deadline(state, action, now=100.0, window_ends=900.0) == deadline


def test_events() -> None:
    held = replace(SENT, answer=SPENT)
    assert after_event(held, turn_started=True, work_in_turn=False) == replace(
        held, ask=AskPhase.SETTLED
    )
    assert after_event(held, turn_started=False, work_in_turn=True) == replace(held, answer=None)
    assert after_event(RESET, turn_started=True, work_in_turn=False) == RESET
    assert after_event(REFUSED, turn_started=True, work_in_turn=False) == REFUSED
    # Work closes the window: the child is due a fresh turn-end ask.
    assert after_event(REFUSED, turn_started=False, work_in_turn=True) == replace(
        REFUSED, ask=AskPhase.UNASKED, answer=None
    )


def test_a_turn_with_no_text_keeps_the_report() -> None:
    facts = AttemptFacts()
    facts.set_text("first")
    facts.update_report("capture")
    facts.update_report("add")
    assert facts.completion_text == "first"

    facts.set_text("Done.")
    facts.update_report("skip_reply")
    facts.update_report("add")
    assert facts.completion_text == "first"

    facts.set_text("follow-up")
    facts.update_report("add")
    facts.update_report("add")
    assert facts.completion_text == "first\n\n---\n\nfollow-up"


def test_check_reply_clears_after_turn_end_and_failed_send() -> None:
    # After a check turn ends without publishing (e.g. blocked), a later work turn is captured.
    checked = replace(SETTLED, reply=Reply.CHECK)
    step = decide(checked, facts(end=GOOD_END, assessment=BLOCKED))
    assert step.state.reply is Reply.WORK

    # A refused or dead check send never reached the child, so the next turn is ordinary work.
    assert after_send(CHECKED, SendResult.REFUSED, now=100.0, active_turn=False).reply is Reply.WORK
    assert after_send(CHECKED, SendResult.DEAD, now=100.0, active_turn=False).reply is Reply.WORK


def test_message_during_check_only_replaces_if_delivered_before_end() -> None:
    in_flight = message_started(CHECKED, now=100.0)
    assert in_flight.sending == 1
    assert in_flight.reply is Reply.CHECK

    refused = message_ended(in_flight, now=100.1, delivered=False)
    assert refused.sending == 0
    assert refused.reply is Reply.CHECK
    assert refused.messaged is False
    assert refused.turn_due is None

    delivered = message_ended(in_flight, now=100.1, delivered=True)
    assert delivered.sending == 0
    assert delivered.reply is Reply.MESSAGE
    assert delivered.messaged is True
    assert delivered.turn_due is not None
    ended = decide(in_flight, facts(end=GOOD_END, now=100.05)).state
    late = message_ended(ended, now=100.1, delivered=True)
    assert late.reply is Reply.WORK
    assert late.messaged is True

    # A later refusal must not leave the answered message attached to the next turn.
    second = message_started(delivered, now=100.2)
    answered = decide(second, facts(end=GOOD_END, now=100.3)).state
    refused = message_ended(answered, now=100.4, delivered=False)
    wake = decide(refused, facts(now=102.0, unread=(FIRST,)))
    assert wake.wake == (FIRST,)
    assert wake.state.reply is Reply.WORK
