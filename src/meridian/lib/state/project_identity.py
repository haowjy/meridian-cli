"""The single resolution seam for committed and path-local project identity, and for the
folders this machine holds each project in."""

from __future__ import annotations

import hashlib
import logging
import os
import re
import secrets
import subprocess
import time
import tomllib
import unicodedata
from collections.abc import Callable
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path
from typing import Literal
from urllib.parse import unquote, urlparse

from pydantic import BaseModel, ConfigDict, ValidationError

from meridian.lib.autosync.clones import enclosing_clone, project_in_clone_message
from meridian.lib.config.preserving_edit import (
    project_config_transaction,
    set_project_id,
)
from meridian.lib.config.project_root import (
    git_layout,
    has_project_marker,
    main_checkout,
    worktree_common_dir,
)
from meridian.lib.core.logging import warn_once
from meridian.lib.core.refs import PROJECT_ID_FORM, is_project_id_form
from meridian.lib.platform.atomic import atomic_write_text
from meridian.lib.platform.locking import lock_file
from meridian.lib.state.json_doc import read_model, write_model_once
from meridian.lib.state.user_paths import (
    get_project_home,
    get_user_home,
    project_lifetime_lock_path,
)

ADHOC_PROJECT_ID_PREFIX = "adhoc."
ADHOC_TOUCH_INTERVAL_SECONDS = 60 * 60
_SLUG_PATTERN = re.compile(r"[^a-z0-9]+")
_SEPARATOR_CHARS = frozenset("-_.~ ")
_COMMITTED_ID_MAX_CHARS = 64
_COMMITTED_SLUG_MAX_CHARS = 48
_COMMITTED_SUFFIX_CHARS = 7
_COMMITTED_FALLBACK_SLUG = "project"
_REMOTE_SCHEMES = frozenset({"http", "https", "ssh", "git"})
_SCP_RESERVED_HOSTS = frozenset({"file", "http", "https", "ssh", "git", "ftp"})
_SCP_HOST_RE = re.compile(r"^(?:[^/@:\s]+@)?([^/@:\s]{2,})$")
_GIT_REPO_ENV_VARS = frozenset(
    {
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_SUPER_PREFIX",
    }
)
_logger = logging.getLogger(__name__)


@dataclass(frozen=True)
class Committed:
    """Identity anchored by a project marker."""

    id: str | None
    tier: Literal["committed"] = "committed"


@dataclass(frozen=True)
class AdHoc:
    """Identity derived from a canonical path and stored only in user state."""

    id: str
    materialized: bool
    tier: Literal["adhoc"] = "adhoc"


type ProjectIdentity = Committed | AdHoc


class RootRecord(BaseModel):
    """A folder this machine holds a project in, written once: ``origin.json`` for an ad-hoc
    project, ``roots/<key>.json`` for each folder of a committed one. A hint: the folder's
    own config is the authority (``find_project_root``)."""

    model_config = ConfigDict(frozen=True)

    path: str
    created_at: str


class ProjectLookupError(ValueError):
    """``--project <id>`` names no one folder here. *kind* is the error kind a caller branches
    on: ``usage``, ``not_found`` or ``ambiguous``."""

    def __init__(self, kind: Literal["usage", "not_found", "ambiguous"], text: str) -> None:
        self.kind = kind
        super().__init__(text)


class _ProjectTable(BaseModel):
    model_config = ConfigDict(extra="ignore", frozen=True)

    id: object | None = None
    name: object | None = None


class _CommittedConfig(BaseModel):
    model_config = ConfigDict(extra="ignore", frozen=True)

    project: _ProjectTable | None = None


def state_id(identity: ProjectIdentity) -> str | None:

    if isinstance(identity, AdHoc) and not identity.materialized:
        return None
    return identity.id


def project_identity_was_created(
    before: ProjectIdentity,
    after: ProjectIdentity,
) -> bool:

    return (
        isinstance(before, Committed)
        and before.id is None
        and isinstance(after, Committed)
        and after.id is not None
    ) or (
        isinstance(before, AdHoc)
        and not before.materialized
        and isinstance(after, AdHoc)
        and after.materialized
    )


def _project_table(project_root: Path) -> _ProjectTable | None:
    """The ``[project]`` table of *project_root*'s ``meridian.toml``, the one reader of it;
    ``None`` with no file or table. Raises ``ValueError`` for a file that isn't TOML or a
    ``[project]`` that isn't a table."""

    config_path = project_root / "meridian.toml"
    if not config_path.is_file():
        return None
    try:
        document = _CommittedConfig.model_validate(
            tomllib.loads(config_path.read_text(encoding="utf-8"))
        )
    except OSError:
        return None
    except tomllib.TOMLDecodeError as exc:
        raise ValueError(f"Invalid TOML in '{config_path.as_posix()}': {exc}") from exc
    except ValidationError as exc:
        raise ValueError(f"Invalid [project] table in '{config_path.as_posix()}'.") from exc
    return document.project


def get_committed_project_id(project_root: Path) -> str | None:

    return _table_id(_project_table(project_root), project_root / "meridian.toml")


def _table_id(table: _ProjectTable | None, config_path: Path) -> str | None:
    if table is None:
        return None
    raw_id = table.id
    if raw_id is None:
        return None
    if not isinstance(raw_id, str) or not raw_id.strip():
        raise ValueError(f"Invalid [project] id in '{config_path.as_posix()}'.")
    project_id = raw_id.strip()
    if not is_project_id_form(project_id):
        raise ValueError(
            f"Invalid [project] id {project_id!r} in '{config_path.as_posix()}': "
            f"an ID is {PROJECT_ID_FORM}."
        )
    if project_id.startswith(ADHOC_PROJECT_ID_PREFIX):
        raise ValueError(
            f"Invalid [project] id in '{config_path.as_posix()}': "
            f"'{ADHOC_PROJECT_ID_PREFIX}' is reserved for path-local state."
        )
    return project_id


def _adhoc_project_id(project_root: Path) -> str:
    canonical = project_root.resolve()
    digest = hashlib.sha256(canonical.as_posix().encode("utf-8")).hexdigest()[:12]
    slug = _SLUG_PATTERN.sub("-", canonical.name.lower()).strip("-")[:24].rstrip("-")
    if not slug:
        slug = "root"
    return f"{ADHOC_PROJECT_ID_PREFIX}{slug}.{digest}"


def resolve_project_identity(project_root: Path) -> ProjectIdentity:
    """Resolve identity without creating or modifying any filesystem entry."""

    root = project_root.expanduser().resolve()
    if has_project_marker(root):
        return Committed(id=get_committed_project_id(root))

    project_id = _adhoc_project_id(root)
    return AdHoc(
        id=project_id,
        materialized=get_project_home(project_id).is_dir(),
    )


def is_same_project(first: Path, second: Path) -> bool:
    """Return whether two roots resolve to one project identity.

    A worktree shares its project's committed ID; an ad-hoc identity is per path.
    A committed root with no ID yet has no identity to match.
    """

    first_identity = resolve_project_identity(first)
    second_identity = resolve_project_identity(second)
    return first_identity.id is not None and first_identity == second_identity


def matches_committed_project_id(project_root: Path, project_id: str | None) -> bool:
    """Return whether *project_root* has the committed ID another machine reported.

    Only a committed ID names one project across machines; an ad-hoc one names a path here.
    """

    identity = resolve_project_identity(project_root)
    return isinstance(identity, Committed) and identity.id is not None and identity.id == project_id


def nearest_ancestor_project_marker(project_root: Path) -> Path | None:

    root = project_root.expanduser().resolve()
    return next((ancestor for ancestor in root.parents if has_project_marker(ancestor)), None)


def _slug_part(text: str) -> str:
    ascii_text = unicodedata.normalize("NFKD", text).encode("ascii", "ignore").decode("ascii")
    return _SLUG_PATTERN.sub("-", ascii_text.lower()).strip("-")


def _slug_drops_text(text: str) -> bool:
    """Whether the slug loses more than case, accents and separators, so that two names
    (``c`` and ``c++``) can share it."""

    return any(
        not (char.isascii() and char.isalnum())
        and char not in _SEPARATOR_CHARS
        and not unicodedata.combining(char)
        for char in unicodedata.normalize("NFKD", text)
    )


def _slugify_project_name(name: str) -> str:
    slug = _slug_part(name)[:_COMMITTED_SLUG_MAX_CHARS].rstrip("-")
    return slug or _COMMITTED_FALLBACK_SLUG


def _project_folder_name(project_root: Path) -> str:
    """The folder name a fallback committed ID starts with: the main checkout's (or bare
    repo's) name for a linked worktree root, else *project_root*'s own name."""

    main = main_checkout(project_root)
    if main is not None:
        return main.name
    common = worktree_common_dir(project_root)
    if common is not None:
        if common.name.startswith("."):
            return common.parent.name or project_root.name
        return common.name.removesuffix(".git") or project_root.name
    return project_root.name


def _run_git(project_root: Path, *args: str) -> str | None:
    env = {k: v for k, v in os.environ.items() if k not in _GIT_REPO_ENV_VARS}
    try:
        result = subprocess.run(
            ["git", "-C", str(project_root), *args],
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=5,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired, UnicodeDecodeError):
        return None
    return result.stdout if result.returncode == 0 else None


def _git_remote_url(project_root: Path) -> str | None:
    origin = _run_git(project_root, "remote", "get-url", "origin")
    if origin is not None:
        return origin.strip() or None
    raw_remotes = _run_git(project_root, "remote")
    if raw_remotes is None:
        return None
    remotes = [line.strip() for line in raw_remotes.splitlines() if line.strip()]
    if len(remotes) != 1:
        return None
    url = _run_git(project_root, "remote", "get-url", remotes[0])
    return url.strip() or None if url is not None else None


def _parse_remote_segments(url: str) -> list[str] | None:
    """Extract repository path segments (``[owner, ..., repo]``) from a git remote URL.

    Never returns credentials, hosts, ports, queries, fragments, or local paths.
    Returns ``None`` for anything that is not a recognized remote URL with at least
    two path segments (owner and repo).
    """

    raw = url.strip()
    if not raw or "::" in raw:
        return None

    if "://" in raw:
        try:
            parsed = urlparse(raw)
            hostname = parsed.hostname
        except ValueError:
            return None
        if parsed.scheme.lower() not in _REMOTE_SCHEMES or not hostname or "\\" in parsed.path:
            return None
        path = unquote(parsed.path)
    else:
        host_part, colon, path = raw.partition(":")
        if not colon or ":" in path or "\\" in path or "?" in path or "#" in path:
            return None
        match = _SCP_HOST_RE.fullmatch(host_part)
        if match is None:
            return None
        host = match.group(1)
        if "@" not in host_part and host.lower() in _SCP_RESERVED_HOSTS:
            return None

    # A malformed URL (`user:token@host/owner/repo`, an unescaped `/` in a password) leaves
    # its credentials in the path.
    if "@" in path:
        return None
    cleaned = path.strip("/")
    if not cleaned:
        return None
    parts = [part for part in cleaned.split("/") if part]
    if any(part in {".", ".."} for part in parts):
        return None
    if parts[-1].lower().endswith(".git"):
        parts[-1] = parts[-1][:-4]
    if not parts[-1] or len(parts) < 2:
        return None
    return parts


def _format_remote_project_id(remote_parts: list[str], rel_parts: list[str]) -> str | None:
    all_raw = [*remote_parts, *rel_parts]
    slug_parts = [_slug_part(part) for part in all_raw]
    non_empty = [part for part in slug_parts if part]
    joined = "-".join(non_empty)
    if (
        all(slug_parts)
        and not any(map(_slug_drops_text, all_raw))
        and len(joined) <= _COMMITTED_ID_MAX_CHARS
    ):
        return joined

    normalized_parts = [
        *(unicodedata.normalize("NFC", part).lower() for part in remote_parts),
        *(unicodedata.normalize("NFC", part) for part in rel_parts),
    ]
    try:
        payload = "\0".join(normalized_parts).encode("utf-8")
    except UnicodeEncodeError:
        return None
    digest = hashlib.sha256(payload).hexdigest()[:_COMMITTED_SUFFIX_CHARS]
    max_prefix = _COMMITTED_ID_MAX_CHARS - 1 - _COMMITTED_SUFFIX_CHARS
    prefix = joined[:max_prefix].rstrip("-") or _COMMITTED_FALLBACK_SLUG
    return f"{prefix}-{digest}"


def _git_remote_project_id(project_root: Path) -> str | None:
    """Deterministic ID from a git repo's remote (``<owner>-<repo>``, plus the repo-relative
    path when below the repo root), or ``None`` outside git or without a usable remote."""

    inside = _run_git(project_root, "rev-parse", "--is-inside-work-tree")
    if inside is None or inside.strip() != "true":
        return None
    raw_toplevel = _run_git(project_root, "rev-parse", "--show-toplevel")
    if raw_toplevel is None:
        return None
    toplevel_text = raw_toplevel.rstrip("\r\n")
    if not toplevel_text:
        return None
    toplevel = Path(toplevel_text).resolve()
    if not project_root.is_relative_to(toplevel):
        return None
    remote_url = _git_remote_url(project_root)
    if remote_url is None:
        return None
    remote_parts = _parse_remote_segments(remote_url)
    if remote_parts is None:
        return None
    rel_parts = [] if project_root == toplevel else list(project_root.relative_to(toplevel).parts)
    return _format_remote_project_id(remote_parts, rel_parts)


def generate_committed_project_id(project_root: Path, user_home: Path) -> str:
    root = project_root.expanduser().resolve()
    remote_id = _git_remote_project_id(root)
    if remote_id is not None:
        return remote_id

    slug = _slugify_project_name(_project_folder_name(root))
    for _ in range(10):
        candidate = f"{slug}-{secrets.token_hex(4)[:_COMMITTED_SUFFIX_CHARS]}"
        if (
            not (user_home / "context" / candidate).exists()
            and not (user_home / "projects" / candidate).exists()
        ):
            return candidate
    raise RuntimeError("Failed to generate a unique project ID after 10 attempts")


def mint_committed_identity(
    project_root: Path,
    scaffold: str,
) -> Committed:

    project_root = project_root.expanduser().resolve()
    clone = enclosing_clone(project_root)
    if clone is not None:
        raise ValueError(project_in_clone_message(clone))
    user_home = get_user_home()
    with project_config_transaction(project_root, user_home):
        existing = get_committed_project_id(project_root)
        if existing is not None:
            return Committed(id=existing)

        candidate = generate_committed_project_id(project_root, user_home)

        config_path = project_root / "meridian.toml"
        try:
            original = config_path.read_text(encoding="utf-8")
        except FileNotFoundError:
            original = scaffold
        updated = set_project_id(original, candidate, config_path=config_path)
        if updated != original:
            atomic_write_text(config_path, updated)
        return Committed(id=candidate)


def _write_root_record(
    record: Path,
    root: Path,
    runtime_root: Path,
    *,
    if_present: Callable[[Path], None] | None = None,
) -> None:
    """Write *record* naming *root* once, under *runtime_root*'s lifetime lock held shared: a
    prune of the runtime root holds it exclusive. *if_present* runs on a record already there,
    under the same lock."""

    with lock_file(
        project_lifetime_lock_path(runtime_root), mode="shared", read_only_existing=True
    ):
        if record.is_file():
            if if_present is not None:
                if_present(record)
            return
        write_model_once(
            record, RootRecord(path=root.as_posix(), created_at=datetime.now(UTC).isoformat())
        )


def _touch_stale(origin_path: Path) -> None:
    if time.time() - origin_path.stat().st_mtime >= ADHOC_TOUCH_INTERVAL_SECONDS:
        os.utime(origin_path, None)


def _materialize_adhoc_identity(project_root: Path, identity: AdHoc) -> AdHoc:
    runtime_root = get_project_home(identity.id)
    _write_root_record(
        runtime_root / "origin.json", project_root, runtime_root, if_present=_touch_stale
    )
    return AdHoc(id=identity.id, materialized=True)


def ensure_project_identity(project_root: Path) -> ProjectIdentity:
    """Ensure identity for a write path without littering an ad-hoc directory."""

    root = project_root.expanduser().resolve()
    identity = resolve_project_identity(root)
    if isinstance(identity, AdHoc):
        return _materialize_adhoc_identity(root, identity)
    if identity.id is None:
        identity = mint_committed_identity(root, "")
    if identity.id is not None:
        record_project_root(root, identity.id)
    return identity


def record_project_root(project_root: Path, project_id: str) -> None:
    """Record that this machine holds committed project *project_id* in *project_root*, once.

    Never raises: an exception here would cost the command its project root (bootstrap) or
    fail a spawn. A home that can't be written records nothing and warns; a path the record
    can't hold as text (not UTF-8) records nothing, and stays reachable by ``-C``.
    """

    root = project_root.expanduser().resolve()
    try:
        path_text = root.as_posix().encode("utf-8")
    except UnicodeEncodeError:
        return
    runtime_root = get_project_home(project_id)
    try:
        record = runtime_root / "roots" / f"{hashlib.sha256(path_text).hexdigest()[:16]}.json"
        if not record.is_file():
            _write_root_record(record, root, runtime_root)
    except OSError as exc:
        text = (
            f"meridian: could not record {root} as a folder of project {project_id}: "
            f"{exc.strerror or exc}"
        )
        warn_once(("project-root-record", root), lambda: _logger.warning(text))


def adhoc_origin_state(
    origin: RootRecord | None,
) -> tuple[Literal["gone", "shadowed", "live"], Path | None]:
    """Whether an ad-hoc project's recorded folder still holds it: ``gone`` (no record, or no
    folder), ``shadowed`` (it gained a project marker) or ``live``; and the folder."""

    if origin is None:
        return "gone", None
    path = Path(origin.path).expanduser()
    try:
        if not path.is_dir():
            return "gone", path
        if has_project_marker(path):
            return "shadowed", path
    except OSError:
        return "gone", path
    return "live", path


def _held_table(path: Path, project_id: str) -> _ProjectTable | None:
    """*path*'s ``[project]`` table when its ``meridian.toml`` gives *project_id*, else
    ``None``."""

    try:
        if not path.is_dir():
            return None
        table = _project_table(path)
        return table if _table_id(table, path / "meridian.toml") == project_id else None
    except ValueError as exc:
        text = f"meridian: {exc}"
        warn_once(("project-root-config", path), lambda: _logger.warning(text))
        return None
    except OSError:
        return None


def _current_project_is(current_root: Path, project_id: str) -> bool:
    try:
        return resolve_project_identity(current_root).id == project_id
    except (ValueError, OSError):
        return False


@dataclass(frozen=True)
class _Folders:
    """The folders this machine's records name for one project, sorted by what they are now:
    ``live`` ones hold it and are no git worktree. *tables* holds each committed live folder's
    ``[project]`` table, read once."""

    adhoc: bool
    live: list[Path]
    worktrees: list[Path]
    unusable: list[Path]
    gone: list[Path]
    tables: dict[Path, _ProjectTable] = field(default_factory=dict[Path, _ProjectTable])


def _known_folders(project_id: str) -> _Folders:
    runtime_root = get_project_home(project_id)
    if project_id.startswith(ADHOC_PROJECT_ID_PREFIX):
        state, path = adhoc_origin_state(read_model(runtime_root / "origin.json", RootRecord))
        live = (
            [path]
            if state == "live" and path is not None and _adhoc_project_id(path) == project_id
            else []
        )
        gone = [path] if path is not None and not live else []
        return _Folders(adhoc=True, live=live, worktrees=[], unusable=[], gone=gone)
    recorded = sorted(
        {
            Path(record.path)
            for entry in sorted((runtime_root / "roots").glob("*.json"))
            if (record := read_model(entry, RootRecord)) is not None
        }
    )
    tables = {
        path: table for path in recorded if (table := _held_table(path, project_id)) is not None
    }
    held = {path: git_layout(path) for path in tables}
    live = [path for path, layout in held.items() if layout in ("none", "checkout")]
    return _Folders(
        adhoc=False,
        live=live,
        worktrees=[path for path, layout in held.items() if layout == "worktree"],
        unusable=[path for path, layout in held.items() if layout == "broken"],
        gone=[path for path in recorded if path not in held],
        tables={path: tables[path] for path in live},
    )


def project_folder(project_id: str) -> Path | None:
    """The one folder on this machine that holds *project_id* and is no git worktree; ``None``
    when there is none or several. The same folder ``--project`` picks, without its errors."""

    live = _known_folders(project_id).live
    return live[0] if len(live) == 1 else None


def find_project_root(project_id: str, *, current_root: Path, machine: str) -> Path | None:
    """The folder ``--project <id>`` names on this machine: ``None`` when it is the project at
    *current_root* (nothing to install), else its one live folder that is no git worktree.

    Raises ``ProjectLookupError`` when the ID is malformed, or when no such folder or several
    are known. *machine* names this machine in the error ("this machine", or its name for a
    call from another one).
    """

    if not is_project_id_form(project_id):
        raise ProjectLookupError(
            "usage",
            f"--project {project_id!r} is no project ID: an ID is {PROJECT_ID_FORM}. "
            "Name a folder with -C <path>",
        )
    if _current_project_is(current_root, project_id):
        return None
    folders = _known_folders(project_id)
    live = folders.live
    if len(live) == 1:
        return live[0]
    if live:
        raise ProjectLookupError(
            "ambiguous",
            f"{machine} holds project {project_id} in {len(live)} folders "
            f"({', '.join(map(str, live))}): use -C <one of them>",
        )
    raise ProjectLookupError("not_found", _not_found_text(machine, project_id, folders))


_MAX_NAME_CHARS = 100


class ProjectNames:
    """Projects' display names, each read once: one instance serves one command.

    A display name is for people: it resolves nothing and need not be unique. It is read from
    the folder ``--project`` would pick, else the caller's own folder while it holds the
    project (a linked worktree's main checkout in its place when that holds the project too,
    so a worktree's folder name is never shown when git names its checkout): ``[project]
    name`` in its ``meridian.toml``, else the folder's name. A name with a control character
    in it is never shown.
    """

    def __init__(self) -> None:
        self._picked: dict[str, tuple[Path, _ProjectTable] | None] = {}
        self._names: dict[Path, str] = {}
        self._holding: dict[tuple[str, Path], bool] = {}

    def of(self, project_id: str | None, own_root: Path | None) -> str:
        """*project_id*'s name, *own_root* being the folder this row or command runs in; the
        ID itself when neither gives a folder of the project."""

        picked = self._pick(project_id)
        if picked is not None:
            root, table = picked
        elif own_root is not None and self._holds(project_id, own_root):
            main = main_checkout(own_root)
            root = main if main is not None and self._holds(project_id, main) else own_root
            table = None
        else:
            return project_id or ""
        if root not in self._names:
            if table is None:
                table = _quiet_table(root)
            config_path = root / "meridian.toml"
            name = (_table_name(table, config_path) if table is not None else None) or root.name
            self._names[root] = name if name and _name_problem(name) is None else ""
        return self._names[root] or project_id or ""

    def known(self, project_id: str) -> tuple[str, ...]:
        """Every name a person may know *project_id* by here: its display name, its ID, and the
        names of the folders that hold it or once did. For finding a project, never for
        showing one."""

        folders = _known_folders(project_id)
        paths = (*folders.live, *folders.gone)
        return tuple(
            dict.fromkeys((self.of(project_id, None), project_id, *(path.name for path in paths)))
        )

    def _holds(self, project_id: str | None, root: Path) -> bool:
        if project_id is None:
            return True
        key = (project_id, root)
        if key not in self._holding:
            self._holding[key] = _current_project_is(root, project_id)
        return self._holding[key]

    def _pick(self, project_id: str | None) -> tuple[Path, _ProjectTable] | None:
        if project_id is None or not is_project_id_form(project_id):
            return None
        if project_id not in self._picked:
            folders = _known_folders(project_id)
            live = folders.live
            self._picked[project_id] = (
                (live[0], folders.tables.get(live[0], _ProjectTable())) if len(live) == 1 else None
            )
        return self._picked[project_id]


def _quiet_table(root: Path) -> _ProjectTable | None:
    """*root*'s ``[project]`` table; a file that can't be read is left to the readers that
    fail on it."""

    try:
        return _project_table(root)
    except ValueError:
        return None


def _is_control(char: str) -> bool:
    """A character that moves or reorders what a terminal shows: a C0/C1 control, a line or
    paragraph separator, or a bidi embedding, override or isolate. Other format characters
    (a ZWJ in an emoji) stay."""

    return unicodedata.category(char) in ("Cc", "Zl", "Zp") or (
        "\u202a" <= char <= "\u202e" or "\u2066" <= char <= "\u2069"
    )


def _name_problem(name: str) -> str | None:
    if not name.strip():
        return "is empty"
    if any(_is_control(char) for char in name):
        return "contains a control character"
    if len(name) > _MAX_NAME_CHARS:
        return f"is longer than {_MAX_NAME_CHARS} characters"
    return None


def _table_name(table: _ProjectTable, config_path: Path) -> str | None:
    """The table's ``name``; ``None`` when it is unset, or unusable, which warns."""

    raw = table.name
    if raw is None:
        return None
    name = raw.strip() if isinstance(raw, str) else None
    problem = "is not a string" if name is None else _name_problem(name)
    if name is not None and problem is None:
        return name
    text = (
        f"meridian: [project] name in '{config_path.as_posix()}' {problem}; "
        "showing the folder name instead"
    )
    warn_once(("project-name", config_path), lambda: _logger.warning(text))
    return None


def _not_found_text(machine: str, project_id: str, folders: _Folders) -> str:
    worktrees, unusable, gone = folders.worktrees, folders.unusable, folders.gone
    text = f"{machine} has no known folder for project {project_id}"
    if worktrees:
        text += f"; its git worktrees, which it never picks: {', '.join(map(str, worktrees))}"
    if unusable:
        text += (
            "; folders whose .git names no git directory (a worktree whose checkout moved): "
            f"{', '.join(map(str, unusable))}"
        )
    if gone:
        text += f"; recorded folders that no longer hold it: {', '.join(map(str, gone))}"
    if folders.adhoc and gone:
        step = (
            "An ad-hoc project's ID is made from its folder's path, so a moved folder, or one "
            "that has since gained a meridian.toml, is a different project: use -C <path> or "
            "its new ID"
        )
    elif worktrees:
        step = "Use -C <one of its worktrees>"
    else:
        step = "Run `meridian spawn list -C <path>` on that machine once, or use -C <path>"
    return f"{text}. {step}"


__all__ = [
    "ADHOC_PROJECT_ID_PREFIX",
    "ADHOC_TOUCH_INTERVAL_SECONDS",
    "AdHoc",
    "Committed",
    "ProjectIdentity",
    "ProjectLookupError",
    "ProjectNames",
    "RootRecord",
    "adhoc_origin_state",
    "ensure_project_identity",
    "find_project_root",
    "generate_committed_project_id",
    "get_committed_project_id",
    "mint_committed_identity",
    "nearest_ancestor_project_marker",
    "project_folder",
    "project_identity_was_created",
    "record_project_root",
    "resolve_project_identity",
    "state_id",
]
