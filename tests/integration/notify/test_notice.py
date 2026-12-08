"""Validate manual notifications before sending to a route."""

from pathlib import Path

import pytest

from meridian.lib.notify import SessionLabel, manual_notification
from meridian.lib.notify.label import build_session_label


@pytest.mark.parametrize(
    ("title", "priority", "attachment", "error"),
    [
        (" ", 3, None, "title must not be empty"),
        ("Done", 6, None, "priority must be between 1 and 5"),
        ("Done", 3, "missing.txt", "attachment is not a readable file"),
    ],
)
def test_manual_notification_refuses_what_no_route_could_send(
    tmp_path: Path, title: str, priority: int, attachment: str | None, error: str
) -> None:
    attachments = (tmp_path / attachment,) if attachment else ()

    with pytest.raises(ValueError, match=error):
        manual_notification(title, None, SessionLabel(), priority=priority, attachments=attachments)


def test_session_label_resolves_agent_harness_work_and_tmux_from_launch_env() -> None:
    label = build_session_label(
        environ={
            "MERIDIAN_SESSION_AGENT": "tech-lead",
            "_MERIDIAN_HARNESS": "codex",
            "MERIDIAN_ACTIVE_WORK_ID": "idle-cache-notify",
            "MERIDIAN_PROJECT_DIR": "/repo/meridian-cli",
            "TMUX_PANE": "%3",
        },
        cwd=Path("/fallback"),
        name_mux_terminal=lambda term: (
            term.model_copy(update={"name": "main:2"})
            if term is not None and term.id == "%3"
            else term
        ),
    )

    assert label.sender == "main: tech-lead (codex)"
    assert label.headline == 'main: tech-lead (codex) on work: "idle-cache-notify"'
    assert label.to_dict()["terminal_kind"] == "tmux"
    assert label.to_dict()["terminal_name"] == "main"
    assert label.to_dict()["tmux_session"] == "main"
