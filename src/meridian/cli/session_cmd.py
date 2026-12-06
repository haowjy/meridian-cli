"""CLI command handlers for session.* operations."""

from __future__ import annotations

import os
import sys
from collections.abc import Callable, Generator
from contextlib import contextmanager
from dataclasses import dataclass
from functools import partial
from pathlib import Path
from typing import TYPE_CHECKING, Annotated, Any, Literal

from cyclopts import App, Parameter

from meridian.cli.ext_registration import register_extension_cli_group
from meridian.cli.invocation import Emitter, emit
from meridian.cli.params import CHAT_REF_FORMS, Target
from meridian.cli.utils import cli_project_root_posix
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.depth import is_managed_meridian_session
from meridian.lib.extensions.registry import get_command_registry
from meridian.lib.ops.session_render import DEFAULT_AROUND_ENTRIES, DEFAULT_PAGE_ENTRIES
from meridian.lib.platform.python_module import module_argv

if TYPE_CHECKING:
    from meridian.lib.ops.session_reentry import Launch


@contextmanager
def _hint_gone_directory(file_path: str | None) -> Generator[None]:
    """A transcript read that finds its recorded path missing says how to relocate."""
    from meridian.lib.ops.relocate_gate import with_read_hint
    from meridian.lib.state.native_identity import NativeSessionUnavailable

    try:
        yield
    except NativeSessionUnavailable as exc:
        project_root = _session_project_root(file_path)
        if project_root is None:
            raise
        raise with_read_hint(exc, project_root=Path(project_root)) from exc


def _session_project_root(file_path: str | None) -> str | None:
    """Return CLI project root unless a direct file path bypasses project establishment."""
    if file_path and file_path.strip():
        return None
    return cli_project_root_posix()


@dataclass(frozen=True)
class Plain:
    pass


@dataclass(frozen=True)
class Interactive:
    pass


@dataclass(frozen=True)
class Refused:
    reason: str


type BrowsePresentation = Plain | Interactive | Refused


def resolve_browse_presentation(
    *,
    plain: bool,
    stdin_tty: bool,
    stdout_tty: bool,
    term: str | None,
    managed: bool,
    ambient_chat: str | None,
) -> BrowsePresentation:
    """Collapse terminal and managed-session predicates into one presentation."""

    if plain or not stdin_tty or not stdout_tty or not (term or "").strip():
        return Plain()
    if (term or "").strip().lower() == "dumb":
        return Plain()
    if managed:
        chat = (ambient_chat or "").strip()
        location = f" session {chat}" if chat else " a managed session"
        return Refused(
            f"already inside{location} — run from a fresh terminal, or use --plain to list"
        )
    return Interactive()


def _exec_decision(
    decision: Launch,
    *,
    project_root: str,
    config_file: str | None = None,
    exec_fn: Callable[[str, list[str]], Any] = os.execv,
) -> None:
    """Replace the picker process with the selected primary-session action."""

    from meridian.lib.ops.session_reentry import StartFromLaunch

    argv = module_argv("meridian", "-C", project_root)
    if config_file:
        argv.extend(("--config", config_file))
    if isinstance(decision, StartFromLaunch):
        # `--opt=value` keeps a value such as "-x fix" from parsing as a flag. An empty agent
        # stays explicit: omitting `--agent` would select the configured default profile.
        argv.extend(("--from", decision.chat_id, f"--agent={decision.agent}"))
        for flag, value in (
            ("--model", decision.model),
            ("--work", decision.work_id),
            ("--prompt", decision.prompt),
        ):
            if value:
                argv.append(f"{flag}={value}")
    else:
        argv.extend(("--fork" if decision.kind == "fork" else "--continue", decision.chat_id))
    sys.stdout.flush()
    sys.stderr.flush()
    exec_fn(argv[0], argv)


def _session_browse(
    emit: Emitter,
    limit: Annotated[
        int,
        Parameter(name="--limit", help="Maximum number of sessions to return."),
    ] = 50,
    plain: Annotated[
        bool,
        Parameter(name="--plain", help="Print a table instead of opening the picker."),
    ] = False,
    status: Annotated[
        Literal["active", "archived"],
        Parameter(name="--status", help="Session scope."),
    ] = "active",
    sort: Annotated[
        Literal["updated", "created"],
        Parameter(name="--sort", help="Session ordering."),
    ] = "updated",
) -> None:
    from meridian.lib.ops.session_list import SessionListInput, session_list_sync

    presentation = resolve_browse_presentation(
        plain=plain,
        stdin_tty=sys.stdin.isatty(),
        stdout_tty=sys.stdout.isatty(),
        term=os.environ.get("TERM"),
        managed=is_managed_meridian_session(),
        ambient_chat=RuntimeContext.from_environment().chat_id or None,
    )
    project_root = cli_project_root_posix()
    if isinstance(presentation, Refused):
        print(f"error: {presentation.reason}", file=sys.stderr)
        raise SystemExit(2)
    listing = session_list_sync(
        SessionListInput(project_root=project_root, limit=limit, status=status, sort=sort)
    )
    if isinstance(presentation, Plain):
        emit(listing)
        return

    from meridian.cli.browse import run_browse_picker
    from meridian.lib.ops.session_reentry import resolve_session_reentry

    decision = run_browse_picker(
        listing,
        project_root,
        partial(resolve_session_reentry, project_root),
        limit=limit,
        status=status,
        sort=sort,
    )
    if decision is not None:
        _exec_decision(
            decision,
            project_root=project_root,
            config_file=os.environ.get("MERIDIAN_CONFIG"),
        )


def _deprecated(flag: str, use: str) -> None:
    print(f"meridian: {flag} is deprecated: {use}.", file=sys.stderr)


def _session_log(
    emit: Emitter,
    ref: Annotated[
        str,
        Target,
        Parameter(
            help=(
                "Session reference: chat id (c123), spawn id (p123), harness session id, "
                "history UUID, or @latest / @last-failed / @last-completed."
            )
        ),
    ] = "",
    tail: Annotated[
        list[int] | None,
        Parameter(
            name="--tail",
            consume_multiple=True,
            help=f"The last N entries (bare --tail: {DEFAULT_PAGE_ENTRIES}). The default page.",
        ),
    ] = None,
    from_ordinal: Annotated[
        int | None,
        Parameter(
            name="--from",
            help=(
                "Entries from N on; the page is about entry N. With --before B, the range N to B-1."
            ),
        ),
    ] = None,
    before_ordinal: Annotated[
        int | None,
        Parameter(name="--before", help="Entries ending just before N (what Earlier: prints)."),
    ] = None,
    around_ordinal: Annotated[
        int | None,
        Parameter(
            name="--around",
            help=f"Entry N with its neighbours ({DEFAULT_AROUND_ENTRIES} entries unless --limit).",
        ),
    ] = None,
    limit: Annotated[
        int | None,
        Parameter(
            name="--limit",
            help=(
                f"How many entries the window holds (default {DEFAULT_PAGE_ENTRIES}); "
                "alone, the last N."
            ),
        ),
    ] = None,
    segment: Annotated[
        str | None,
        Parameter(
            name="--segment",
            help=(
                "Jump to a segment's start: a number (0 is the start of the session, each "
                "compaction starts the next), previous or current. With --tail or --full, "
                "only that segment."
            ),
        ),
    ] = None,
    user: Annotated[
        bool,
        Parameter(
            name="--user",
            help="Only the user's messages, with the same entry numbers.",
        ),
    ] = False,
    tools: Annotated[
        bool,
        Parameter(
            name="--tools",
            help=(
                "Also show tool calls, their output and messages a plugin, hook, peer, Meridian "
                "or the harness injected (labelled Injected)."
            ),
        ),
    ] = False,
    no_truncate: Annotated[
        bool,
        Parameter(
            name="--no-truncate",
            help="Print every entry on the page whole, with tool output: no page budget.",
        ),
    ] = False,
    full: Annotated[
        bool,
        Parameter(
            name="--full",
            help="The whole session (or --segment), every entry whole: for a file or a pipe.",
        ),
    ] = False,
    raw: Annotated[
        bool,
        Parameter(
            name="--raw",
            help=(
                "Render everything, tools included, as raw transcript content with metadata "
                "(no readability cleanup)."
            ),
        ),
    ] = False,
    file_path: Annotated[
        str | None,
        Parameter(
            name="--file",
            help="Read this session JSONL file directly instead of resolving REF.",
        ),
    ] = None,
    last: Annotated[int | None, Parameter(name=["--last", "-n"], show=False)] = None,
    context: Annotated[int | None, Parameter(name="--context", show=False)] = None,
    global_scope: Annotated[bool, Parameter(name="--global", show=False)] = False,
) -> None:
    from meridian.lib.ops.session_log import SessionLogInput, session_log_sync

    resolved_tail: int | None = None
    if tail is not None:
        if len(tail) > 1:
            raise ValueError("--tail accepts at most one value.")
        resolved_tail = DEFAULT_PAGE_ENTRIES if len(tail) == 0 else tail[0]
    if last is not None:
        _deprecated("--last N (and -n N)", "use --tail N")
        if resolved_tail is not None:
            raise ValueError("Use --tail N alone.")
        resolved_tail = last
    if context is not None:
        _deprecated("--context K", "use --around N --limit M, where M is 2K+1")
        if around_ordinal is None:
            raise ValueError("--context requires --around.")
        if limit is not None:
            raise ValueError("--context and --limit both size the window; use --limit.")
        limit = context * 2 + 1
    if global_scope:
        _deprecated("--global", "entry numbers are session-wide; drop it")
        if segment is not None:
            raise ValueError("--global cannot be combined with --segment.")
    if segment is not None and any(
        position is not None for position in (from_ordinal, before_ordinal, around_ordinal)
    ):
        _deprecated(
            "a position with --segment",
            "entry numbers are session-wide, so pass the number a page prints, without --segment",
        )
    with _hint_gone_directory(file_path):
        output = session_log_sync(
            SessionLogInput(
                ref=ref,
                segment=segment,
                full=full,
                tools=tools,
                user=user,
                raw=raw,
                truncate=not no_truncate,
                tail=resolved_tail,
                from_ordinal=from_ordinal,
                before_ordinal=before_ordinal,
                around_ordinal=around_ordinal,
                limit=limit,
                file_path=file_path,
                project_root=_session_project_root(file_path),
            )
        )
    emit(output)


def _session_export(
    emit: Emitter,
    ref: Annotated[
        str,
        Target,
        Parameter(
            help=(
                "Session reference: chat id (c123), spawn id (p123), harness session id, "
                "history UUID, or @latest / @last-failed / @last-completed."
            )
        ),
    ] = "",
    file_path: Annotated[
        str | None,
        Parameter(
            name="--file",
            help="Read this session JSONL file directly instead of resolving REF.",
        ),
    ] = None,
    include_spawns: Annotated[
        bool,
        Parameter(
            name="--include-spawns",
            help="Append terminal child-spawn reports as markdown appendices.",
        ),
    ] = False,
) -> None:
    from meridian.lib.ops.session_export import SessionExportInput, session_export_sync

    with _hint_gone_directory(file_path):
        output = session_export_sync(
            SessionExportInput(
                ref=ref,
                file_path=file_path,
                include_spawns=include_spawns,
                project_root=_session_project_root(file_path),
            )
        )
    emit(output)


def _session_search(
    emit: Emitter,
    query: Annotated[
        str,
        Parameter(help="Case-insensitive text query."),
    ],
    ref: Annotated[
        str,
        Target,
        Parameter(
            help=("Optional session reference. If omitted, searches across the selected corpus.")
        ),
    ] = "",
    file_path: Annotated[
        str | None,
        Parameter(
            name="--file",
            help="Read this session JSONL file directly instead of resolving REF.",
        ),
    ] = None,
    work_id: Annotated[
        str | None,
        Parameter(
            name="--work",
            help="Search sessions attached to this work item (historical associations included).",
        ),
    ] = None,
    workspace: Annotated[
        bool,
        Parameter(name="--workspace", help="Search current project plus workspace roots."),
    ] = False,
    global_scope: Annotated[
        bool,
        Parameter(name="--global", help="Search all local Meridian runtime roots."),
    ] = False,
    limit: Annotated[
        int | None,
        Parameter(
            name="--limit",
            help="At most N matches (default: 100 across sessions, all in one session).",
        ),
    ] = None,
) -> None:
    from meridian.lib.ops.session_search import SessionSearchInput, session_search_sync

    with _hint_gone_directory(file_path):
        output = session_search_sync(
            SessionSearchInput(
                query=query,
                ref=ref,
                file_path=file_path,
                work_id=work_id,
                workspace=workspace,
                global_scope=global_scope,
                limit=limit,
                project_root=_session_project_root(file_path),
            )
        )
    emit(output)


def _session_repair(
    emit: Emitter,
    ref: Annotated[
        str,
        Target,
        Parameter(
            help=(
                "The unbound chat: its chat ID (c123), or the spawn ID (p123), harness "
                "session ID or @latest / @last-failed / @last-completed of a run in it."
            )
        ),
    ],
    native: Annotated[
        str | None,
        Parameter(
            name="--native",
            help=(
                "Bind the unbound chat to this native session file after validation. "
                "Without it, repair only lists candidates."
            ),
        ),
    ] = None,
    force: Annotated[
        bool,
        Parameter(
            name="--force",
            help="Bind despite a cwd mismatch or a session start outside the chat's time window.",
        ),
    ] = False,
) -> None:
    from meridian.lib.ops.session_repair import SessionRepairInput, repair_session_reference_sync

    emit(
        repair_session_reference_sync(
            SessionRepairInput(
                ref=ref,
                native=native,
                force=force,
                project_root=cli_project_root_posix(),
            )
        )
    )


def _session_relocate(
    emit: Emitter,
    ref: Annotated[
        str | None,
        Target,
        Parameter(
            help=(
                f"Chat to relocate alone: {CHAT_REF_FORMS}. It must be this project's. "
                "Omit, with --from and --to, to relocate every chat."
            )
        ),
    ] = None,
    from_root: Annotated[
        str | None,
        Parameter(name="--from", help="The directory the chats were recorded in."),
    ] = None,
    to_root: Annotated[
        str | None,
        Parameter(name="--to", help="The directory they live in now."),
    ] = None,
    native: Annotated[
        str | None,
        Parameter(name="--native", help="Claude only: the transcript file to continue."),
    ] = None,
    dry_run: Annotated[
        bool,
        Parameter(name="--dry-run", help="Print the plan and change nothing."),
    ] = False,
) -> None:
    from meridian.lib.ops.session_relocate import SessionRelocateInput, session_relocate_sync

    emit(
        session_relocate_sync(
            SessionRelocateInput(
                ref=ref,
                from_root=from_root,
                to_root=to_root,
                native=native,
                dry_run=dry_run,
                project_root=cli_project_root_posix(),
            )
        )
    )


def _session_archive(
    emit: Emitter,
    refs: Annotated[
        tuple[str, ...], Target, Parameter(help="History IDs, spawn IDs, or chat IDs.")
    ] = (),
    destination: Annotated[str | None, Parameter(name="--destination")] = None,
    eligible: Annotated[bool, Parameter(name="--eligible")] = False,
    list_archives: Annotated[bool, Parameter(name="--list")] = False,
    apply: Annotated[bool, Parameter(name="--apply")] = False,
    after_days: Annotated[int | None, Parameter(name="--after-days")] = None,
    prune_runner_history: Annotated[
        bool,
        Parameter(
            name="--prune-runner-history",
            help=(
                "List (or with --apply, delete) runner history.jsonl of terminal spawns "
                "older than --after-days (default 14) whose exact native transcript resolves."
            ),
        ),
    ] = False,
) -> None:
    from meridian.lib.ops.session_archive import SessionArchiveInput, session_archive_sync

    emit(
        session_archive_sync(
            SessionArchiveInput(
                project_root=cli_project_root_posix(),
                refs=refs,
                destination=destination,
                eligible=eligible,
                list_archives=list_archives,
                apply=apply,
                after_days=after_days,
                prune_runner_history=prune_runner_history,
            )
        )
    )


def _session_import(emit: Emitter, archive: str) -> None:
    from meridian.lib.ops.session_archive import SessionImportInput, session_import_sync

    emit(
        session_import_sync(
            SessionImportInput(project_root=cli_project_root_posix(), archive=archive)
        )
    )


def _session_restore(
    emit: Emitter,
    refs: Annotated[tuple[str, ...], Parameter(help="History IDs or origin aliases.")],
    archive: Annotated[str, Parameter(name="--archive")],
) -> None:
    from meridian.lib.ops.session_archive import SessionRestoreInput, session_restore_sync

    emit(
        session_restore_sync(
            SessionRestoreInput(
                project_root=cli_project_root_posix(),
                refs=refs,
                archive=archive,
            )
        )
    )


def _session_index_status(
    emit: Emitter,
    *,
    reset: Annotated[bool, Parameter(name="--reset", show=False)] = False,
    metadata_only: Annotated[bool, Parameter(name="--metadata-only", show=False)] = False,
) -> None:
    from meridian.lib.ops.session_index import SessionIndexStatusInput, session_index_status_sync

    # Status accepted the rebuild flags before `index` became a group; removed in 0.35.0.
    for flag, given in (("--reset", reset), ("--metadata-only", metadata_only)):
        if given:
            print(
                f"meridian: {flag} only applies to `session index rebuild`; ignored. "
                "Accepting it here is deprecated and ends in 0.35.0.",
                file=sys.stderr,
            )
    emit(session_index_status_sync(SessionIndexStatusInput(project_root=cli_project_root_posix())))


def _session_index_rebuild(
    emit: Emitter,
    *,
    reset: Annotated[
        bool,
        Parameter(name="--reset", help="Also repair dirty-source coordination."),
    ] = False,
    metadata_only: Annotated[
        bool,
        Parameter(name="--metadata-only", help="Rebuild discovery metadata only, not search."),
    ] = False,
) -> None:
    from meridian.lib.ops.session_index import SessionIndexRebuildInput, session_index_rebuild_sync

    emit(
        session_index_rebuild_sync(
            SessionIndexRebuildInput(
                project_root=cli_project_root_posix(), reset=reset, metadata_only=metadata_only
            )
        )
    )


def register_session_index_commands(app: App) -> None:
    """``session index``: ``status`` reads, ``rebuild`` writes; bare ``index`` is status."""

    status = partial(_session_index_status, emit)
    register_extension_cli_group(
        app,
        registry=get_command_registry(),
        group="index",
        handlers={
            "meridian.session.index.status": lambda: status,
            "meridian.session.index.rebuild": lambda: partial(_session_index_rebuild, emit),
        },
        default_handler=status,
    )


def register_session_commands(app: App) -> None:
    """Register session CLI commands using registry metadata as source of truth."""

    handlers: dict[str, Callable[[], Callable[..., None]]] = {
        "meridian.session.archive": lambda: partial(_session_archive, emit),
        "meridian.session.import": lambda: partial(_session_import, emit),
        "meridian.session.restore": lambda: partial(_session_restore, emit),
        "meridian.session.browse": lambda: partial(_session_browse, emit),
        "meridian.session.log": lambda: partial(_session_log, emit),
        "meridian.session.export": lambda: partial(_session_export, emit),
        "meridian.session.search": lambda: partial(_session_search, emit),
        "meridian.session.repair": lambda: partial(_session_repair, emit),
        "meridian.session.relocate": lambda: partial(_session_relocate, emit),
    }
    register_extension_cli_group(
        app,
        registry=get_command_registry(),
        group="session",
        handlers=handlers,
        command_help_epilogues={
            "meridian.session.log": (
                "Examples:\n\n"
                f"  meridian session log c123                 the last {DEFAULT_PAGE_ENTRIES} "
                "entries, in about 8 KB\n\n"
                "  meridian session log c123 --around 240    entry 240 and its neighbours\n\n"
                "  meridian session log c123 --user          only what the user said\n\n"
                "Entries are numbered once across the session. The entry a page is about gets\n"
                "most of it; the others are previews, and each cut entry prints the command that\n"
                "opens it. A spawn's report: meridian spawn report show p123. To find a term:\n"
                "meridian session search TEXT c123.\n"
            ),
            "meridian.session.export": (
                "Examples:\n\n"
                "  meridian session export c123 > transcript.md\n\n"
                "  meridian session export p107 --include-spawns > transcript.md\n"
            ),
            "meridian.session.search": (
                "Examples:\n\n"
                '  meridian session search "auth bug" c123\n\n'
                '  meridian session search "timeout" --workspace\n\n'
                '  meridian session search "report" --work feature/api-audit\n\n'
                '  meridian session search "auth" --global --limit 20\n\n'
                "Search is case-insensitive. Each match includes an Open command.\n"
            ),
            "meridian.session.repair": (
                "Examples:\n\n"
                "  meridian session repair c123\n\n"
                "  meridian session repair c123 --native <native-session-file>\n\n"
                "Without --native, repair is read-only: it lists candidate native files with\n"
                "their evidence and the exact bind command. A bound chat is never rebound.\n"
            ),
            "meridian.session.relocate": (
                "Examples:\n\n"
                "  meridian session relocate c123\n\n"
                "  meridian session relocate p107 --dry-run\n\n"
                "  meridian session relocate --from ~/old/repo --to ~/new/repo\n\n"
                "A spawn ID names the chat that spawn continues in. Relocate works inside one\n"
                "project: for a chat of another project, name that project with -C.\n"
            ),
        },
        default_handler=None,
    )
