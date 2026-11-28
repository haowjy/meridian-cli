"""The ``PATH`` a person's shell gives ``meridian`` on this machine, for commands other
machines send here.

``ssh`` runs a command with the system's ``PATH``: a harness that a login shell adds to
``PATH`` (often below ``~/.bashrc``'s non-interactive return) isn't on it. So the ``PATH`` of
a command a person typed is recorded, and ``machine run`` gives it to the command it starts.
Only ``PATH``: no other variable is recorded.
"""

from __future__ import annotations

from pathlib import Path

from meridian.lib.machines.home_write import best_effort
from meridian.lib.platform.atomic import atomic_write_text
from meridian.lib.state.user_paths import get_user_home


def _path_file() -> Path:
    return get_user_home() / "machine" / "path"


def recorded_path() -> str | None:
    """The recorded ``PATH``, ``None`` when there is none or it can't be used: it is read into
    every command another machine sends, so anything but one line of absolute directories is
    no record."""

    try:
        value = _path_file().read_text(encoding="utf-8").strip()
    except (OSError, UnicodeDecodeError):
        return None
    entries = value.split(":")
    if not value or not value.isprintable() or not all(entry.startswith("/") for entry in entries):
        return None
    return value


def record_path(value: str) -> None:
    """Record *value*, the ``PATH`` of a command a person typed, when it changed. A relative
    entry is left out: it means nothing where ``machine run`` starts. Never fails the command:
    a failure is one warning."""

    if not value.isprintable():
        return
    kept = ":".join(entry for entry in value.split(":") if entry.startswith("/"))
    if not kept or kept == recorded_path():
        return
    best_effort(
        "record this shell's PATH for commands from other machines",
        lambda: atomic_write_text(_path_file(), kept + "\n", durable=False),
    )


__all__ = ["record_path", "recorded_path"]
