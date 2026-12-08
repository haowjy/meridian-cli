"""``tabular`` fits a table only inside a fit scope; everywhere else agents get every column."""

from __future__ import annotations

from meridian.lib.core.formatting import fit_tables_to, tabular

ROWS = [
    ["ID", "AGENT", "TERM", "DESC"],
    ["c1", "tech-lead (claude-opus-5-5)", "-", "a long description of what this session does"],
]


def test_outside_a_fit_scope_every_column_stays_whole() -> None:
    lines = tabular(ROWS, free_text=(1, 3), drop=(2, 1), header=True).splitlines()

    assert lines[1].split("  ")[0] == "c1"
    assert "tech-lead (claude-opus-5-5)" in lines[1]
    assert lines[1].endswith("a long description of what this session does")
    assert lines[0].split() == ["ID", "AGENT", "TERM", "DESC"]


def test_a_narrow_fit_drops_the_empty_column_then_the_next_and_clips_free_text() -> None:
    with fit_tables_to(30):
        lines = tabular(ROWS, free_text=(1, 3), drop=(1, 2), header=True).splitlines()

    assert lines[0].split() == ["ID", "DESC"]
    assert all(len(line) <= 30 for line in lines)
    assert lines[1].endswith("…")
