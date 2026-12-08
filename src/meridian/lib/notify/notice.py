from __future__ import annotations

import os
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path

from meridian.plugin_api.types import Notification


def actor_name(agent: str | None, harness: str | None) -> str:

    if agent and harness:
        return f"{agent} ({harness})"
    return agent or harness or "Meridian"


@dataclass(frozen=True)
class SessionLabel:
    """Who a notification is from: the primary session the human talks to.

    A spawned agent's notification names its primary (terminal, agent, harness,
    work) and records itself in the ``child_*`` fields. ``terminal_name`` is the
    tmux session name or the herdr terminal name, and ``terminal_kind`` says which.
    """

    terminal_kind: str | None = None
    terminal_name: str | None = None
    # Deprecated: the tmux session alone, for plugins that read it; remove it with the
    # next minor release.
    tmux_session: str | None = None
    project: str | None = None
    work_id: str | None = None
    agent: str | None = None
    harness: str | None = None
    child_spawn_id: str | None = None
    child_agent: str | None = None
    child_harness: str | None = None

    @property
    def sender(self) -> str:

        actor = actor_name(self.agent, self.harness)
        return f"{self.terminal_name}: {actor}" if self.terminal_name else actor

    @property
    def headline(self) -> str:

        if self.work_id:
            line = f'{self.sender} on work: "{self.work_id}"'
        elif self.project:
            line = f'{self.sender} in project: "{self.project}"'
        else:
            line = self.sender
        if self.child_spawn_id:
            child = actor_name(self.child_agent, self.child_harness)
            return f"{line}, from child {self.child_spawn_id} {child}"
        return line

    def __str__(self) -> str:
        return self.headline

    def to_dict(self) -> dict[str, str | None]:
        return {
            "terminal_kind": self.terminal_kind,
            "terminal_name": self.terminal_name,
            "tmux_session": self.tmux_session,
            "project": self.project,
            "work_id": self.work_id,
            "agent": self.agent,
            "harness": self.harness,
            "child_spawn_id": self.child_spawn_id,
            "child_agent": self.child_agent,
            "child_harness": self.child_harness,
            "sender": self.sender,
            "headline": self.headline,
        }


def manual_notification(
    title: str,
    body: str | None,
    label: SessionLabel,
    *,
    priority: int = 3,
    email: bool = True,
    attachments: Sequence[Path] = (),
) -> Notification:
    """Build a `meridian notify` message with its source visible in the title.

    Every attachment must be a readable file now, before any route runs.
    """

    files = tuple(dict.fromkeys(path.expanduser().resolve() for path in attachments))
    for path in files:
        if not path.is_file() or not os.access(path, os.R_OK):
            raise ValueError(f"attachment is not a readable file: {path}")

    title_lines = title.splitlines()
    title_index = next(
        (index for index, line in enumerate(title_lines) if line.strip()),
        None,
    )
    if title_index is None:
        notification_title = title.strip()
        title_detail = ""
    else:
        notification_title = title_lines[title_index].strip()
        title_detail = "\n".join(title_lines[title_index + 1 :]).strip()
    if not notification_title:
        raise ValueError("title must not be empty")

    lines = [title_detail, body.strip() if body else "", label.headline]
    return Notification(
        title=f"{label.sender} {notification_title}",
        body="\n".join(line for line in lines if line),
        priority=priority,
        email=email,
        label=label.to_dict(),
        attachments=tuple(path.as_posix() for path in files),
    )


__all__ = ["SessionLabel", "actor_name", "manual_notification"]
