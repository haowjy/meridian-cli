"""Validate manual notifications before sending to a route."""

from pathlib import Path

import pytest

from meridian.lib.notify import SessionLabel, manual_notification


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
