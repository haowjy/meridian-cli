import pytest

from meridian.lib.harness.agy.terminal import (
    Draft,
    DraftChanged,
    TerminalUnavailable,
    _draft,
    _require_compact_box,
)

RULE = "────────────────────────────────────────────────────────────────────────────────"


def test_compaction_reads_agy_drafts_above_the_watcher_panel() -> None:
    # Trimmed from agy 1.5.22 herdr/tmux captures, including the live watcher panel.
    footer = "? for shortcuts         auto · Gemini 4 Hydrogen · low · 1 task(s) · /tasks"
    watcher = f"  ● [10:24:41] /usr/bin/perl -MFcntl=:flock ... running\n{RULE}"
    for box in (">", "> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)"):
        assert _draft(f"{RULE}\n{box}\n{RULE}\n{footer}\n\n") == Draft()
        assert _draft(f"{RULE}\n{box}\n{RULE}\n{watcher}\n{footer}\n") == Draft()
    assert _draft(f"{RULE}\n> keepme\n  and this\n{RULE}\n{watcher}\n  auto · Gemini 4") == Draft(
        ("keepme", "and this")
    )
    with pytest.raises(TerminalUnavailable):
        _draft(f"{RULE}\n>\n{RULE}\nesc to cancel")


def test_compaction_requires_the_exact_command_before_enter() -> None:
    menu = (
        "> /compact  Summarize context\n\n↑/↓ Navigate · enter Select · tab Complete\nesc to cancel"
    )
    _require_compact_box(f"{RULE}\n> /compact\n{RULE}\n{menu}")
    with pytest.raises(DraftChanged):
        _require_compact_box(f"{RULE}\n> /compact\n  someone's draft\n{RULE}\n{menu}")
