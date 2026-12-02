from meridian.lib.harness.agy.terminal import _empty_box


def test_compaction_requires_an_empty_agy_box() -> None:
    # Trimmed from agy 1.5.22 herdr/tmux captures, including the live watcher panel.
    rule = "────────────────────────────────────────────────────────────────────────────────"
    footer = "? for shortcuts         auto · Gemini 4 Hydrogen · low · 1 task(s) · /tasks"
    watcher = f"  ● [10:24:41] /usr/bin/perl -MFcntl=:flock ... running\n{rule}"
    for box in (">", "> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)"):
        assert _empty_box(f"{rule}\n{box}\n{rule}\n{footer}\n\n")
        assert _empty_box(f"{rule}\n{box}\n{rule}\n{watcher}\n{footer}\n")
    for draft in ("> keepme", "> ↑ 30 more lines\n  abc", "> question\n  ? for shortcuts"):
        assert not _empty_box(f"{rule}\n{draft}\n{rule}\n{watcher}\n  auto · Gemini 4")
    assert not _empty_box(f"{rule}\n>\n{rule}\nesc to cancel")
