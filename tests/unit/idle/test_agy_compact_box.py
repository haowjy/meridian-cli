import asyncio
import json
import time
from datetime import UTC, datetime
from pathlib import Path

import pytest
from pytest import MonkeyPatch

from meridian.lib.harness.agy import idle as agy_idle
from meridian.lib.harness.agy.idle import AgyIdleSensor
from meridian.lib.harness.agy.terminal import (
    Draft,
    Terminal,
    TerminalUnavailable,
    _draft,
    _require_compact_box,
)
from meridian.lib.harness.agy.transcript import transcript_path
from meridian.lib.harness.idle_types import CompactionOutcome
from meridian.lib.platform.mux import MuxTerminal

RULE = "────────────────────────────────────────────────────────────────────────────────"
STATUSLINE = "Gemini 4 Neon (Medium) 211k/1048k 5h 5% 7d 25% ux-lead c3092 main"
WATCHER = f"  ● [10:24:41] /usr/bin/perl -MFcntl=:flock ... running\n{RULE}"
MENU = "> /compact  Summarize context\n\n↑/↓ Navigate · enter Select · tab Complete"


def test_compaction_reads_the_lowest_agy_input_box() -> None:
    older_box = f"{RULE}\n> not the draft\n{RULE}\n"
    for below in ("", "\n? for shortcuts", f"\n{STATUSLINE}\nsecond line", f"\n{WATCHER}"):
        assert _draft(f"{older_box}{RULE}\n>\n{RULE}{below}\n") == Draft()
    assert _draft(
        f"{RULE}\n> ↑ 2 more lines\n  keepme\n  and this\n{RULE}\n{WATCHER}\n{STATUSLINE}"
    ) == Draft(("keepme", "and this"), above=2)
    with pytest.raises(TerminalUnavailable):
        _draft(f"{RULE}\n> a clipped box\n{STATUSLINE}")


def test_compaction_reads_the_permission_mode_placeholder_as_empty() -> None:
    # Seen on agy 1.5.30; Auto mode is the default, and a narrow box cuts the text.
    for placeholder in (
        "Auto mode: edits & safe commands auto-approved (shift+tab to cycle)",
        "Plan mode: research & plan only (shift+tab to cycle)",
        "Accept-edits mode: file ...",
    ):
        assert _draft(f"{RULE}\n> {placeholder}\n{RULE}\n{STATUSLINE}") == Draft()


def test_compaction_requires_the_exact_command_before_enter() -> None:
    for footer in ("esc to cancel", STATUSLINE):
        _require_compact_box(f"{RULE}\n> /compact\n{RULE}\n{MENU}\n{footer}")
    with pytest.raises(TerminalUnavailable):
        _require_compact_box(f"{RULE}\n> /compact\n  someone's draft\n{RULE}\n{MENU}\n{STATUSLINE}")
    with pytest.raises(TerminalUnavailable):
        _require_compact_box(f"{RULE}\n> /compact\n{RULE}\n{STATUSLINE}")


def test_clear_box_empty_is_noop_and_nonempty_clears(monkeypatch: MonkeyPatch) -> None:
    term = Terminal(MuxTerminal(kind="herdr", id="term-1"))
    keys: list[tuple[str, ...]] = []
    screens: list[str] = []

    async def fake_keys(_self: Terminal, *herdr_keys: str, tmux_keys: tuple[str, ...]) -> None:
        _ = tmux_keys
        keys.append(herdr_keys)

    async def fake_screen(_self: Terminal) -> str:
        return screens.pop(0) if len(screens) > 1 else screens[0]

    monkeypatch.setattr(Terminal, "_keys", fake_keys)
    monkeypatch.setattr(Terminal, "_screen", fake_screen)

    # Empty box: sends only ctrl+end, no clear keys.
    screens = [f"{RULE}\n>\n{RULE}\n"]
    asyncio.run(term.clear_box())
    assert keys == [("ctrl+end",)]

    # Non-empty box: clears line by line until empty.
    keys.clear()
    screens = [
        f"{RULE}\n> line one\n  line two\n{RULE}\n",
        f"{RULE}\n> line one\n{RULE}\n",
        f"{RULE}\n>\n{RULE}\n",
    ]
    asyncio.run(term.clear_box())
    assert keys == [("ctrl+end",), ("end", "ctrl+u"), ("end", "ctrl+u")]

    # Box that refuses to clear raises TerminalUnavailable.
    keys.clear()
    screens = [f"{RULE}\n> stuck text\n{RULE}\n"]
    monkeypatch.setattr("meridian.lib.harness.agy.terminal._SCREEN_SETTLE_POLLS", 2)
    monkeypatch.setattr("meridian.lib.harness.agy.terminal._SCREEN_POLL_SECONDS", 0)
    with pytest.raises(TerminalUnavailable, match="did not clear"):
        asyncio.run(term.clear_box())
    assert keys == [("ctrl+end",), ("end", "ctrl+u")]


def test_agy_sensor_compact_clears_verifies_and_confirms(
    tmp_path: Path, monkeypatch: MonkeyPatch
) -> None:
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path))
    proc_dir = tmp_path / "agy" / "100-1"
    proc_dir.mkdir(parents=True)
    conv = "conv-compact"
    transcript = transcript_path(tmp_path / ".gemini" / "antigravity-cli" / "brain", conv)
    transcript.parent.mkdir(parents=True)
    transcript.write_text("", encoding="utf-8")

    monkeypatch.setattr(agy_idle, "conversation_present", lambda *_a, **_kw: True)
    calls: list[str] = []

    class FakeTerminal:
        def __init__(self, *, fail_box: bool = False) -> None:
            self.fail_box = fail_box

        async def verify(self, _proc_dir: Path) -> None:
            calls.append("verify")

        async def follow_live(self) -> None:
            calls.append("follow_live")

        async def clear_box(self) -> None:
            calls.append("clear_box")

        async def type_compact(self) -> None:
            calls.append("type_compact")

        async def require_compact_box(self) -> None:
            calls.append("require_compact_box")
            if self.fail_box:
                raise TerminalUnavailable("agy did not show exactly /compact before Enter")

        async def press_enter(self) -> None:
            calls.append("press_enter")
            now = datetime.now(UTC).isoformat()
            with transcript.open("a", encoding="utf-8") as handle:
                handle.write(
                    json.dumps(
                        {
                            "type": "USER_INPUT",
                            "source": "USER_EXPLICIT",
                            "step_index": 5,
                            "content": "<USER_REQUEST>\n/compact\n</USER_REQUEST>",
                            "created_at": now,
                        }
                    )
                    + "\n"
                    + json.dumps({"type": "CHECKPOINT"})
                    + "\n"
                )

        async def compacting(self) -> bool:
            return False

    sensor = AgyIdleSensor(
        proc_dir, conv, stored_turn_id=None, report_activity=lambda _: None, poll_seconds=0
    )
    sensor._compact_offset = 0
    sensor._terminal = FakeTerminal()  # type: ignore[assignment]
    expires_at = time.time_ns() // 1_000_000 + 60_000

    assert asyncio.run(sensor.compact(expires_at=expires_at)) == CompactionOutcome()
    assert calls == [
        "verify",
        "follow_live",
        "clear_box",
        "type_compact",
        "verify",
        "require_compact_box",
        "press_enter",
    ]

    # When require_compact_box fails, press_enter is never called.
    calls.clear()
    transcript.write_text("", encoding="utf-8")
    sensor._terminal = FakeTerminal(fail_box=True)  # type: ignore[assignment]
    outcome = asyncio.run(sensor.compact(expires_at=expires_at))
    assert outcome == CompactionOutcome(
        skip_reason="agy did not show exactly /compact before Enter"
    )
    assert "press_enter" not in calls
