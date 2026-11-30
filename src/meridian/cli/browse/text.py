"""Display-width helpers shared by the browse renderers."""

from __future__ import annotations

from prompt_toolkit.utils import get_cwidth

from meridian.lib.core.formatting import clip


def cell(value: str, width: int, *, right: bool = False) -> str:
    clipped = clip(value, width)
    pad = " " * max(0, width - get_cwidth(clipped))
    return pad + clipped if right else clipped + pad
