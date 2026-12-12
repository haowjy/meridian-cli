from __future__ import annotations

import pytest

from meridian.lib.config.models import MeridianConfig
from meridian.lib.harness.idle_types import BackgroundTask, CacheTtl
from meridian.lib.idle.service import effective, resolve_policy
from tests.support.idle import Sender, service


def test_a_harness_warn_minutes_overrides_the_global_one_for_that_harness_only() -> None:
    config = MeridianConfig.model_validate(
        {"harness": {"agy": {"idle": {"warn_minutes": 1}}}, "idle": {"warn_minutes": 7}}
    )

    assert effective("warn_minutes", "agy", config, {}) == 1
    assert effective("warn_minutes", "codex", config, {}) == 7
    assert effective("warn_minutes", "agy", config, {"MERIDIAN_IDLE_WARN_MINUTES": "3"}) == 3
    env = {"MERIDIAN_HARNESS_IDLE_WARN_MINUTES_AGY": "2", "MERIDIAN_IDLE_WARN_MINUTES": "3"}
    assert effective("warn_minutes", "agy", config, env) == 2


def test_agy_leaves_config_ttl_unset_for_detection_unless_overridden() -> None:
    def ttl(config: dict[str, object]) -> object:
        return resolve_policy("agy", MeridianConfig.model_validate(config), {}).ttl_seconds

    assert ttl({}) is None
    assert ttl({"harness": {"agy": {"idle": {"ttl_seconds": 400}}}}) == 400
    assert resolve_policy("agy", MeridianConfig.model_validate({}), {}).warn_minutes == 10


def test_env_values_meet_the_constraints_file_values_do() -> None:
    config = MeridianConfig.model_validate({})

    for name in ("MERIDIAN_IDLE_WARN_MINUTES", "MERIDIAN_HARNESS_IDLE_WARN_MINUTES_AGY"):
        with pytest.raises(ValueError, match=name):
            effective("warn_minutes", "agy", config, {name: "-5"})
    with pytest.raises(ValueError, match="MERIDIAN_IDLE_QUICK_TURN_PUSH_SECONDS"):
        effective(
            "quick_turn_push_seconds", "agy", config, {"MERIDIAN_IDLE_QUICK_TURN_PUSH_SECONDS": "0"}
        )


def test_a_warning_that_acts_answers_the_push_for_the_rest_of_the_stretch() -> None:
    config = MeridianConfig.model_validate({"harness": {"agy": {"idle": {"ttl_seconds": 1200}}}})
    idle, clock, store, sender = service(config=config)
    clock.value = 1_000_000
    armed = idle.arm(
        harness="agy", session="c1", implies_return=True, turn_id="1", returned_at_ms=970_000
    )
    assert armed.push_at is None  # the warning is first and replaces it
    clock.value = armed.warn_at or 0
    idle.fire("warn", harness="agy", session="c1", stretch=armed.stretch, anchor=armed.anchor)

    clock.value += 30_000
    later = idle.arm(harness="agy", session="c1")  # a turn the session started itself

    assert later.push_at is None
    assert store.read("agy", "c1").push_owed_since_ms is None  # type: ignore[union-attr]
    assert len(sender.notices) == 1


def test_config_role_and_enabled_gates_do_not_write() -> None:
    disabled, _, disabled_store, _ = service(
        config=MeridianConfig.model_validate({"idle": {"enabled": False}})
    )
    spawn, _, spawn_store, _ = service(env={"MERIDIAN_SESSION_ROLE": "spawn"})

    assert disabled.arm(harness="example", session="s1").reason == "idle-disabled"
    assert spawn.arm(harness="example", session="s1").reason == "role"
    assert disabled.return_(harness="example", session="s1").stretch_closed is None
    assert spawn.return_(harness="example", session="s1").stretch_closed is None
    assert disabled_store.states == {}
    assert spawn_store.states == {}


def test_a_return_reported_at_the_turn_end_still_gets_the_long_turn_delay() -> None:
    idle, clock, store, _ = service()
    clock.value = 600_000  # the turn ends ten minutes after the user typed

    armed = idle.arm(harness="example", session="s1", implies_return=True, returned_at_ms=0)

    assert armed.push_at == clock.value + 60_000
    assert store.read("example", "s1").push_owed_since_ms == 0  # type: ignore[union-attr]


def test_arm_opens_reanchors_and_never_reenables_a_done_stage() -> None:
    idle, clock, store, sender = service()
    first = idle.arm(harness="example", session="s1", ttl_seconds=3600)
    clock.value = first.push_at or 0
    fired = idle.fire(
        "push",
        harness="example",
        session="s1",
        stretch=1,
        anchor=1,
    )
    clock.value += 1000
    second = idle.arm(harness="example", session="s1", ttl_seconds=3600)

    assert fired.decision == "act"
    assert sender.notices[0].body.splitlines()[0] == "Your turn"
    assert (second.stretch, second.anchor, second.push_at) == (1, 2, None)
    saved = store.read("example", "s1")
    assert saved is not None
    assert saved.done == {"push": "sent"}
    assert saved.schedule.push_at is None
    assert saved.schedule.warn_at is not None

    clock.value = saved.schedule.warn_at
    warn_fired = idle.fire("warn", harness="example", session="s1", stretch=1, anchor=2)
    assert warn_fired.decision == "act"

    clock.value += 1000
    third = idle.arm(harness="example", session="s1", ttl_seconds=3600)
    assert (third.stretch, third.anchor, third.warn_at) == (1, 3, None)
    after_warn_rearm = store.read("example", "s1")
    assert after_warn_rearm is not None
    assert after_warn_rearm.schedule.push_at is None
    assert after_warn_rearm.schedule.warn_at is None

    # A user return opens a fresh stretch and arms warn_at again.
    clock.value += 1000
    fourth = idle.arm(harness="example", session="s1", ttl_seconds=3600, implies_return=True)
    assert (fourth.stretch, fourth.anchor) == (2, 1)
    assert fourth.warn_at is not None
    new_cycle = store.read("example", "s1")
    assert new_cycle is not None
    assert new_cycle.schedule.warn_at == fourth.warn_at


def test_replacing_a_scheduled_push_keeps_the_original_owed_time() -> None:
    idle, clock, store, _ = service()
    idle.return_(harness="example", session="s1")
    clock.value = 180_000

    delayed = idle.arm(
        harness="example",
        session="s1",
        background_tasks=(BackgroundTask("shell", "npm test"),),
    )
    assert delayed.push_at == 780_000
    assert store.read("example", "s1").push_owed_since_ms == 0  # type: ignore[union-attr]

    clock.value = 181_000
    replaced = idle.arm(harness="example", session="s1")
    assert replaced.push_at == 241_000
    assert store.read("example", "s1").push_owed_since_ms == 0  # type: ignore[union-attr]


def test_failed_notification_is_final_and_not_retried() -> None:
    sender = Sender(ok=False)
    idle, clock, store, _ = service(sender=sender)
    armed = idle.arm(harness="example", session="s1", ttl_seconds=3600)
    clock.value = armed.push_at or 0

    first = idle.fire("push", harness="example", session="s1", stretch=1, anchor=1)
    second = idle.fire("push", harness="example", session="s1", stretch=1, anchor=1)
    assert first.decision == "act"
    assert second.reason == "stage-done"
    assert store.read("example", "s1").done["push"] == "failed"  # type: ignore[union-attr]
    assert len(sender.notices) == 1


def test_stale_anchor_fire_does_not_claim_the_new_anchor_stage() -> None:
    idle, clock, store, _ = service()
    idle.arm(harness="example", session="s1", ttl_seconds=3600)
    clock.value = 1
    current = idle.arm(harness="example", session="s1", ttl_seconds=3600)
    clock.value = current.push_at or 0

    result = idle.fire("push", harness="example", session="s1", stretch=1, anchor=1)

    assert result.reason == "stale-anchor"
    assert store.read("example", "s1").done == {}  # type: ignore[union-attr]


@pytest.mark.parametrize("include_messages", [True, False], ids=["include", "exclude"])
def test_arm_obeys_excerpt_policy_on_each_turn(include_messages: bool) -> None:
    idle, _, store, _ = service(
        config=MeridianConfig.model_validate({"notify": {"include_messages": include_messages}})
    )

    idle.arm(
        harness="example",
        session="s1",
        ttl_seconds=3600,
        last_user_text="  hello\nworld  ",
        last_assistant_text="reply " * 100,
    )
    first = store.read("example", "s1")
    assert first is not None
    if include_messages:
        assert first.last_user_text == "hello world"
        assert first.last_assistant_text is not None
        assert len(first.last_assistant_text) <= 280
    else:
        assert (first.last_user_text, first.last_assistant_text) == (None, None)

    idle.arm(harness="example", session="s1", ttl_seconds=3600)
    replaced = store.read("example", "s1")
    assert replaced is not None
    assert (replaced.last_user_text, replaced.last_assistant_text) == (None, None)


def test_held_push_stays_owed_until_the_turn_the_work_wakes() -> None:
    idle, clock, _store, _sender = service()
    clock.value = 10_000
    idle.return_(harness="example", session="s1")
    clock.value = 20_000
    held = idle.arm(
        harness="example",
        session="s1",
        ttl_seconds=3600,
        background_tasks=(BackgroundTask("shell", "meridian spawn wait"),),
    )
    # The wait yields (3000 s default) before the cache goes cold, so no warning either.
    assert (held.push_at, held.warn_at, held.push_held) == (None, None, "meridian spawns running")

    # The wake turn: the user has waited since their return, so the long-turn delay applies.
    clock.value = 3_000_000
    woken = idle.arm(harness="example", session="s1", ttl_seconds=3600)
    assert (woken.stretch, woken.anchor) == (held.stretch, held.anchor + 1)
    assert (woken.push_at, woken.warn_at) == (3_060_000, 3_000_000 + 50 * 60_000)


def test_arm_resolves_explicit_configured_then_detected_ttl() -> None:
    detected: list[str] = []

    def detect_ttl(**kwargs: object) -> CacheTtl:
        detected.append(str(kwargs["session_id"]))
        return CacheTtl(300, estimated=False)

    idle, _, store, _ = service(detect_ttl=detect_ttl)
    idle.arm(harness="example", session="explicit", ttl_seconds=600)
    idle.arm(harness="example", session="detected")

    configured, _, configured_store, _ = service(
        config=MeridianConfig.model_validate(
            {"harness": {"codex": {"idle": {"ttl_seconds": 900}}}}
        ),
        detect_ttl=detect_ttl,
    )
    configured.arm(harness="codex", session="configured")

    assert detected == ["detected"]
    assert store.read("example", "explicit").ttl_seconds == 600  # type: ignore[union-attr]
    assert store.read("example", "detected").ttl_seconds == 300  # type: ignore[union-attr]
    assert configured_store.read("codex", "configured").ttl_seconds == 900  # type: ignore[union-attr]
    assert store.read("example", "explicit").ttl_estimated is True  # type: ignore[union-attr]
    assert store.read("example", "detected").ttl_estimated is False  # type: ignore[union-attr]
    assert configured_store.read("codex", "configured").ttl_estimated is True  # type: ignore[union-attr]


def test_return_then_long_turn_uses_the_short_push_delay() -> None:
    idle, clock, store, _ = service()
    clock.value = 1_000
    idle.return_(harness="example", session="s1")
    clock.value += 120_000

    armed = idle.arm(harness="example", session="s1")

    assert armed.push_at == clock.value + 60_000
    assert store.read("example", "s1").push_owed_since_ms == 1_000  # type: ignore[union-attr]

    clock.value = armed.push_at
    idle.fire("push", harness="example", session="s1", stretch=1, anchor=1)
    assert store.read("example", "s1").push_owed_since_ms is None  # type: ignore[union-attr]


def test_effective_env_level_beats_more_specific_file_in_both_directions() -> None:
    specific_true = MeridianConfig.model_validate(
        {
            "harness": {"codex": {"idle": {"enabled": True}}},
            "idle": {"enabled": False},
        }
    )
    specific_false = MeridianConfig.model_validate(
        {
            "harness": {"codex": {"idle": {"enabled": False}}},
            "idle": {"enabled": True},
        }
    )

    assert effective("enabled", "codex", specific_true, {"MERIDIAN_IDLE_ENABLED": "0"}) is False
    assert effective("enabled", "codex", specific_false, {"MERIDIAN_IDLE_ENABLED": "1"}) is True
    assert effective("enabled", "codex", specific_true, {}) is True


def test_wake_after_acted_warning_starts_a_new_cycle_but_skipped_or_failed_does_not() -> None:
    config = MeridianConfig.model_validate(
        {"harness": {"claude": {"idle": {"ttl_seconds": 1200, "keepwarm": True}}}}
    )
    idle, clock, store, _ = service(config=config)
    clock.value = 1_000_000
    first = idle.arm(harness="claude", session="s1", implies_return=True, turn_id="t1")
    assert first.stretch == 1 and first.warn_at is not None

    # Warning acts ("sent"): a wake after it opens a fresh cycle (even after stop-waiting).
    clock.value = first.warn_at
    fired = idle.fire("warn", harness="claude", session="s1", stretch=1, anchor=1)
    assert fired.decision == "act"
    claimed = idle.claim_prompt(harness="claude", session="s1", stretch=1, context_tokens=50_000)
    assert claimed.action == "send" and claimed.compact_offered is False
    stopped = idle.arm(
        harness="claude",
        session="s1",
        prompt_nonce=claimed.nonce,
        prompt_replies=("stop-waiting",),
    )
    assert stopped.stretch == 1 and stopped.prompt_action == "end"

    # Legacy caller (wake=False) does not open a new stretch.
    legacy = idle.arm(harness="claude", session="s1")
    assert legacy.stretch == 1

    # Non-return wake (wake=True) opens stretch 2 with fresh schedule and keepwarm budget.
    clock.value += 10_000
    woken = idle.arm(harness="claude", session="s1", wake=True)
    assert (woken.stretch, woken.anchor) == (2, 1)
    assert woken.warn_at is not None
    assert store.read("claude", "s1").last_turn_id == "t1"  # type: ignore[union-attr]
    assert idle.keepwarm_control(harness="claude", session="s1").sent == 0

    # A skipped warning (late-fire) does NOT open a new stretch on a subsequent wake.
    clock.value = woken.warn_at + 600_000
    skipped = idle.fire("warn", harness="claude", session="s1", stretch=2, anchor=1)
    assert skipped.decision == "skip"
    after_skip = idle.arm(harness="claude", session="s1", wake=True)
    assert after_skip.stretch == 2

    # A failed warning does NOT open a new stretch on a subsequent wake.
    failed_idle, failed_clock, _, _ = service(config=config, sender=Sender(ok=False))
    failed_clock.value = 1_000_000
    f1 = failed_idle.arm(harness="claude", session="s2", implies_return=True, turn_id="t1")
    assert f1.warn_at is not None
    failed_clock.value = f1.warn_at
    failed_idle.fire("warn", harness="claude", session="s2", stretch=1, anchor=1)
    after_fail = failed_idle.arm(harness="claude", session="s2", wake=True)
    assert after_fail.stretch == 1
