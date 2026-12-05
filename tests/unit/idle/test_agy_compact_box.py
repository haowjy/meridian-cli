import pytest

from meridian.lib.harness.agy.terminal import (
    Draft,
    DraftChanged,
    TerminalUnavailable,
    _draft,
    _require_compact_box,
)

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


def test_compaction_requires_the_exact_command_before_enter() -> None:
    for footer in ("esc to cancel", STATUSLINE):
        _require_compact_box(f"{RULE}\n> /compact\n{RULE}\n{MENU}\n{footer}")
    with pytest.raises(DraftChanged):
        _require_compact_box(f"{RULE}\n> /compact\n  someone's draft\n{RULE}\n{MENU}\n{STATUSLINE}")
    with pytest.raises(TerminalUnavailable):
        _require_compact_box(f"{RULE}\n> /compact\n{RULE}\n{STATUSLINE}")
