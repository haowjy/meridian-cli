"""Find the session a ``<project>/<role>`` address means, on this machine and the saved ones.

The address is a search, so each name may be part of one. What keeps a loose one from reaching
the wrong session: a message goes out only when one running session matches and the address has
its project and role in full. Anything else is listed, nothing is sent, and the caller picks.
A machine that couldn't be asked is part of every answer.
"""

from __future__ import annotations

import contextvars
import threading
import time
from collections.abc import Callable, Iterable, Sequence
from datetime import UTC, datetime
from pathlib import Path
from typing import Final, NamedTuple

from pydantic import ValidationError

from meridian.lib.core.domain import ACTIVE_SPAWN_STATUSES, is_active_spawn_status
from meridian.lib.core.refs import is_chat_id, is_spawn_id
from meridian.lib.core.spawn_start import resolve_spawn_display_label
from meridian.lib.inbox.fields import shown
from meridian.lib.machines.ask import ask_machine
from meridian.lib.machines.caller import caller_path, is_machine_call
from meridian.lib.machines.resolve import MachineError, resolve_machine, this_machine
from meridian.lib.message.address import SearchAddress, name_words
from meridian.lib.message.result import Failed, Match, Receiver, Retry, Search, Unsearched
from meridian.lib.ops.spawn.display import age, primary_status
from meridian.lib.ops.spawn.models import SpawnListEntry, SpawnListInput
from meridian.lib.ops.spawn.read import spawn_list_sync
from meridian.lib.state.history_index import HistoryIndex, HistoryIndexIncomplete
from meridian.lib.state.machine_ids import claim_root
from meridian.lib.state.project_identity import ProjectNames
from meridian.lib.state.runtime_root import project_runtime_roots, runtime_root_project_id
from meridian.lib.state.saved_machines import SavedMachine, SavedMachinesError, read_saved_machines
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn_status import overlay_derived
from meridian.lib.utils.json_shapes import json_list, json_object

LOOKUP_SECONDS: Final = 6.0
"""How long the machines have to answer, together. One that is off costs this much, never SSH's
own connect timeout; one that is up answers in one to three seconds."""
MAX_LAST_HELD: Final = 5
_RUNNING: Final = ("spawn", "list", "--global", "--primary")
_LAST_HELD: Final = ("spawn", "last-held")

type _Answer = dict[str, object] | MachineError


def _fit(typed: str, names: Iterable[str | None]) -> bool | None:
    """``True`` when *typed* is one of *names* in full (case and punctuation aside), ``False``
    when each of its words is part of one, ``None`` when neither. A slash is no punctuation: it
    parts an ID, or a machine from a project, so ``demo/shop`` is not ``demo-shop`` in full."""

    wanted = name_words(typed)
    parts = [name_words(part) for part in typed.split("/")]
    partial = False
    for name in names:
        words = name_words(name or "")
        if [name_words(part) for part in (name or "").split("/")] == parts:
            return True
        partial = partial or all(any(want in word for word in words) for want in wanted)
    return False if partial else None


class Fit(NamedTuple):
    """How an address fits a session it matches: which of its names it gives in full."""

    place: bool
    role: bool


def fit_address(
    address: SearchAddress,
    *,
    machine: Sequence[str],
    project: Sequence[str | None],
    role: str | None,
) -> Fit | None:
    """How *address* fits a session, ``None`` when it doesn't. *machine* and *project* are every
    name each goes by. An ID may hold a slash, so the part before the role is read as a project
    and as ``<machine>/<project>``, and the better reading counts."""

    role_fit = _fit(address.role, (role,))
    if role_fit is None:
        return None
    readings: list[tuple[bool | None, ...]] = [(_fit(address.place, project),)]
    head, slash, rest = address.place.partition("/")
    if slash:
        readings.append((_fit(head, machine), _fit(rest, project)))
    places = [all(reading) for reading in readings if None not in reading]
    return Fit(any(places), role_fit) if places else None


def _machines(
    address: SearchAddress, machine: SavedMachine | None, *, here_only: bool
) -> tuple[bool, list[SavedMachine]]:
    """Whether to look here, and the saved machines to ask. A machine's full name in front of
    the project is as good as ``--machine``."""

    if machine is not None:
        return False, [machine]
    if here_only or is_machine_call():
        return True, []
    here = this_machine()
    head, slash, _ = address.place.partition("/")
    if slash:
        try:
            named = resolve_machine(head)
        except MachineError as exc:
            if exc.kind != "not_found":
                raise
        else:
            return (False, [named]) if isinstance(named, SavedMachine) else (True, [])
    try:
        return True, [saved for saved in read_saved_machines() if saved.id != here.id]
    except SavedMachinesError as exc:
        raise MachineError("failed", str(exc)) from exc


def _ask_each(
    machines: Sequence[SavedMachine], argv: Sequence[str]
) -> Callable[[], list[tuple[SavedMachine, _Answer]]]:
    """Start one read on every machine at once; the function returned collects the answers.

    A thread that is still waiting at the deadline is left: it only reads, and its SSH ends
    with this process."""

    answers: dict[str, _Answer] = {}

    def ask(machine: SavedMachine) -> None:
        try:
            answers[machine.id] = ask_machine(machine, argv)
        except MachineError as exc:
            answers[machine.id] = exc
        except Exception as exc:
            answers[machine.id] = MachineError("failed", str(exc) or type(exc).__name__)

    deadline = time.monotonic() + LOOKUP_SECONDS
    threads = [
        threading.Thread(target=contextvars.copy_context().run, args=(ask, machine), daemon=True)
        for machine in machines
    ]
    for thread in threads:
        thread.start()

    def collect() -> list[tuple[SavedMachine, _Answer]]:
        for thread in threads:
            thread.join(max(deadline - time.monotonic(), 0.0))
        late = f"it did not answer within {LOOKUP_SECONDS:.0f} s"
        return [
            (machine, answers.get(machine.id, MachineError("unreachable", late)))
            for machine in machines
        ]

    return collect


def _unsearched(machine: SavedMachine, error: MachineError, *, last_held: bool) -> Unsearched:
    text = " ".join(shown(" ".join(error.text.split()), limit=400).split())
    return Unsearched(machine.name, error.kind, text, last_held=last_held)


def _rows(answer: dict[str, object]) -> list[dict[str, object]]:
    """The rows of another machine's list, its text made fit to print here."""

    listed = (json_object(item) for item in json_list(answer.get("spawns")) or [])
    return [
        {
            key: shown(value, limit=300) if isinstance(value, str) else value
            for key, value in row.items()
        }
        for row in listed
        if row is not None
    ]


def _match(
    address: SearchAddress,
    fields: dict[str, object],
    *,
    machine: SavedMachine | None,
    here: str,
    now: datetime,
) -> Match | None:
    """A listed row as a match; ``None`` when it fits no part of *address*, or isn't a session."""

    try:
        entry = SpawnListEntry.model_validate({**fields, "located": fields, "primary": fields})
        state = primary_status(entry, now).words
    except (ValidationError, ValueError):
        return None
    located = entry.located
    assert located is not None
    ref = entry.chat_id or entry.spawn_id
    if not (is_chat_id(ref) or is_spawn_id(ref)) or not is_spawn_id(entry.spawn_id):
        return None
    fit = fit_address(
        address,
        machine=(machine.name, *machine.was) if machine is not None else _own_names(),
        project=(
            located.project_name,
            located.project_id,
            Path(located.project_root).name if located.project_root else None,
        ),
        role=entry.agent,
    )
    if fit is None:
        return None
    return Match(
        id=ref,
        spawn_id=entry.spawn_id,
        machine=machine.name if machine is not None else here,
        remote=machine is not None,
        project_name=located.project_name,
        project_id=located.project_id,
        agent=entry.agent or "",
        work_id=entry.work_id,
        desc=entry.desc,
        state=state,
        idle_since=entry.idle.since if entry.idle is not None else None,
        place_full=fit.place,
        full=fit.place and fit.role,
    )


def _own_names() -> tuple[str, ...]:
    here = this_machine()
    return (here.name, *here.was)


def find_sessions(
    address: SearchAddress,
    *,
    machine: SavedMachine | None,
    here_only: bool,
    sender_spawn_id: str | None,
) -> Search:
    """The running primaries *address* fits, and the last to hold the role when there are none.

    Every machine is asked even after a match here: a second one elsewhere makes the address
    ambiguous, and finding that out costs less than a message to the wrong session. The session
    that sends is left out: nobody means themselves.
    """

    look_here, others = _machines(address, machine, here_only=here_only)
    here = this_machine().name
    collect = _ask_each(others, _RUNNING)
    now = datetime.now(UTC)
    found: list[Match] = []
    itself = False
    if look_here:
        listed = spawn_list_sync(
            SpawnListInput(
                statuses=tuple(ACTIVE_SPAWN_STATUSES), primary=True, limit=None, all_projects=True
            )
        )
        for fields in _rows(listed.model_dump()):
            if (hit := _match(address, fields, machine=None, here=here, now=now)) is None:
                continue
            if hit.spawn_id == sender_spawn_id:
                itself = True
            else:
                found.append(hit)
    answered: list[SavedMachine] = []
    unsearched: list[Unsearched] = []
    for other, answer in collect():
        if isinstance(answer, MachineError):
            unsearched.append(_unsearched(other, answer, last_held=False))
            continue
        answered.append(other)
        found.extend(
            hit
            for fields in _rows(answer)
            if (hit := _match(address, fields, machine=other, here=here, now=now)) is not None
        )
    # A project named in full is the one meant, never another that has the name in its own.
    found = [hit for hit in found if hit.place_full] or found
    last_held: list[Match] = []
    if not found:
        last_held, missing = _last_held(address, answered, here=here if look_here else None)
        unsearched.extend(missing)
    return Search(
        address.text,
        # A role in full beside looser ones is a choice too: `lead` may mean any lead.
        chosen=found[0] if len(found) == 1 and found[0].full else None,
        matches=tuple(found),
        last_held=tuple(last_held),
        unsearched=tuple(unsearched),
        searched=(*((here,) if look_here else ()), *(other.name for other in answered)),
        itself=itself,
    )


def _last_held(
    address: SearchAddress, others: Sequence[SavedMachine], *, here: str | None
) -> tuple[list[Match], list[Unsearched]]:
    collect = _ask_each(others, (*_LAST_HELD, address.text))
    rows: list[tuple[SavedMachine | None, dict[str, object]]] = []
    if here is not None:
        rows.extend((None, row) for row in _rows(last_held_here(address)))
    missing: list[Unsearched] = []
    for other, answer in collect():
        if isinstance(answer, MachineError):
            missing.append(_unsearched(other, answer, last_held=True))
        else:
            rows.extend((other, row) for row in _rows(answer))
    now = datetime.now(UTC)
    held: list[tuple[str, Match]] = []
    for machine, row in rows:
        text = {key: value for key, value in row.items() if isinstance(value, str)}
        chat, spawn, ended = (text.get(key, "") for key in ("chat_id", "spawn_id", "ended_at"))
        if not is_chat_id(chat) or not is_spawn_id(spawn):
            continue
        try:
            ago = age(ended, now)
        except ValueError:
            continue
        held.append(
            (
                ended,
                Match(
                    id=chat,
                    spawn_id=spawn,
                    machine=machine.name if machine is not None else here or "",
                    remote=machine is not None,
                    project_name=text.get("project_name", ""),
                    project_id=text.get("project_id"),
                    agent=text.get("agent", ""),
                    work_id=text.get("work_id"),
                    desc=text.get("desc"),
                    state=f"ended {ago} ago ({text.get('status', 'unknown')})",
                    ended_at=ended,
                    project_root=caller_path(text.get("project_root")),
                    claimed=row.get("claimed") is True,
                    place_full=row.get("place_full") is True,
                    full=row.get("full") is True,
                ),
            )
        )
    # The project meant first, as for the running ones, then the role meant, then the newest.
    held = [item for item in held if item[1].place_full] or held
    held.sort(
        key=lambda item: (_fit(address.role, (item[1].agent,)) is True, item[0]), reverse=True
    )
    return [match for _, match in held[:MAX_LAST_HELD]], missing


def last_held_here(address: SearchAddress) -> dict[str, object]:
    """For each project and role here that *address* fits, the last primary to hold it that has
    ended. ``meridian spawn last-held`` prints this for another machine's search.

    A project is picked by its names before its history is opened: a machine has hundreds."""

    names = ProjectNames()
    machine = _own_names()
    rows: list[dict[str, object]] = []
    for root in project_runtime_roots():
        project_id = runtime_root_project_id(root)
        known = names.known(project_id or root.name)

        def fit(role: str, known: tuple[str, ...] = known) -> Fit | None:
            return fit_address(address, machine=machine, project=known, role=role)

        if fit(address.role) is None or not (root / "spawns").is_dir():
            continue
        try:
            with HistoryIndex(root).snapshot() as snap:
                newest: dict[str, SpawnRecord] = {}
                for row in overlay_derived(root, snap.spawns(kind="primary")):
                    if not row.agent or is_active_spawn_status(row.status):
                        continue
                    if fit(row.agent) is not None and (
                        row.agent not in newest or _ended(row) > _ended(newest[row.agent])
                    ):
                        newest[row.agent] = row
                chats = {
                    str(chat.chat_id): chat
                    for chat in snap.sessions(
                        chat_ids={row.entry_chat_id for row in newest.values() if row.entry_chat_id}
                    )
                }
        except (HistoryIndexIncomplete, OSError):
            continue
        for role, row in newest.items():
            how = fit(role)
            if row.continue_chat_id is None or how is None:
                continue
            chat = chats.get(row.entry_chat_id) if row.entry_chat_id else None
            rows.append(
                {
                    "chat_id": row.continue_chat_id,
                    "spawn_id": row.id,
                    "agent": role,
                    "status": row.status,
                    "ended_at": _ended(row),
                    "desc": resolve_spawn_display_label(row.goal, row.desc, row.display_label),
                    "work_id": chat.active_work_id if chat is not None else None,
                    "project_id": project_id,
                    "project_name": names.of(
                        project_id or root.name,
                        Path(row.control_root) if row.control_root else None,
                    ),
                    "project_root": row.control_root,
                    "claimed": claim_root(row.continue_chat_id) is not None,
                    "place_full": how.place,
                    "full": how.place and how.role,
                }
            )
    return {"spawns": rows}


def _ended(row: SpawnRecord) -> str:
    return (row.terminal.finished_at if row.terminal else row.started_at) or ""


def not_sent(search: Search, receiver: Receiver) -> Failed:
    """Why *search* chose nobody. Its matches are printed below the text."""

    query = f"`{search.query}`"
    if search.matches:
        count = len(search.matches)
        if any(match.full for match in search.matches):
            text = f"{count} running sessions match {query}; nothing was sent. Choose one"
        elif count == 1:
            text = (
                f"one running session matches {query}, which doesn't name it in full; "
                "nothing was sent. If it is the one you mean, send to its address"
            )
        else:
            text = (
                f"{count} running sessions match {query}, which names none of them in full; "
                "nothing was sent. Choose one"
            )
        return Failed("ambiguous", f"{text}.", receiver, search=search)
    unreached = [item for item in search.unsearched if not item.last_held]
    where = f" on {', '.join(search.searched)}" if search.searched else ""
    text = f"found no running session that matches {query}{where}; nothing was sent."
    if search.itself:
        text += " Only this session itself matches."
    if unreached and not search.searched:
        text = f"nothing was sent to {query}: no machine could be searched."
    kind = "not_found"
    if unreached:
        kind = unreached[0].kind if not search.searched and len(unreached) == 1 else "unreachable"
    retry = None
    if search.last_held:
        last = search.last_held[0]
        text += (
            f" The last to hold the role was {last.address}: start fresh from it, or have it "
            "reopened in a terminal."
        )
        retry = Retry(
            source=last.id,
            resume=last.id,
            project=last.project_root,
            primary=True,
            # Its context is re-read whole, so a fresh start comes first.
            cache_expired=True,
            claimed=(last.id,) if last.claimed else (),
            agent=last.agent,
        )
    elif search.searched:
        text += " No ended session there is known to have held the role."
    return Failed(kind, text, receiver, retry=retry, search=search)


__all__ = ["LOOKUP_SECONDS", "find_sessions", "fit_address", "last_held_here", "not_sent"]
