"""Read-only questions about a chat whose directory or store may have moved.

The launch and read paths ask them; ``meridian session relocate`` is the one thing that
acts. ``needs_relocate`` asks whether the next launch would fail because the harness's
own record points at a gone directory (a moved store is finalize's check, not this
one); ``moved_root`` asks where the chat moved from; ``relocate_hint`` turns the answer
into the line a user runs; ``refuse_if_session_directory_gone`` raises ``RelocateStop``
when a continued or forked session's harness directory or checkout is gone, which a
terminal launch turns into an offer to relocate and non-interactive paths surface as an
error with the hint.
"""

from __future__ import annotations

import shlex
from collections.abc import Sequence
from pathlib import Path

from meridian.lib.core.types import HarnessId
from meridian.lib.harness.adapter import SubprocessHarness
from meridian.lib.harness.registry import get_default_harness_registry
from meridian.lib.machines.caller import command_for_reader
from meridian.lib.ops.runtime import resolve_runtime_root_for_read
from meridian.lib.state import session_store
from meridian.lib.state.history_index import indexed_chat_generations
from meridian.lib.state.native_identity import (
    NativeKeyFields,
    NativeSessionUnavailable,
    NativeStoreMove,
)
from meridian.lib.state.paths import rebase_path, resolve_project_runtime_root
from meridian.lib.state.session_fold import PathMove, SessionRecord, SessionRelocateEvent


class RelocateStop(ValueError):
    """A continue or fork stopped before launch on a moved directory.

    ``error`` is the refusal to raise when nothing can be offered. ``refused`` says the
    chat was already relocated and its harness refused its own change.
    """

    def __init__(
        self, error: ValueError, *, chat_id: str, project_root: Path, refused: bool
    ) -> None:
        super().__init__(str(error))
        self.error = error
        self.chat_id = chat_id
        self.project_root = project_root
        self.refused = refused


def adapter_for(harness: str) -> SubprocessHarness | None:
    try:
        return get_default_harness_registry().get_subprocess_harness(HarnessId(harness))
    except KeyError:
        return None


def chat_key(generations: Sequence[SessionRecord]) -> NativeKeyFields:
    """The chat's native key from its generations, oldest first: the newest bound one."""
    for generation in reversed(generations):
        if generation.native_key() is not None:
            return generation.key_fields()
    return generations[-1].key_fields() if generations else NativeKeyFields()


def _control_roots(generations: Sequence[SessionRecord]) -> tuple[Path, ...]:
    """The chat's control roots, newest first."""
    return tuple(Path(g.control_root) for g in reversed(generations) if g.control_root)


def harness_cwd(generations: Sequence[SessionRecord], *, skip: Path | None = None) -> Path | None:
    adapter = adapter_for(generations[-1].harness) if generations else None
    if adapter is None:
        return None
    # A harness keys its store by the launch cwd, which a task folder makes differ from
    # the control root.
    recorded = (
        Path(path)
        for g in reversed(generations)
        for path in (g.execution_cwd, g.control_root)
        if path
    )
    roots = tuple(root for root in dict.fromkeys(recorded) if root != skip)
    return adapter.native_cwd(chat_key(generations), recorded_roots=roots)


def needs_relocate(generations: Sequence[SessionRecord]) -> Path | None:
    resumes_in = harness_cwd(generations)
    return resumes_in if resumes_in is not None and not resumes_in.is_dir() else None


def _relocations(runtime_root: Path, chat_id: str) -> list[PathMove]:
    """The directory moves the chat's relocate rows recorded, oldest first."""
    return [
        row.paths
        for row in session_store.chat_rows(runtime_root, chat_id)
        if isinstance(row, SessionRelocateEvent) and row.paths is not None
    ]


def _relocate(arguments: str, project: Path) -> str:
    return command_for_reader(f"meridian session relocate {arguments}", project=project)


def _pinned_dir(generations: Sequence[SessionRecord]) -> Path | None:
    newest = generations[-1]
    if newest.task_cwd and newest.control_root and newest.task_cwd != newest.control_root:
        return Path(newest.task_cwd)
    return None


def refused_relocation(
    runtime_root: Path,
    generations: Sequence[SessionRecord],
    *,
    target: Path,
    moves: Sequence[PathMove] | None = None,
) -> str | None:
    """The gate's other state: the chat's newest relocate already moved it to ``target``,
    yet the harness still records that relocate's old directory.

    Relocate writes the chat's Meridian paths even when the harness refuses its own
    change, so callers show this instead of offering relocate again, which would loop.
    None when no such relocate exists or the harness no longer records its old place.
    ``moves`` are the chat's relocations when the caller already read them.
    """
    chat_id = generations[-1].chat_id
    if moves is None:
        moves = _relocations(runtime_root, chat_id)
    adapter = adapter_for(generations[-1].harness)
    if adapter is None or not moves or not target.is_relative_to(moves[-1].new):
        return None
    move = moves[-1]
    cwd_from = harness_cwd(generations)
    if cwd_from is None:
        return None
    moved = rebase_path(str(cwd_from), move.olds, move.new)
    if moved is None or not Path(moved).is_dir():
        return None
    plan = adapter.plan_native_relocate(
        chat_key(generations), cwd_from=cwd_from, cwd_to=Path(moved)
    )
    if plan is None:
        return None
    # Meridian's paths already moved, so only the explicit form still finds the chat.
    rerun = _relocate(
        f"{chat_id} --from {shlex.quote(move.old)} --to {shlex.quote(move.new)}", target
    )
    reason = f"{plan.refusal}: `{rerun}`" if plan.refusal else f"rerun `{rerun}` to finish"
    return (
        f"{chat_id} was relocated to {move.new}, but {adapter.id} still records "
        f"{move.old}: {reason}"
    )


def moved_root(
    runtime_root: Path,
    generations: Sequence[SessionRecord],
    *,
    target: Path,
    moves: Sequence[PathMove] | None = None,
) -> Path | None:
    """The directory this chat moved from to ``target``: relocate's default ``--from``.

    Candidates are the harness's own record, then the recorded ``control_root``s (newest
    first), then a gone pinned worktree. A live worktree a chat is pinned to is skipped
    (the worktree is still in use where it is), while a gone pinned worktree (deleted
    after merge) is a candidate so relocate can move the chat to ``target``. A candidate
    equal to ``target`` is skipped, and so is one a relocate row already moved to a
    directory holding ``target``: that move is applied, and a stale harness record still
    naming it is not a new one.
    """
    if not generations:
        return None
    if moves is None:
        moves = _relocations(runtime_root, generations[-1].chat_id)
    applied = [move for move in moves if target.is_relative_to(move.new)]
    pinned = _pinned_dir(generations)
    live_pinned = pinned if pinned is not None and pinned.is_dir() else None
    newest_task = Path(generations[-1].task_cwd) if generations[-1].task_cwd else None
    gone_task = newest_task if newest_task is not None and not newest_task.is_dir() else None
    candidates = (
        harness_cwd(generations, skip=target),
        *_control_roots(generations),
        gone_task,
    )
    for candidate in candidates:
        if candidate is None or candidate in (target, live_pinned):
            continue
        if any(rebase_path(str(candidate), move.olds, move.new) is not None for move in applied):
            continue
        return candidate
    return None


def _recorded_dir(generations: Sequence[SessionRecord]) -> Path | None:
    newest = generations[-1]
    path = newest.task_cwd or newest.control_root
    return Path(path) if path else None


def _gone_dir(generations: Sequence[SessionRecord]) -> Path | None:
    """A directory the chat records, the harness's first, that no longer exists."""
    return next(
        (d for d in (harness_cwd(generations), _recorded_dir(generations)) if d and not d.exists()),
        None,
    )


def relocate_hint(
    *,
    runtime_root: Path,
    chat_id: str,
    target: Path,
    store_move: NativeStoreMove | None = None,
    only_if_gone: bool = False,
) -> str | None:
    """How to move ``chat_id`` to ``target``, or None when nothing can be said.

    ``--from`` comes from ``moved_root``, ``--to`` is the project root the invocation
    resolved. ``only_if_gone`` limits the hint to a recorded directory that no longer
    exists, for reads, which never launch from a second checkout, and for a transcript that is
    missing, which a live directory does not explain.
    """
    generations = indexed_chat_generations(runtime_root, chat_id)
    if not generations:
        return None
    moves = _relocations(runtime_root, chat_id)
    # Already relocated, harness refused: relocating again would loop.
    if (
        refused := refused_relocation(runtime_root, generations, target=target, moves=moves)
    ) is not None:
        return refused
    lines: list[str] = []
    if store_move is not None and store_move.fix is not None:
        lines.append(f"{chat_id} {store_move.fix}")
        if not store_move.also_moved:
            return "\n".join(lines)
        lines.append("The project directory moved as well:")
    if only_if_gone and ((recorded := _recorded_dir(generations)) is None or recorded.exists()):
        return None
    old = moved_root(runtime_root, generations, target=target, moves=moves)
    newest_task = Path(generations[-1].task_cwd) if generations[-1].task_cwd else None
    if old is not None and old.is_dir():
        lines.append(
            f"{chat_id} is recorded in {old}, you're in {target}: continue from there, or "
            f"run `{_relocate(chat_id, target)}` to move it here."
        )
    elif old is not None:
        if newest_task is not None and old == newest_task:
            to_root = _relocate(
                f"{chat_id} --from {shlex.quote(str(old))} --to {shlex.quote(str(target))}",
                target,
            )
            elsewhere = _relocate(
                f"{chat_id} --from {shlex.quote(str(old))} --to <where it is now>", target
            )
            lines.append(
                f"{old} is gone. Relocate {chat_id} to {target}: `{to_root}`, "
                f"or if it moved elsewhere: `{elsewhere}`"
            )
        else:
            lines.append(
                f"{old} is gone: "
                + _relocate(
                    f"--from {shlex.quote(str(old))} --to {shlex.quote(str(target))}", target
                )
            )
    elif (gone := _gone_dir(generations)) is not None:
        to_root = _relocate(
            f"{chat_id} --from {shlex.quote(str(gone))} --to {shlex.quote(str(target))}", target
        )
        elsewhere = _relocate(
            f"{chat_id} --from {shlex.quote(str(gone))} --to <where it is now>", target
        )
        lines.append(
            f"{chat_id}'s directory {gone} is gone. Relocate to {target}: `{to_root}`, "
            f"or if it moved elsewhere: `{elsewhere}`"
        )
    elif store_move is not None and store_move.fix is not None:
        lines.pop()  # the header promised a move this hint cannot name
    return "\n".join(lines) or None


def copy_checkout_note(
    *, runtime_root: Path, chat_id: str | None, project_root: Path
) -> str | None:
    """The note for a continue run from a second checkout of the project.

    A harness that resumes in the directory the chat recorded runs a continue from a
    copy in the original while it still exists; one that resumes in its source store is
    covered by its store check. Only an unpinned chat qualifies (``task_cwd`` is its
    ``control_root``): a worktree chat resumes in its worktree on purpose, and relocating
    it would pull it out. Print only: the user may well want the original.
    """
    if chat_id is None:
        return None
    generations = indexed_chat_generations(runtime_root, chat_id)
    adapter = adapter_for(generations[-1].harness) if generations else None
    if adapter is None or "resume" not in adapter.continues_in_source_store:
        return None
    newest = generations[-1]
    if not newest.control_root or _pinned_dir(generations) is not None:
        return None
    recorded = Path(newest.control_root)
    if not recorded.is_dir() or recorded.resolve() == project_root.resolve():
        return None
    return (
        f"{chat_id} resumes in {recorded} (recorded); you're in {project_root}. "
        f"To move it here: {_relocate(chat_id, project_root)}"
    )


def with_relocate_hint(
    exc: NativeSessionUnavailable,
    *,
    runtime_root: Path,
    chat_id: str | None,
    target: Path,
) -> NativeSessionUnavailable:
    if exc.reason not in ("store_moved", "missing") or chat_id is None:
        return exc
    hint = relocate_hint(
        runtime_root=runtime_root,
        chat_id=chat_id,
        target=target,
        store_move=exc.store_move,
        only_if_gone=exc.reason == "missing",
    )
    return exc.with_hint(hint) if hint else exc


def with_read_hint(
    exc: NativeSessionUnavailable, *, project_root: Path
) -> NativeSessionUnavailable:
    runtime_root = resolve_runtime_root_for_read(project_root)
    if exc.reason != "missing" or runtime_root is None:
        return exc
    hint = relocate_hint(
        runtime_root=runtime_root, chat_id=exc.ref, target=project_root, only_if_gone=True
    )
    return exc.with_hint(hint) if hint else exc


def refuse_if_harness_directory_gone(
    project_root: Path,
    chat_id: str | None,
    harness_id: str | None,
    ref: str,
    *,
    runtime_root: Path | None = None,
) -> None:
    """Stop before launch when the harness's own record of *chat_id*'s directory is gone."""

    if chat_id is None or harness_id is None:
        return
    resolved_runtime = runtime_root or resolve_project_runtime_root(project_root)
    generations = indexed_chat_generations(resolved_runtime, chat_id)
    gone = needs_relocate(generations)
    if gone is None:
        return
    hint = relocate_hint(runtime_root=resolved_runtime, chat_id=chat_id, target=project_root)
    raise RelocateStop(
        ValueError(
            f"{ref}: {harness_id} records the directory {gone}, which no longer exists."
            + (f"\n{hint}" if hint else "")
        ),
        chat_id=chat_id,
        project_root=project_root,
        refused=refused_relocation(resolved_runtime, generations, target=project_root) is not None,
    )


def refuse_if_session_directory_gone(
    project_root: Path,
    chat_id: str | None,
    harness_id: str | None,
    ref: str,
    task_dir: str | None,
    *,
    runtime_root: Path | None = None,
) -> None:
    """Stop before launch when a continued or forked session's harness dir or checkout is gone."""

    refuse_if_harness_directory_gone(
        project_root, chat_id, harness_id, ref, runtime_root=runtime_root
    )
    if task_dir is not None and not Path(task_dir).is_dir():
        resolved_runtime = runtime_root or resolve_project_runtime_root(project_root)
        generations = (
            indexed_chat_generations(resolved_runtime, chat_id) if chat_id is not None else ()
        )
        hint = (
            relocate_hint(
                runtime_root=resolved_runtime,
                chat_id=chat_id,
                target=project_root,
            )
            if chat_id is not None
            else None
        )
        message = f"task_dir does not exist: {task_dir}"
        error = ValueError(f"{message}\n{hint}" if hint else message)
        if chat_id is None:
            raise error
        raise RelocateStop(
            error,
            chat_id=chat_id,
            project_root=project_root,
            refused=refused_relocation(resolved_runtime, generations, target=project_root)
            is not None,
        )
