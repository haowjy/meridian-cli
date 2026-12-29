"""``spawn subagents`` against real ``mars agents`` output, captured from Mars 0.42.

The fixtures under ``tests/fixtures/mars_0_42`` are Mars's stdout with ``route_trace`` removed
and paths made generic; they carry the nulls (``description``, ``model``) the views must read.
A list row's ``models`` are the rows ``show`` gives for that agent, as later Mars lists send them.
"""

from __future__ import annotations

import subprocess
from pathlib import Path

import pytest

from meridian.lib.catalog.mars_cli import MARS_MIN_VERSION, MarsLocation
from meridian.lib.ops import mars
from meridian.lib.ops.spawn.models import (
    SpawnSubagentEntry,
    SpawnSubagentOutput,
    SpawnSubagentsOutput,
)

FIXTURES = Path(__file__).parents[2] / "fixtures" / "mars_0_42"


@pytest.fixture
def mars_calls(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> list[list[str]]:
    calls: list[list[str]] = []

    def run(command: list[str], **_: object) -> subprocess.CompletedProcess[str]:
        if "--version" in command:
            return subprocess.CompletedProcess(command, 0, f"mars {MARS_MIN_VERSION}\n", "")
        calls.append(command)
        subject = (
            "agents_list"
            if "list" in command
            else f"agents_show_{command[command.index('show') + 1]}"
        )
        # With claude excluded Mars cannot route the primary; the other agents are unchanged.
        if "--exclude-harness" in command and subject in (
            "agents_list",
            "agents_show_lead",
            "agents_show_sub",
        ):
            subject += "_excluded"
        name = subject
        stdout = (FIXTURES / f"{name}.json").read_text(encoding="utf-8")
        return subprocess.CompletedProcess(command, 0, stdout, "")

    monkeypatch.setattr(mars, "resolve_mars_executable", lambda: "mars")
    monkeypatch.setattr(mars, "mars_location", lambda _root=None: MarsLocation(cwd=tmp_path))
    monkeypatch.setattr(mars, "_content_args", lambda _root: ())
    monkeypatch.setattr(mars.subprocess, "run", run)
    return calls


def test_views_read_real_mars_output_and_print_nothing(
    mars_calls: list[list[str]], capsys: pytest.CaptureFixture[str], tmp_path: Path
) -> None:
    inventory = mars.mars_agent_inventory(tmp_path, ["claude"])
    by_name = {entry.name: entry for entry in inventory.agents}
    entries = tuple(
        SpawnSubagentEntry(name=e.name, mode=e.mode, default=e.default, models=e.models)
        for e in inventory.agents
    )
    listing = SpawnSubagentsOutput(agents=entries).format_text()
    # A primary is routed without a spawn's exclusions: `meridian -a` applies none.
    assert by_name["lead"].default is not None and by_name["lead"].default.harness == "claude"
    assert by_name["coder"].default is not None and by_name["coder"].default.harness == "claude"
    assert "- coder [neon → terra]" in listing
    assert inventory.warnings == (
        "harness_order in /proj/mars.toml replaces the list in /home/u/config.toml",
    )

    view = mars.mars_agent_view(tmp_path, "reviewer")
    row, warnings = view.row, view.warnings
    text = SpawnSubagentOutput.model_validate(
        {"name": "reviewer", "selected": row["selected"], "models": row["models"]}
    ).format_text()
    assert text.splitlines()[0].startswith(
        "reviewer runs on terra (claude-sonnet-5-5) · claude, in place of its default opus"
    )
    assert "opus   default" in text
    assert "no installed, permitted harness offers `opus`" in text
    assert warnings == inventory.warnings
    assert capsys.readouterr().err == ""

    lead_row = mars.mars_agent_view(tmp_path, "lead", ["claude"]).row
    lead_text = SpawnSubagentOutput.model_validate(
        {
            "name": "lead",
            "mode": lead_row["mode"],
            "selected": lead_row["selected"],
            "models": lead_row["models"],
            "skipped_harnesses": ["claude"],
        }
    ).format_text()
    assert lead_text.splitlines()[0].startswith("lead runs on (harness default) · claude")
    assert "`meridian -a lead`" in lead_text and "for one spawn" not in lead_text
    assert "not a spawn" not in lead_text
    assert "A spawn of it skips claude" in lead_text


def test_excluded_harness_is_named_and_mixed_reasons_survive(
    mars_calls: list[list[str]], tmp_path: Path
) -> None:
    sub_row = mars.mars_agent_view(tmp_path, "sub", ["claude"]).row
    payload = {"name": "sub", "selected": sub_row["selected"], "models": sub_row["models"]}
    text = SpawnSubagentOutput.model_validate(
        {**payload, "skipped_harnesses": ["claude"]}
    ).format_text()
    assert text.splitlines()[0].startswith(
        "sub can't run: excluded by [spawn] deny_headless_harnesses (claude)"
    )
    assert "--exclude-harness" not in text

    # A fallback that failed for another reason keeps Mars's own text.
    mixed = {
        **payload,
        "models": [
            *payload["models"],
            {
                "model": "other",
                "role": "fallback",
                "runs": False,
                "reason": {
                    "code": "no_route",
                    "message": "no installed, permitted harness offers `other`",
                },
            },
        ],
        "skipped_harnesses": ["claude"],
    }
    assert (
        "no installed, permitted harness offers `other`"
        in SpawnSubagentOutput.model_validate(mixed).format_text()
    )


def test_a_row_shows_its_when_line_and_what_the_model_is_like() -> None:
    # The `when` line says what the model is for on this agent; the description says what
    # it is like, which a lead needs to brief it.
    text = SpawnSubagentOutput.model_validate(
        {
            "name": "coder",
            "selected": {"model": "neon", "harness": "agy", "prompting": "Name the task."},
            "models": [
                {
                    "model": "neon",
                    "role": "default",
                    "when": "Fix rounds and polish.",
                    "description": "Fast and literal.",
                    "note": "Avoid low effort.",
                    "prompting": "Name the task.",
                },
                {"model": "opus", "role": "backup", "description": "Strong design judgment."},
            ],
        }
    ).format_text()
    assert "Fix rounds and polish. Fast and literal. Avoid low effort." in text
    assert "Strong design judgment." in text
    assert "Briefing" not in text and "Name the task." not in text
