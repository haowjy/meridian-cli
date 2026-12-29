"""``init --link``: which values are link names, and which one is the project path."""

from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

from meridian.lib.core.types import HarnessId

if TYPE_CHECKING:
    from cyclopts import Token

_KNOWN_LINK_NAMES = frozenset({*(harness.value for harness in HarnessId), "grok", "agents"})


def _is_path_like_target(value: str) -> bool:
    name = value.rstrip("/")
    if name.startswith(".") and "/" not in name and name not in {".", ".."}:
        return False  # `.claude/`, as a shell completes it
    return "/" in value or value in {".", ".."} or value.startswith("~")


@dataclass(frozen=True)
class LinkValues:
    """What ``init`` got from every ``--link``, in order."""

    values: tuple[str, ...]
    # The last value followed another one of the same ``--link``, so it may be the path.
    last_is_extra: bool

    @classmethod
    def from_tokens(cls, tokens: Sequence[Token]) -> LinkValues:
        # Cyclopts numbers a flag's values from 0 at each use of the flag.
        return cls(tuple(token.value for token in tokens), tokens[-1].index > 0)


def split_init_link_and_path(
    path: str | None,
    link: LinkValues | None,
) -> tuple[str | None, list[str]]:
    """The project path and the link names, giving back a path ``--link`` swallowed.

    Scripts pass ``meridian init --link .claude ./repo`` or ``--link .claude repo``, and a
    ``--link`` takes every value after it. So when no ``path`` came first, an extra last value
    that is path-like, or names an existing non-dotted directory that isn't a known target
    name, is the path. The value right after a ``--link`` never is, nor one with a comma.
    """
    if link is None:
        return path, []
    names = list(link.values)
    if path is None and link.last_is_extra and "," not in names[-1]:
        last = names[-1]
        if _is_path_like_target(last) or (
            bool(last.strip())
            and not last.startswith(".")
            and last.lower() not in _KNOWN_LINK_NAMES
            and Path(last).is_dir()
        ):
            return last, names[:-1]
    return path, names
