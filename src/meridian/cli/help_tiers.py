"""Shared CLI help-tier controls."""

from __future__ import annotations

from collections.abc import Generator
from contextlib import contextmanager

from cyclopts import Group

from meridian.cli.cyclopts_internals import replace_group_show

# Hidden from leaf help; curated group help assembles it and decides per mode
# whether to show it (agent help shows it only with `--advanced`).
ADVANCED_PARAMS = Group("Advanced", show=False)


@contextmanager
def advanced_params_revealed() -> Generator[None, None, None]:
    """Temporarily reveal the Advanced parameter group for help assembly.

    Cyclopts ``Group.show`` is read-only; assembly consults the private ``_show``
    field, so we toggle it here and restore after render.
    """

    prior_show = replace_group_show(ADVANCED_PARAMS, True)
    try:
        yield
    finally:
        replace_group_show(ADVANCED_PARAMS, prior_show)
