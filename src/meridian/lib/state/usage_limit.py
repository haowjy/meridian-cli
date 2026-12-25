"""The account limit that failed a launch, kept in ``launches/<n>/usage-limit.json``.

It has its own file because an older build quarantines a ``state.json`` whose ``terminal``
holds a field it does not know, and older builds keep running through an upgrade.
"""

from __future__ import annotations

import re
from datetime import datetime
from typing import Literal

from pydantic import AwareDatetime, BaseModel, ConfigDict, computed_field, field_validator

from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text
from meridian.lib.state.paths import LaunchPaths

LimitKind = Literal["quota", "credit", "rate_limit"]

_EMAIL = re.compile(r"[^\s/@]+@[^\s/@]+\.[^\s/@]+")


class UsageLimit(BaseModel):
    """What the harness said ran out. ``account`` and ``resets_at`` are absent when unknown.

    For the reader only. The user may reset a quota or switch accounts at any moment, so
    nothing may read this to delay or refuse a launch.
    """

    model_config = ConfigDict(frozen=True)

    kind: LimitKind
    reported_by: str
    """The CLI's name, as in "Codex says it resets at"."""
    account: str | None = None
    """The provider, key variable or login directory charged; never an email address."""
    resets_at: AwareDatetime | None = None

    @field_validator("account")
    @classmethod
    def _mask_email(cls, value: str | None) -> str | None:
        return _EMAIL.sub("[email]", value) if value else None

    @computed_field
    @property
    def message(self) -> str:
        """The line a parent reads. Pi's watcher prints it from the file."""
        what = "short-term rate limit" if self.kind == "rate_limit" else f"out of {self.kind}"
        text = f"{what} on {self.account}" if self.account else what
        if self.kind == "rate_limit":
            text += " (not used-up quota)"
        if self.resets_at is None:
            return text
        return f"{text}; {self.reported_by} says it resets at {_local(self.resets_at)}"


def _local(moment: datetime) -> str:
    return moment.astimezone().strftime("%Y-%m-%d %H:%M %Z")


class _UsageLimitFile(BaseModel):
    v: Literal[1]
    limit: UsageLimit


def write_usage_limit(launch: LaunchPaths, limit: UsageLimit) -> None:
    atomic_write_text(
        launch.usage_limit,
        _UsageLimitFile(v=1, limit=limit).model_dump_json(exclude_none=True) + "\n",
        permissions=PRIVATE_FILE_MODE,
    )


def read_usage_limit(launch: LaunchPaths) -> UsageLimit | None:
    try:
        return _UsageLimitFile.model_validate_json(
            launch.usage_limit.read_text(encoding="utf-8")
        ).limit
    except (OSError, ValueError):
        return None
