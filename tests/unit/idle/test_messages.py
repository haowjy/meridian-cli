from meridian.lib.idle.messages import stage_notice
from meridian.lib.notify import SessionLabel
from meridian.lib.state.idle_store import IdleSchedule, IdleState


def test_idle_notices_without_excerpts_keep_the_next_action() -> None:
    state = IdleState(
        harness="codex",
        session="s1",
        stretch=1,
        stretch_open=True,
        anchor=1,
        idle_since_ms=1,
        schedule=IdleSchedule(),
        updated_at_ms=1,
        last_user_text="private prompt",
        last_assistant_text="private answer",
    )
    label = SessionLabel(agent="worker", harness="codex", work_id="fix-cache")

    push = stage_notice("push", state, label, include_messages=False, now_ms=1, warn_email=True)
    warn = stage_notice("warn", state, label, include_messages=False, now_ms=1, warn_email=True)

    assert push.body == 'Your turn\nworker (codex) on work: "fix-cache"'
    assert (
        warn.body
        == 'Cache expiry warning: reply to keep it warm\nworker (codex) on work: "fix-cache"'
    )
    assert push.title == "[idle] worker (codex)"
    assert warn.title == "[cache warning] worker (codex)"
    assert not push.email
    assert warn.email
