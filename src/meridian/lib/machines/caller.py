"""Who is calling, for a command that `machine run` started on behalf of another machine.

``_MERIDIAN_MACHINE_CALL`` holds the request's ``caller`` block as JSON. Its presence is the
whole of "this command arrived from another machine": it is where the message frame gets its
sender, and it is what gives the command no current project. Import-cheap: startup reads it.
"""

from __future__ import annotations

import json
import os
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Final, cast, get_args

from meridian.lib.core.refs import (
    is_chat_id,
    is_machine_id,
    is_machine_name,
    is_project_id_form,
    is_spawn_id,
    project_is_named,
)
from meridian.lib.utils.json_shapes import json_object
from meridian.plugin_api.types import SpawnKind

MACHINE_CALL_ENV: Final = "_MERIDIAN_MACHINE_CALL"


@dataclass(frozen=True)
class MachineCaller:
    """The calling machine and, when a session placed the call, that session."""

    machine: str
    machine_id: str
    spawn_id: str | None = None
    reply_id: str | None = None
    claimed: bool = False
    can_reply: bool = False
    project_root: str | None = None
    project_id: str | None = None
    kind: SpawnKind | None = None
    """The session's kind (``primary``, ``child``, ``streaming``) from its record there;
    ``None`` for a session with no record, which is not a primary."""
    request_version: int = 2
    """The request's ``v``, which ``machine run`` adds: a version-1 request carries no kind
    and no limits, and keeps the trust it had (``InboxCaller.may_change``)."""


def _text(fields: Mapping[str, object], key: str) -> str | None:
    value = fields.get(key)
    return value if isinstance(value, str) and value else None


def _session_id(value: object, *, chat: bool = False) -> str | None:
    """A spawn ID, or with *chat* a chat ID too; ``None`` when the field is absent. The request
    comes from the far side of a trust boundary and these go into a prompt and an argv."""

    if value is None:
        return None
    if isinstance(value, str) and (is_spawn_id(value) or (chat and is_chat_id(value))):
        return value
    raise ValueError("not a session ID")


def _path(value: str | None) -> str | None:
    return value if value is not None and value.isprintable() and value.startswith("/") else None


def _project_id(value: object) -> str | None:
    """A committed project ID, ``None`` when the field is absent. A session's project is what
    limits the inbox messages it sees."""

    if value is None:
        return None
    if isinstance(value, str) and is_project_id_form(value):
        return value
    raise ValueError("not a project ID")


def parse_machine_caller(raw: object) -> MachineCaller | None:
    """The caller block of a request, ``None`` when it is absent, has no usable machine, or
    names a session or its project by something that is not an ID. Dropping a session ID
    instead would turn a session into a terminal of its machine, and dropping its project
    into a session with none: each may do or see more. A terminal's block has neither session
    ID, so a ``reply_id`` with no ``spawn_id`` is no terminal either."""

    fields = json_object(raw)
    if fields is None:
        return None
    machine, machine_id = _text(fields, "machine"), _text(fields, "machine_id")
    if (
        machine is None
        or machine_id is None
        or not is_machine_name(machine)
        or not is_machine_id(machine_id)
    ):
        return None
    try:
        spawn_id = _session_id(fields.get("spawn_id"))
        reply_id = _session_id(fields.get("reply_id"), chat=True)
        project_id = _project_id(fields.get("project_id"))
    except ValueError:
        return None
    if reply_id is not None and spawn_id is None:
        return None
    kind, version = fields.get("kind"), fields.get("v", 2)
    if kind is not None and kind not in get_args(SpawnKind):
        return None
    if isinstance(version, bool) or version not in (1, 2):
        return None
    return MachineCaller(
        machine=machine,
        machine_id=machine_id,
        spawn_id=spawn_id,
        reply_id=reply_id,
        claimed=fields.get("claimed") is True,
        can_reply=fields.get("can_reply") is True,
        project_root=_path(_text(fields, "project_root")),
        project_id=project_id,
        kind=cast("SpawnKind | None", kind),
        request_version=1 if version == 1 else 2,
    )


def is_machine_call(environ: Mapping[str, str] | None = None) -> bool:
    return bool((os.environ if environ is None else environ).get(MACHINE_CALL_ENV))


def machine_call_caller(environ: Mapping[str, str] | None = None) -> MachineCaller | None:
    raw = (os.environ if environ is None else environ).get(MACHINE_CALL_ENV)
    if not raw:
        return None
    try:
        return parse_machine_caller(json.loads(raw))
    except ValueError:
        return None


def on_this_machine() -> str:
    """`` on <this machine>`` for a command another machine asked for, else empty: a path in
    it was typed there and names a path here, and a "not found" must say where it looked."""

    if not is_machine_call():
        return ""
    from meridian.lib.state.machine_identity import machine_identity_or_none

    here = machine_identity_or_none()
    return f" on {here.name}" if here is not None else " on the machine you called"


def is_machine_call_without_project() -> bool:
    """A command another machine asked for, with no ``-C``: it has no current project.

    ``ssh`` starts the command in the home directory, whose project is never what the caller
    meant. Readers of the runtime root answer "none", which ``ops/locate.py`` already treats
    as a project with no state: a claimed ID resolves by its claim, anything else needs ``-C``.
    """

    return is_machine_call() and not project_is_named()


def project_needed_text(what: str) -> str:
    """Why *what*, in a command another machine asked for, can't run without ``-C``."""

    return (
        f"{what} has no current project on the machine you called: "
        "add `-C <a path on that machine>`"
    )


def require_project_or_global(what: str) -> None:
    """Stop a command that would list "the current project" when another machine called it."""

    if is_machine_call_without_project():
        raise ValueError(
            f"{what} has no current project on the machine you called: add `--global`, or "
            "`-C <a path on that machine>`"
        )


def require_own_session(what: str) -> None:
    if is_machine_call():
        raise ValueError(
            f"{what} needs a session of its own, and a call to another machine has none: name "
            "the spawn"
        )


__all__ = [
    "MACHINE_CALL_ENV",
    "MachineCaller",
    "is_machine_call",
    "is_machine_call_without_project",
    "machine_call_caller",
    "on_this_machine",
    "parse_machine_caller",
    "project_needed_text",
    "require_own_session",
    "require_project_or_global",
]
