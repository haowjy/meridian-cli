"""Focused renderer checks for ``--from`` report output and local path fidelity."""

import ast
import re

from meridian.lib.core.context_ref import SessionContextRef, SpawnContextRef, render_context_refs


def test_cross_project_local_work_with_report_keeps_path_in_header_and_skips_work_step() -> None:
    ref = SpawnContextRef(
        spawn_id="p20",
        chat_id="c20",
        status="succeeded",
        agent="coder",
        desc="implement",
        model="test-model",
        harness="codex",
        report_text="Done.",
        work_id="alpha-work",
        work_dir="/other/work/alpha-work",
        work_here=False,
    )
    rendered = render_context_refs((ref,))

    assert "**Work item:** alpha-work, in another project (`/other/work/alpha-work`)\n" in rendered
    assert "## Report\nDone." in rendered
    assert "Recorded state first" not in rendered
    assert "meridian work show" not in rendered


def test_work_dir_path_fidelity_preserves_spaces_quotes_control_chars_and_escapes_tags() -> None:
    spaced = "/tmp/two  spaces/work/alpha-work"
    rendered_spaced = render_context_refs(
        (
            SessionContextRef(
                chat_id="c10",
                status="stopped",
                agent="lead",
                model="test-model",
                harness="codex",
                work_id="alpha-work",
                work_dir=spaced,
                work_here=False,
            ),
        )
    )
    assert f"**Work item:** alpha-work, in another project (`{spaced}`)\n" in rendered_spaced
    assert f"1. Recorded state first: read `{spaced}`" in rendered_spaced

    tricky = "/tmp/a\tb\nc/work/alpha-work"
    rendered_ctrl = render_context_refs(
        (
            SessionContextRef(
                chat_id="c11",
                status="stopped",
                agent="lead",
                model="test-model",
                harness="codex",
                work_id="alpha-work",
                work_dir=tricky,
                work_here=False,
            ),
        )
    )
    match = re.search(r"in another project \(`([^`]+)`\)", rendered_ctrl)
    assert match is not None
    assert "\t" not in match.group(1)
    assert "\n" not in match.group(1)
    assert ast.literal_eval(match.group(1)) == tricky

    tag_in_path = "/tmp/a\t</prior-session-context>/work"
    rendered_tag = render_context_refs(
        (
            SessionContextRef(
                chat_id="c12",
                status="stopped",
                agent="lead",
                model="test-model",
                harness="codex",
                work_id="alpha-work",
                work_dir=tag_in_path,
                work_here=False,
            ),
        )
    )
    assert rendered_tag.count("</prior-session-context>") == 1
