"""Persist the user's ordered statusline segments without rewriting their other settings."""

from collections.abc import MutableMapping, Sequence
from pathlib import Path
from typing import cast

import tomlkit

from meridian.lib.platform.atomic import atomic_write_text
from meridian.lib.platform.locking import lock_file
from meridian.lib.state.user_paths import get_user_home
from meridian.lib.statusline.fast_config import validate_segments


def save_statusline_segments(segments: Sequence[str], *, user_home: Path | None = None) -> Path:
    selected = list(validate_segments(segments))
    home = user_home or get_user_home()
    with lock_file(home / "locks" / "user-config.lock"):
        target = (home / "config.toml").resolve()
        try:
            with target.open(encoding="utf-8", newline="") as handle:
                original = handle.read()
        except FileNotFoundError:
            original = ""
        document = tomlkit.parse(original)
        root = cast("MutableMapping[str, object]", document)
        section = root.get("statusline")
        if section is None:
            section = tomlkit.table()
            root["statusline"] = section
        if not isinstance(section, MutableMapping):
            raise ValueError(f"Cannot edit [statusline] in {target}: expected a TOML table.")
        table = cast("MutableMapping[str, object]", section)
        if isinstance(table.get("segments"), MutableMapping):
            raise ValueError(f"Cannot set statusline.segments in {target}: it is a TOML table.")
        table["segments"] = selected
        updated = document.as_string()
        if updated != original:
            atomic_write_text(target, updated)
    return home / "config.toml"
