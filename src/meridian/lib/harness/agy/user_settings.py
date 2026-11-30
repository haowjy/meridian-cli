"""The one rule Meridian keeps in ``agy``'s own ``settings.json``: the watcher's sandbox grant.

``read_file(<watch_root()>)`` in ``permissions.allow`` lets ``agy``'s terminal sandbox read
that directory, and nothing else of ``~/.meridian``, so the message watcher (``watch.py``)
runs inside the sandbox and the model is never asked to leave it. ``agy`` reads the file
only when it starts, so ``meridian agy`` adds the rule before it prints a launch, and the
hook adds it at every registration for the ``agy`` started by hand (from the next start).
``/config`` rewrites the file from ``agy``'s own copy, so both add it again whenever it is
missing; neither ever removes it.
"""

from __future__ import annotations

import json
from typing import cast

from meridian.lib.harness.agy.state import user_settings_path, watch_root
from meridian.lib.platform.atomic import atomic_write_text


class SettingsRefused(Exception):
    """``settings.json`` holds something Meridian won't rewrite; the file is left as it is."""


def watcher_grant() -> str:
    return f"read_file({watch_root().as_posix()})"


def ensure_watcher_grant() -> None:
    """Add the grant to ``permissions.allow`` when it is missing.

    Every other key and entry is kept, in order. A file that doesn't parse as a JSON object
    with an object ``permissions`` and a list ``allow`` (a half-written one, or one that isn't
    UTF-8, included) raises ``SettingsRefused`` and is not touched. A symlinked file is
    rewritten at its target, so the link stays.
    """

    path = user_settings_path().resolve()
    grant = watcher_grant()
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        text = "{}"
    except (OSError, UnicodeDecodeError) as exc:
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
    # agy takes no lock on this file. If agy writes it between the read above and this
    # replace, agy's change is lost; if agy writes it from an older copy after, the rule
    # is, and the next registration or launch adds it again.
    atomic_write_text(path, json.dumps(settings, indent=2, ensure_ascii=False) + "\n")


__all__ = ["SettingsRefused", "ensure_watcher_grant", "watcher_grant"]
