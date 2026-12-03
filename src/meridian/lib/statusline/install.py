"""Install or restore statuslines in the user's harness config."""

from __future__ import annotations

import json
from collections.abc import Sequence
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Literal, cast

from meridian.lib.harness.statusline import PI_EXTENSION, PI_MANAGED_HEADER, statusline_targets
from meridian.lib.harness.user_settings import (
    JsonValue,
    read_object_entry,
    remove_object_entry,
    set_object_entry,
    user_settings_transaction,
)
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text
from meridian.lib.statusline.fast_config import statusline_user_home

_HARNESSES = ("claude", "agy", "pi", "opencode", "codex")
_STATUS_LINE = ("statusLine",)

type _State = Literal["installed", "custom", "not_installed", "unsupported"]


@dataclass(frozen=True)
class HarnessStatuslineStatus:
    harness: str
    supported: bool
    state: _State
    settings_path: Path | None
    current_command: str | None
    has_backup: bool
    detail: str


def _command(harness: str) -> str:
    return f"meridian statusline render --harness {harness}"


def _current_command(value: JsonValue) -> str | None:
    if isinstance(value, dict):
        command = cast("dict[str, object]", value).get("command")
        if isinstance(command, str):
            return command
    return None


def _unsupported(harness: str) -> HarnessStatuslineStatus:
    return HarnessStatuslineStatus(
        harness, False, "unsupported", None, None, False, "No bundled statusline for this harness."
    )


def _pi_state(path: Path) -> _State:
    try:
        with path.open(encoding="utf-8") as handle:
            first_line = handle.readline().rstrip("\r\n")
    except FileNotFoundError:
        # A dangling link still belongs to the user.
        return "custom" if path.is_symlink() else "not_installed"
    return "installed" if first_line == PI_MANAGED_HEADER else "custom"


def _json_status(
    harness: str,
    path: Path,
    backup: Path,
    current: tuple[bool, JsonValue],
) -> HarnessStatuslineStatus:
    present, value = current
    command = _current_command(value)
    state: _State
    if command == _command(harness):
        state, detail = "installed", "Meridian's statusline command is installed."
    elif present:
        state, detail = "custom", "The harness has a custom statusLine entry."
    else:
        state, detail = "not_installed", "No statusLine entry."
    return HarnessStatuslineStatus(harness, True, state, path, command, backup.is_file(), detail)


def _pi_status(path: Path, state: _State) -> HarnessStatuslineStatus:
    details = {
        "installed": "Meridian's Pi extension is installed.",
        "custom": "A file with the extension's name already exists. It was left unchanged.",
        "not_installed": "Meridian's Pi extension is not installed.",
    }
    return HarnessStatuslineStatus("pi", True, state, path, None, False, details[state])


def _backup_path(home: Path, harness: str) -> Path:
    return home / "statusline" / "backups" / f"{harness}.json"


def _read_backup(path: Path) -> tuple[bool, JsonValue] | None:
    try:
        data: object = json.loads(path.read_bytes())
    except FileNotFoundError:
        return None
    except (ValueError, RecursionError) as error:
        raise ValueError(f"Cannot read statusline backup {path}: {error}") from error
    if isinstance(data, dict):
        backup = cast("dict[str, object]", data)
        version, had_entry = backup.get("v"), backup.get("had_entry")
        if (
            type(version) is int
            and version == 1
            and isinstance(had_entry, bool)
            and "previous" in backup
        ):
            return had_entry, backup["previous"]
    raise ValueError(f"Invalid statusline backup: {path}.")


def get_statusline_statuses(
    *, user_home: Path | None = None
) -> tuple[HarnessStatuslineStatus, ...]:
    home = user_home or statusline_user_home()
    targets = statusline_targets()
    statuses: list[HarnessStatuslineStatus] = []
    for harness in _HARNESSES:
        if harness not in targets:
            statuses.append(_unsupported(harness))
            continue
        path, _ = targets[harness]
        backup = _backup_path(home, harness)
        try:
            status = (
                _pi_status(path, _pi_state(path))
                if harness == "pi"
                else _json_status(harness, path, backup, read_object_entry(path, _STATUS_LINE))
            )
        except (OSError, ValueError) as error:
            status = HarnessStatuslineStatus(
                harness,
                True,
                "custom",
                path,
                None,
                backup.is_file(),
                f"Cannot read {path}: {error}",
            )
        statuses.append(status)
    return tuple(statuses)


def _change_json(
    harness: str, path: Path, backup: Path, *, install: bool
) -> HarnessStatuslineStatus:
    current = read_object_entry(path, _STATUS_LINE)
    status = _json_status(harness, path, backup, current)
    if install:
        if status.state == "installed":
            return replace(status, detail="Meridian's statusline command was already installed.")
        had_entry, previous = current
        # The backup must commit before the user's setting can be overwritten.
        atomic_write_text(
            backup,
            json.dumps({"v": 1, "had_entry": had_entry, "previous": previous}) + "\n",
            permissions=PRIVATE_FILE_MODE,
        )
        value = {"type": "command", "command": _command(harness)}
        set_object_entry(path, _STATUS_LINE, value)
        return _json_status(harness, path, backup, (True, value))

    saved = _read_backup(backup)
    if saved is None and status.state != "installed":
        return status

    restore, previous = saved if saved is not None else (False, None)
    if restore:
        if status.state == "installed" or current != saved:
            set_object_entry(path, _STATUS_LINE, previous)
    else:
        remove_object_entry(path, _STATUS_LINE)
    backup.unlink(missing_ok=True)
    return replace(
        _json_status(harness, path, backup, (restore, previous)),
        detail="Restored the previous statusLine." if restore else "Removed Meridian's statusLine.",
    )


def _change_pi(path: Path, *, install: bool) -> HarnessStatuslineStatus:
    state = _pi_state(path)
    if install and state == "not_installed":
        atomic_write_text(path, PI_EXTENSION)
        state = "installed"
    elif not install and state == "installed":
        path.unlink()
        state = "not_installed"
    return _pi_status(path, state)


def _change_statuslines(
    harnesses: Sequence[str] | None, user_home: Path | None, *, install: bool
) -> tuple[HarnessStatuslineStatus, ...]:
    home = user_home or statusline_user_home()
    targets = statusline_targets()
    if harnesses is None:
        harnesses = tuple(
            harness
            for harness, (_, root) in targets.items()
            if root.is_dir() or (not install and _backup_path(home, harness).is_file())
        )
    statuses: list[HarnessStatuslineStatus] = []
    for harness in dict.fromkeys(harnesses):
        if harness not in targets:
            statuses.append(_unsupported(harness))
            continue
        path, _ = targets[harness]
        with user_settings_transaction(path):
            status = (
                _change_pi(path, install=install)
                if harness == "pi"
                else _change_json(harness, path, _backup_path(home, harness), install=install)
            )
        statuses.append(status)
    return tuple(statuses)


def install_statuslines(
    harnesses: Sequence[str] | None = None, *, user_home: Path | None = None
) -> tuple[HarnessStatuslineStatus, ...]:
    """Install into existing harness config roots, or explicitly named harnesses."""

    return _change_statuslines(harnesses, user_home, install=True)


def uninstall_statuslines(
    harnesses: Sequence[str] | None = None, *, user_home: Path | None = None
) -> tuple[HarnessStatuslineStatus, ...]:
    """Restore saved settings or remove a managed statusline with no backup."""

    return _change_statuslines(harnesses, user_home, install=False)
