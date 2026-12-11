"""Rendering of local, cross-project, and remote ``--from`` context blocks."""

from meridian.lib.core.context_ref import SessionContextRef, SpawnContextRef, render_context_refs


def _session_ref(
    *,
    work_id: str | None = "alpha-work",
    work_goal: str | None = "Ship alpha",
    work_dir: str | None = None,
    work_here: bool = False,
    machine: str | None = None,
    report_text: str | None = None,
) -> SessionContextRef:
    return SessionContextRef(
        chat_id="c10",
        primary_spawn_id="p10",
        status="stopped",
        agent="lead",
        model="test-model",
        harness="codex",
        report_text=report_text,
        work_id=work_id,
        work_goal=work_goal,
        work_dir=work_dir,
        work_here=work_here,
        machine=machine,
    )


def test_same_project_work_emits_work_show_and_no_path_suffix() -> None:
    rendered = render_context_refs(
        (_session_ref(work_dir="/proj/work/alpha-work", work_here=True),)
    )

    assert "**Work item:** alpha-work\n" in rendered
    assert "**Work goal:** Ship alpha\n" in rendered
    assert "in another project" not in rendered
    assert "1. Recorded state first: `meridian work show alpha-work`" in rendered


def test_cross_project_local_work_emits_path_instead_of_work_show() -> None:
    rendered = render_context_refs(
        (_session_ref(work_dir="/other/work/alpha-work", work_here=False),)
    )

    assert "**Work item:** alpha-work, in another project (`/other/work/alpha-work`)\n" in rendered
    assert (
        "1. Recorded state first: read `/other/work/alpha-work` "
        "(`AGENTS.md`, plan and status there)." in rendered
    )
    assert "meridian work show" not in rendered


def test_cross_project_local_work_preserves_consecutive_spaces_in_path() -> None:
    spaced = "/tmp/two  spaces/work/alpha-work"
    rendered = render_context_refs((_session_ref(work_dir=spaced, work_here=False),))

    assert f"**Work item:** alpha-work, in another project (`{spaced}`)\n" in rendered
    assert f"1. Recorded state first: read `{spaced}`" in rendered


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


def test_deleted_local_or_unknown_checkout_omits_work_catch_up_step() -> None:
    rendered = render_context_refs((_session_ref(work_dir=None, work_here=False),))

    assert "**Work item:** alpha-work\n" in rendered
    assert "Recorded state first" not in rendered
    assert "meridian work show" not in rendered
    assert "1. The end of the old session: `meridian session log c10 --tail 20`" in rendered


def test_remote_work_unjoined_and_joined() -> None:
    unjoined = render_context_refs(
        (_session_ref(machine="mini", work_dir="/ignored", work_here=False),)
    )
    assert "**Work item:** alpha-work, an item on mini\n" in unjoined
    assert "Recorded state first" not in unjoined
    assert "/ignored" not in unjoined

    joined = render_context_refs((_session_ref(machine="mini", work_here=True),))
    assert "**Work item:** alpha-work\n" in joined
    assert "an item on mini" not in joined
    assert "1. Recorded state first: `meridian work show alpha-work`" in joined
