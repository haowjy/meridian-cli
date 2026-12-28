"""Who is calling, for a command that `machine run` started on behalf of another machine.

``_MERIDIAN_MACHINE_CALL`` holds the request's ``caller`` block as JSON. Its presence is the
whole of "this command arrived from another machine": it is where the message frame gets its
sender. Import-cheap: startup reads it.
"""

from __future__ import annotations

import json
import os
import re
import shlex
from collections.abc import Mapping
from dataclasses import dataclass, field
from enum import Enum
from pathlib import Path
from typing import Final, Literal, cast, get_args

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
CALLER_FIELDS: Final = frozenset(
    {
        "machine",
        "machine_id",
        "spawn_id",
        "reply_id",
        "claimed",
        "can_reply",
        "project_root",
        "project_id",
        "kind",
        "limits",
        "inside_call",
        "work",
        "here_project",
        "task_outside_main",
        "v",
    }
)


@dataclass(frozen=True)
class WorkEntry:
    work: str
    project: str | None
    root: str | None
    commit: str | None
    failure: str | None = None

    def to_wire(self) -> dict[str, object]:
        return {
            "work": self.work,
            "project": self.project,
            "root": self.root,
            "commit": self.commit,
            "failure": self.failure,
        }

    @classmethod
    def parse(cls, raw: object) -> WorkEntry | None:
        from meridian.lib.state.work_state import is_work_slug

        fields = json_object(raw)
        if raw is None:
            return None
        if fields is None:
            raise ValueError("not a work entry")
        work = fields.get("work")
        project = _project_id(fields.get("project"))
        root, commit, failure = (fields.get(key) for key in ("root", "commit", "failure"))
        if not isinstance(work, str) or not is_work_slug(work):
            raise ValueError("not a work slug")
        if root is not None and (
            not isinstance(root, str) or root.startswith("/") or ".." in Path(root).parts
        ):
            raise ValueError("not a clone-relative work root")
        if commit is not None and (
            not isinstance(commit, str)
            or re.fullmatch(r"(?:[0-9a-f]{40}|[0-9a-f]{64})", commit) is None
        ):
            raise ValueError("not a git commit")
        if failure is not None and not isinstance(failure, str):
            raise ValueError("not a sync failure")
        return cls(work, project, root, commit, failure)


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
    here_project: str | None = None
    task_outside_main: bool = False
    kind: SpawnKind | None = None
    """The session's kind (``primary``, ``child``, ``streaming``) from its record there;
    ``None`` for a session with no record, which is not a primary."""
    request_version: Literal[2, 3] | None = field(default=None, compare=False)
    carried_fd: int | None = None
    inside_call: bool = False
    work: WorkEntry | None = None
    limits: dict[str, str] = field(default_factory=lambda: dict[str, str]())
    # Keep received keys, their order and unrecognized values intact when handing the
    # block to the child. Parsing historically normalized only the reader's view.
    _received: dict[str, object] | None = field(default=None, repr=False, compare=False)

    def to_wire(self) -> dict[str, object]:
        """The request caller block, preserving received fields and their order."""

        if self._received is not None:
            return dict(self._received)
        fields: dict[str, object] = {"machine": self.machine, "machine_id": self.machine_id}
        if self.here_project is not None:
            fields["here_project"] = self.here_project
        if self.task_outside_main:
            fields["task_outside_main"] = True
        if self.inside_call:
            fields["inside_call"] = True
        if self.work is not None:
            fields["work"] = self.work.to_wire()
        if self.limits:
            fields["limits"] = self.limits
        if self.kind is not None:
            fields["kind"] = self.kind
        if self.spawn_id is not None:
            fields.update(
                spawn_id=self.spawn_id,
                reply_id=self.reply_id,
                claimed=self.claimed,
                can_reply=self.can_reply,
            )
        if self.project_root is not None:
            fields["project_root"] = self.project_root
        if self.project_id is not None:
            fields["project_id"] = self.project_id
        return fields

    def for_child(self, version: int, *, carried_fd: int | None = None) -> str:
        """Limits become child variables; only machine run supplies the request's version."""

        who = {
            key: value
            for key, value in self.to_wire().items()
            if key not in {"limits", "v", "carried_fd"}
        }
        if carried_fd is not None:
            who["carried_fd"] = carried_fd
        return json.dumps({**who, "v": version})


def build_machine_caller(
    *, bare: bool = False, joins_work: bool = False, explicit_work: str | None = None
) -> MachineCaller:
    """What the receiving machine needs about who is calling: the one caller block of every
    command sent to another machine. The other machine believes it.

    It carries the session's ``kind``, from its record, and as ``limits`` every variable
    ``env_registry`` marks a caller limit, which the other machine sets on the command.
    A session's record is found as the inbox finds its caller (``inbox.caller.resolve_caller``):
    in its own runtime root, else where its ID's claim points, so a session working in another
    project's directory is still itself. A session with no record is still that session,
    which can't be answered, never a terminal, which may do more. ``reply_id`` is the sender's
    current chat, else its spawn (not the environment: after a ``/clear`` the entry chat is a
    past session). The bare form carries only the machine identity for internal reads and
    machine discovery, as it did before session callers were carried.
    """

    from meridian.lib.machines.resolve import this_machine

    here = this_machine()
    if bare:
        return MachineCaller(here.name, here.id, inside_call=is_machine_call())

    from meridian.env_registry import caller_limits
    from meridian.lib.config.project_root import git_layout, has_project_marker
    from meridian.lib.launch.cwd import inheritable_task_dir, resolve_task_cwd
    from meridian.lib.message.reply import can_receive_reply
    from meridian.lib.ops.runtime import resolve_project_authority
    from meridian.lib.ops.work_attachment import resolve_active_work_id, resolve_current_work_alias
    from meridian.lib.state.caller import (
        caller_project_root,
        caller_runtime_root,
        caller_spawn_id,
        find_caller_row,
    )
    from meridian.lib.state.machine_ids import claim_root
    from meridian.lib.state.project_identity import (
        get_committed_project_id,
        nearest_ancestor_project_marker,
    )
    from meridian.lib.state.runtime_root import runtime_root_project_id

    authority = resolve_project_authority()
    typed_root = Path.cwd().resolve()
    if not has_project_marker(typed_root):
        typed_root = nearest_ancestor_project_marker(typed_root)
    here_project = get_committed_project_id(typed_root) if typed_root is not None else None
    task_outside_main = False
    if joins_work:
        task = resolve_task_cwd(
            authority.project_root,
            project_state_dir=authority.project_state_dir,
            explicit_work_id=resolve_current_work_alias(explicit_work, usage="--work <work_id>"),
            inherited_task_dir=inheritable_task_dir(authority.project_root, caller_spawn_id()),
            ambient_work_id=resolve_active_work_id(authority.project_root),
            caller_cwd=authority.execution_cwd,
        ).task_cwd
        # Only a linked worktree is refused: a folder in no project, or a subfolder of a main
        # checkout, starts in M's own checkout of that project as a local launch would.
        task_root = task if has_project_marker(task) else nearest_ancestor_project_marker(task)
        task_outside_main = task_root is not None and git_layout(task_root) == "worktree"
    # A terminal can be a shell a session started, with the same limits.
    limits = caller_limits()
    spawn_id = caller_spawn_id()
    if spawn_id is None:
        return MachineCaller(
            here.name,
            here.id,
            limits=limits,
            here_project=here_project,
            task_outside_main=task_outside_main,
        )
    own = caller_runtime_root()
    found = find_caller_row(spawn_id, own)
    root, record = found if found is not None else (own, None)
    reply_id = (record.continue_chat_id or record.id) if record is not None else str(spawn_id)

    project_root = caller_project_root()
    work = None
    if joins_work and not explicit_work and project_root is not None and root is not None:
        from meridian.lib.ops.work_join import work_entry

        slug = resolve_active_work_id(
            project_root, root, chat_id=record.continue_chat_id if record else None
        )
        if slug is not None:
            work, _ = work_entry(project_root, slug, sync=True)
    return MachineCaller(
        machine=here.name,
        machine_id=here.id,
        limits=limits,
        here_project=here_project,
        task_outside_main=task_outside_main,
        work=work,
        kind=record.kind if record is not None else None,
        spawn_id=str(spawn_id),
        reply_id=reply_id,
        claimed=claim_root(reply_id) is not None,
        can_reply=record is not None and root is not None and can_receive_reply(record, root),
        project_root=project_root.as_posix() if project_root is not None else None,
        project_id=runtime_root_project_id(root) if root is not None else None,
    )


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


def caller_path(value: str | None) -> str | None:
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
        here_project = _project_id(fields.get("here_project"))
        work = WorkEntry.parse(fields.get("work"))
    except ValueError:
        return None
    if reply_id is not None and spawn_id is None:
        return None
    if not isinstance(fields.get("inside_call", False), bool):
        return None
    kind, version = fields.get("kind"), fields.get("v", 2)
    if kind is not None and kind not in get_args(SpawnKind):
        return None
    if isinstance(version, bool) or version not in (2, 3):
        return None
    raw_limits = json_object(fields.get("limits", {}))
    limits: dict[str, str] = {}
    if raw_limits is not None:
        limits = {key: value for key, value in raw_limits.items() if isinstance(value, str)}
    if version == 3:
        if fields.keys() - (CALLER_FIELDS | {"carried_fd"}):
            return None
        if raw_limits is None or len(limits) != len(raw_limits):
            return None
        if any(
            key in fields and not isinstance(fields[key], bool)
            for key in ("claimed", "can_reply", "task_outside_main")
        ):
            return None
        if "project_root" in fields and caller_path(_text(fields, "project_root")) is None:
            return None
    carried_fd = fields.get("carried_fd")
    if carried_fd is not None and (type(carried_fd) is not int or carried_fd < 3):
        return None
    return MachineCaller(
        request_version=version,
        carried_fd=carried_fd,
        machine=machine,
        machine_id=machine_id,
        spawn_id=spawn_id,
        reply_id=reply_id,
        inside_call=fields.get("inside_call") is True,
        work=work,
        claimed=fields.get("claimed") is True,
        can_reply=fields.get("can_reply") is True,
        project_root=caller_path(_text(fields, "project_root")),
        project_id=project_id,
        here_project=here_project,
        task_outside_main=fields.get("task_outside_main") is True,
        kind=cast("SpawnKind | None", kind),
        limits=limits,
        _received=dict(fields) if version == 2 else None,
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


def machine_label() -> str:
    """This machine as text a caller reads: "this machine" here, its name in a command another
    machine asked for, whose caller would read "this machine" as its own."""

    if not is_machine_call():
        return "this machine"
    from meridian.lib.state.machine_identity import machine_identity_or_none

    here = machine_identity_or_none()
    return here.name if here is not None else "the machine you called"


def command_for_reader(
    command: str,
    *,
    project: Path | None = None,
    machine: str | None = None,
    ref: str | None = None,
) -> str:
    """*command*, a ``meridian …`` command printed for whoever reads the output to run, as they
    run it. *project* is the project it is about, when there is one. A reader here gets ``-C``
    with it unless their shell is in it (``_project_option_here``), or *ref* is a claimed
    machine-wide ID that already routes to its project. In a command another
    machine asked for, that reader is on the other machine: the command gets
    ``--machine <this machine>``, and ``-C`` with *project*: the reader may be in another
    project.

    An explicit *machine* names the machine the hint is about; when it is the reader's
    own machine, no routing option is needed.

    The options go as late as Meridian reads them, while keeping a trailing ``"..."`` or
    ``-p "..."`` placeholder at the very end so a pasted command ends where the user types.
    The command still begins with its command words, which a harness lets out of its sandbox.
    For ``mars``, whose arguments are all Mars's, options go before ``mars``."""

    # ``mars --user`` acts on the user level, never a project.
    if command.startswith("meridian mars --user "):
        project = None
    elif ref is not None and project is not None:
        from meridian.lib.state.machine_ids import claim_root

        if claim_root(ref) is not None:
            project = None

    caller = machine_call_caller()
    if machine is not None:
        if caller is not None and machine == caller.machine:
            return command
        if caller is None:
            from meridian.lib.machines.resolve import this_machine

            if machine == this_machine().name:
                return _with_options(command, _project_option_here(command, project))
    elif caller is None:
        return _with_options(command, _project_option_here(command, project))
    if machine is None:
        from meridian.lib.state.machine_identity import machine_identity_or_none

        here = machine_identity_or_none()
        machine = here.name if here is not None else "<machine>"
    options = f"--machine {machine}"
    if project is not None:
        options += f" -C {shlex.quote(project.as_posix())}"
    return _with_options(command, options)


def _project_option_here(command: str, project: Path | None) -> str:
    """``-C`` for a reader on this machine unless *command* acts on *project* from the reader's
    shell: *project* is where this command runs and the user did not name it (``-C``,
    ``--project``, a claim's re-run), which would mean the shell may be elsewhere.
    ``meridian mars`` acts on the project the shell stands in, so its hint also needs the
    working directory to be inside *project*; ``mars --user`` acts on none."""

    if project is None:
        return ""
    if not project_is_named():
        from meridian.lib.config.project_root import resolve_project_root_resolution

        current = resolve_project_root_resolution()
        follows_shell = command.startswith("meridian mars ")
        if project.expanduser().resolve() == current.project_root and (
            not follows_shell or current.execution_cwd.is_relative_to(current.project_root)
        ):
            return ""
    return f"-C {shlex.quote(project.as_posix())}"


def _with_options(command: str, options: str) -> str:
    if not options:
        return command
    words = command.removeprefix("meridian ")
    if words.startswith("mars "):
        return f"meridian {options} {words}"
    # Keep a trailing message/prompt placeholder last so a pasted command ends where the user types.
    for tail in (' -p "..."', ' "..."'):
        if command.endswith(tail):
            return f"{command.removesuffix(tail)} {options}{tail}"
    return f"{command} {options}"


def named_project() -> Path | None:
    """The project this command runs in, when the user or a claim's re-run named it (``-C``,
    ``--project``), for a hint whose code knows no project of its own. Otherwise ``None``.
    Startup can also name the project by a Target claim or the caller's project ID."""

    if not project_is_named():
        return None
    from meridian.lib.config.project_root import resolve_project_root_resolution

    return resolve_project_root_resolution().project_root


def max_depth_to_send() -> str:
    """The ``max_depth`` that binds a session here, for a command it sends to another
    machine (``env_registry`` caller limit): this project's, or a lower one its own caller
    set."""

    from meridian.lib.config.loader import load_launch_config
    from meridian.lib.core.depth import bound_max_depth

    return str(bound_max_depth(load_launch_config().max_depth))


def project_needed_text(what: str, *, instead: str | None = None) -> str:
    """Why *what*, in a command another machine asked for, can't run without a project, and
    *instead*, what else the command takes that needs none."""

    return (
        f"{what} has no current project on the machine you called: "
        "add `-C <a path on that machine>` or `--project <id>`"
        + (f", or {instead}" if instead else "")
    )


def require_own_session(what: str) -> None:
    if is_machine_call():
        raise ValueError(
            f"{what} needs a session of its own, and a call to another machine has none: name "
            "the spawn"
        )


__all__ = [
    "MACHINE_CALL_ENV",
    "Carried",
    "MachineCaller",
    "WorkEntry",
    "build_machine_caller",
    "carried_reference_files",
    "carried_texts",
    "command_for_reader",
    "is_machine_call",
    "machine_call_caller",
    "machine_label",
    "max_depth_to_send",
    "named_project",
    "parse_carried",
    "parse_machine_caller",
    "project_needed_text",
    "read_parameter_text",
    "require_own_session",
]


def parse_carried(raw: object) -> dict[str, dict[str, dict[str, str]]]:
    """Validate the wire document, including the optional context-relative reference."""
    document = json_object(raw)
    if document is None:
        raise ValueError("the request's carried texts are not an object")
    result: dict[str, dict[str, dict[str, str]]] = {}
    for param, raw_values in document.items():
        param.encode("utf-8")
        values = json_object(raw_values)
        if values is None:
            raise ValueError("carried parameter values are not an object")
        result[param] = {}
        for value, raw_entry in values.items():
            entry = json_object(raw_entry)
            if entry is None or not all(isinstance(v, str) for v in entry.values()):
                raise ValueError("a carried entry is not text")
            if entry.keys() not in (
                {"text"},
                {"none"},
                {"text", "context", "path"},
                {"none", "context", "path"},
            ):
                raise ValueError("a carried entry has unknown or missing fields")
            typed = cast("dict[str, str]", entry)
            for text in (value, *typed.values()):
                text.encode("utf-8")
            if "context" in typed:
                path = Path(typed["path"])
                if (
                    not typed["context"]
                    or path.is_absolute()
                    or ".." in path.parts
                    or "\0" in typed["path"]
                ):
                    raise ValueError("a carried context path must stay inside its context")
            result[param][value] = typed
    return result


def carried_texts() -> dict[str, dict[str, dict[str, str]]]:
    """Read afresh at offset zero: project re-entry execs this command again."""
    caller = machine_call_caller()
    if caller is None or caller.carried_fd is None:
        return {}
    fd = caller.carried_fd
    os.lseek(fd, 0, os.SEEK_SET)
    chunks: list[bytes] = []
    while chunk := os.read(fd, 65536):
        chunks.append(chunk)
    return parse_carried(json.loads(b"".join(chunks)))


class Carried(Enum):
    PROMPT = ("prompt_file", False)
    REASON = ("reason_file", False)
    REFERENCES = ("references", True)

    def __init__(self, parameter: str, reference: bool) -> None:
        self.parameter = parameter
        self.reference = reference


def read_parameter_text(parameter: Carried, value: str, *, label: str) -> str:
    if not value.strip():
        raise ValueError(f"{label} file path is empty")
    caller = machine_call_caller()
    if is_machine_call() and (caller is None or caller.request_version != 2):
        entry = carried_texts().get(parameter.parameter, {}).get(value, {})
        if "text" not in entry:
            raise ValueError(entry.get("none", f"no carried text for --{label}-file {value}"))
        text = entry["text"]
    else:
        try:
            text = Path(value).read_text(encoding="utf-8")
        except FileNotFoundError as exc:
            raise ValueError(f"{label} file not found: {value}") from exc
        except UnicodeDecodeError as exc:
            raise ValueError(f"{label} file is not valid UTF-8: {value}") from exc
    if not text:
        raise ValueError(f"{label} file is empty: {value}")
    return text


def carried_reference_files() -> dict[str, dict[str, str]]:
    caller = machine_call_caller()
    if caller is None:
        return {}
    texts = carried_texts()
    return {
        value: {**entry, "machine": caller.machine, "receiver": machine_label()}
        for parameter in Carried
        if parameter.reference
        for value, entry in texts.get(parameter.parameter, {}).items()
    }
