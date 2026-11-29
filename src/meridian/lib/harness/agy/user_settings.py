"""The one rule Meridian keeps in ``agy``'s own ``settings.json``: the watcher's sandbox grant.

``write_file(<agy_root()>)`` in ``permissions.allow`` mounts that directory, and only it,
read-write into ``agy``'s terminal sandbox, so the message watcher (``watch.py``) runs
inside the sandbox and the model is never asked to leave it. ``agy`` reads the file once,
at start, so a rule added during a session applies from the next ``agy`` start. ``/config``
rewrites the file from ``agy``'s own copy, so the hook adds the rule again whenever it is
missing, and never removes it.
"""

from __future__ import annotations

import json
from typing import cast

from meridian.lib.harness.agy.state import agy_root, user_settings_path
from meridian.lib.platform.atomic import atomic_write_text


class SettingsRefused(Exception):
    """``settings.json`` holds something Meridian won't rewrite; the file is left as it is."""


def watcher_grant() -> str:
    return f"write_file({agy_root().as_posix()})"


def ensure_watcher_grant() -> None:
    """Add the grant to ``permissions.allow`` when it is missing.

    Every other key and entry is kept, in order. A file that doesn't parse as a JSON object
    with an object ``permissions`` and a list ``allow`` (a half-written one included) raises
    ``SettingsRefused`` and is not touched.
    """

    path = user_settings_path()
    grant = watcher_grant()
    try:
        text = path.read_text()
    except FileNotFoundError:
        text = "{}"
    except OSError as exc:
        raise SettingsRefused(f"cannot read {path}: {exc}") from exc
    try:
        doc: object = json.loads(text)
    except ValueError as exc:
        raise SettingsRefused(f"{path} is not valid JSON: {exc}") from exc
    if not isinstance(doc, dict):
        raise SettingsRefused(f"{path} is not a JSON object")
    settings = cast("dict[str, object]", doc)
    permissions = settings.setdefault("permissions", {})
    if not isinstance(permissions, dict):
        raise SettingsRefused(f"{path}: permissions is not an object")
    allow = cast("dict[str, object]", permissions).setdefault("allow", [])
    if not isinstance(allow, list):
        raise SettingsRefused(f"{path}: permissions.allow is not a list")
    if grant in cast("list[object]", allow):
        return
    cast("list[object]", allow).append(grant)
    path.parent.mkdir(parents=True, exist_ok=True)
    atomic_write_text(path, json.dumps(settings, indent=2, ensure_ascii=False) + "\n")


__all__ = ["SettingsRefused", "ensure_watcher_grant", "watcher_grant"]
