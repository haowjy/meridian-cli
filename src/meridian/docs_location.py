"""Where the user docs are, and how a message points at one of their sections.

The wheel carries `docs/` as `meridian/docs/` (`pyproject.toml` lists what it leaves out); a
source checkout reads the repo's own `docs/`. A pointer names a file plus a heading, because a
`#anchor` is not a path a file tool can open. `meridian.dev.lints` checks every literal
`doc_ref` call and the `-h` page map against the headings in `docs/`.
"""

from __future__ import annotations

from functools import lru_cache
from pathlib import Path

_MARKER_PAGE = "getting-started.md"


@lru_cache(maxsize=1)
def docs_dir() -> Path | None:
    """The docs folder of the installed package, else of the source checkout."""

    package = Path(__file__).resolve().parent
    for candidate in (package / "docs", package.parents[1] / "docs"):
        if (candidate / _MARKER_PAGE).is_file():
            return candidate
    return None


def doc_ref(page: str, section: str | None = None) -> str:
    """Where to read ``page``: the installed path, else its repo-relative path, then the heading."""

    root = docs_dir()
    path = f"{root}/{page}" if root is not None else f"docs/{page}"
    return path if section is None else f'{path} (section "{section}")'
