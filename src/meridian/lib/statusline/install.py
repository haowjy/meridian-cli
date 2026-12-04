"""Install or restore statuslines in the user's harness config."""

from __future__ import annotations

import hashlib
import json
import os
import shutil
from collections.abc import Sequence
from dataclasses import dataclass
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
from meridian.lib.state.user_paths import get_user_home

_STATUS_LINE = ("statusLine",)

type _State = Literal["installed", "custom", "not_installed", "unsupported"]


@dataclass(frozen=True)
class HarnessStatuslineStatus:
    harness: str
    supported: bool
    state: _State
    settings_path: Path | None
    has_backup: bool
    detail: str


type _Outcome = Literal[
    "installed", "already_installed", "not_installed", "skipped", "restored", "removed", "error"
]


@dataclass(frozen=True)
class StatuslineChange:
    harness: str
    outcome: _Outcome
    settings_path: Path | None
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
        harness, False, "unsupported", None, False, "No bundled statusline for this harness."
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
    has_backup: bool,
    current: tuple[bool, JsonValue],
) -> HarnessStatuslineStatus:
    present, value = current
    state: _State
    if _current_command(value) == _command(harness):
        state, detail = "installed", "Meridian's statusline command is installed."
    elif present:
        state, detail = "custom", "The harness has a custom statusLine entry."
    else:
        state, detail = "not_installed", "No statusLine entry."
    return HarnessStatuslineStatus(harness, True, state, path, has_backup, detail)


def _pi_status(path: Path, state: _State) -> HarnessStatuslineStatus:
    details = {
        "installed": "Meridian's Pi extension is installed.",
        "custom": "A file with the extension's name already exists. It was left unchanged.",
        "not_installed": "Meridian's Pi extension is not installed.",
    }
    return HarnessStatuslineStatus("pi", True, state, path, False, details[state])


def _backup_path(home: Path, target: Path) -> Path:
    digest = hashlib.sha256(os.fsencode(target)).hexdigest()
    return home / "statusline" / "backups" / f"{digest}.json"


def _read_backup(path: Path, target: Path) -> tuple[bool, JsonValue] | None:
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
            and backup.get("settings_path") == target.as_posix()
            and isinstance(had_entry, bool)
            and "previous" in backup
        ):
            return had_entry, backup["previous"]
    raise ValueError(f"Invalid statusline backup: {path}.")


def get_statusline_statuses(
    *, user_home: Path | None = None
) -> tuple[HarnessStatuslineStatus, ...]:
    home = user_home or get_user_home()
    targets = statusline_targets()
    statuses: list[HarnessStatuslineStatus] = []
    for harness, (path, _) in targets.items():
        has_backup = False
        try:
            if harness == "pi":
                status = _pi_status(path, _pi_state(path))
            else:
                target = path.resolve()
                has_backup = _backup_path(home, target).is_file()
                status = _json_status(
                    harness, path, has_backup, read_object_entry(target, _STATUS_LINE)
                )
        except (OSError, ValueError) as error:
            status = HarnessStatuslineStatus(
                harness,
                True,
                "custom",
                path,
                has_backup,
                f"Cannot read {path}: {error}",
            )
        statuses.append(status)
    return (*statuses, _unsupported("opencode"), _unsupported("codex"))


def _change_json(harness: str, path: Path, backup: Path, *, install: bool) -> tuple[_Outcome, str]:
    had_entry, previous = read_object_entry(path, _STATUS_LINE)
    managed = _current_command(previous) == _command(harness)
    if install:
        if managed:
            return "already_installed", "Meridian's statusline command is already installed."
        # The backup must commit before the user's setting can be overwritten.
        atomic_write_text(
            backup,
            json.dumps(
                {
                    "v": 1,
                    "settings_path": path.as_posix(),
                    "had_entry": had_entry,
                    "previous": previous,
                }
            )
            + "\n",
            permissions=PRIVATE_FILE_MODE,
        )
        set_object_entry(path, _STATUS_LINE, {"type": "command", "command": _command(harness)})
        return "installed", "Saved the previous setting and installed Meridian's statusline."

    if not managed:
        try:
            backup.unlink()
        except FileNotFoundError:
            cleared = ""
        else:
            cleared = " Cleared the stale backup."
        if had_entry:
            return "skipped", "Custom statusLine; left unchanged." + cleared
        return "not_installed", "No Meridian statusline to uninstall." + cleared

    saved = _read_backup(backup, path)
    restore, previous = saved if saved is not None else (False, None)
    if restore:
        set_object_entry(path, _STATUS_LINE, previous)
    else:
        remove_object_entry(path, _STATUS_LINE)
    backup.unlink(missing_ok=True)
    if restore:
        return "restored", "Restored the previous statusLine."
    return "removed", "Removed Meridian's statusLine."


def _change_pi(path: Path, *, install: bool) -> tuple[_Outcome, str]:
    state = _pi_state(path)
    if install and state == "not_installed":
        atomic_write_text(path, PI_EXTENSION)
        return "installed", "Installed Meridian's Pi extension."
    if state == "installed":
        if install:
            return "already_installed", "Meridian's Pi extension is already installed."
        path.unlink()
        return "removed", "Removed Meridian's Pi extension."
    if state == "custom":
        return "skipped", "A file with the extension's name already exists. It was left unchanged."
    return "not_installed", "No Meridian extension to uninstall."


def _change_statuslines(
    harnesses: Sequence[str] | None, user_home: Path | None, *, install: bool
) -> tuple[StatuslineChange, ...]:
    home = user_home or get_user_home()
    targets = statusline_targets()
    changes: list[StatuslineChange] = []
    for harness in targets if harnesses is None else dict.fromkeys(harnesses):
        if harness not in targets:
            changes.append(StatuslineChange(harness, "skipped", None, "Unsupported harness."))
            continue
        path, root = targets[harness]
        try:
            target = path.resolve() if harness != "pi" else path
            backup = _backup_path(home, target) if harness != "pi" else None
            detected = (
                harnesses is not None
                or root.is_dir()
                or (
                    shutil.which(harness) is not None
                    if install
                    else backup is not None and backup.is_file()
                )
            )
            if detected:
                with user_settings_transaction(target):
                    outcome, detail = (
                        _change_json(harness, target, backup, install=install)
                        if backup is not None
                        else _change_pi(target, install=install)
                    )
            elif install:
                outcome, detail = "skipped", "Harness not detected."
            else:
                outcome, detail = "not_installed", "No harness settings or statusline backup."
        except (OSError, ValueError) as error:
            outcome, detail = "error", str(error)
        changes.append(StatuslineChange(harness, outcome, path, detail))
    return tuple(changes)


def install_statuslines(
    harnesses: Sequence[str] | None = None, *, user_home: Path | None = None
) -> tuple[StatuslineChange, ...]:
    """Install for detected harnesses, or explicitly named harnesses."""

    return _change_statuslines(harnesses, user_home, install=True)


def uninstall_statuslines(
    harnesses: Sequence[str] | None = None, *, user_home: Path | None = None
) -> tuple[StatuslineChange, ...]:
    """Restore saved settings or remove a managed statusline with no backup."""

    return _change_statuslines(harnesses, user_home, install=False)
