"""`meridian dashboard`: a read-only page over Meridian's state, served on 127.0.0.1.

Each route validates its input, calls one `lib/ops/` function and sends that function's
model as JSON. The only transformation is rendering the model's Markdown fields to HTML
(`_with_html`), because that is the security boundary: transcripts, reports and work files
are untrusted text, so raw HTML stays off and images become plain links.
"""

from __future__ import annotations

import importlib.metadata
import logging
import os
import re
import socket
import threading
import time
import webbrowser
from collections.abc import Callable
from html import escape
from pathlib import Path
from typing import TYPE_CHECKING, Annotated, Any, cast, get_args, get_origin
from urllib.parse import quote

import uvicorn
from fastapi import APIRouter, FastAPI, Query, Request, Response
from fastapi.responses import FileResponse, JSONResponse
from fastapi.staticfiles import StaticFiles
from markdown_it import MarkdownIt
from pydantic import BaseModel
from starlette.middleware.base import BaseHTTPMiddleware, RequestResponseEndpoint
from starlette.middleware.trustedhost import TrustedHostMiddleware

from meridian import __version__
from meridian.env_registry import project_scoped_env_names
from meridian.lib.platform import get_home_path
from meridian.lib.state.history_changes import HistoryCoordinationError
from meridian.lib.state.history_index import HistoryIndexIncomplete

if TYPE_CHECKING:
    from markdown_it.renderer import RendererHTML
    from markdown_it.token import Token
    from markdown_it.utils import EnvType, OptionsDict
from meridian.lib.markdown.types import MarkdownSource
from meridian.lib.ops.graph_view import GraphView, GraphWindow, graph_view
from meridian.lib.ops.live import LiveInput, live_sync
from meridian.lib.ops.session_view import SessionViewInput, session_view_sync
from meridian.lib.ops.spawn.trace import SpawnTraceInput, spawn_trace_sync
from meridian.lib.ops.spawn.tree import SpawnTreeInput, spawn_tree_sync
from meridian.lib.ops.work_views import (
    live_primaries,
    model_aliases_view,
    project_ref,
    recent_projects,
    work_catch_up_file,
    work_file,
    work_files,
    work_overview,
    work_reports,
    work_sessions_view,
)

_LOG = logging.getLogger(__name__)
_STATIC = Path(__file__).with_name("static")
_LIVE_TTL_SECS = 3.0
_SPAWN_REF = re.compile(r"^[cp]\d+$")
_HEADERS = {
    "Content-Security-Policy": (
        "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
    ),
    "X-Content-Type-Options": "nosniff",
    "Referrer-Policy": "no-referrer",
}
_WORK_PAGE_HEADERS = {
    # Enforces an opaque sandbox origin even when opened directly in a new tab (`Open ↗`),
    # so agent-authored pages can never read `/api/*` or dashboard storage.
    # `unsafe-eval` is required by bundled graph layout engines (`elk.bundled.js`).
    "Content-Security-Policy": (
        "sandbox allow-scripts allow-downloads; "
        "default-src 'self'; script-src 'self' 'unsafe-eval'; style-src 'self' 'unsafe-inline'; "
        "img-src 'self' data: blob:; font-src 'self' data:; frame-ancestors 'self'; "
        "base-uri 'self'; form-action 'none'; connect-src 'self'"
    ),
    "X-Content-Type-Options": "nosniff",
    "Referrer-Policy": "no-referrer",
}


# Markdown


def _image_as_link(
    self: RendererHTML, tokens: list[Token], idx: int, options: OptionsDict, env: EnvType
) -> str:
    """An image renders as a link to it, so a page never fetches a remote URL by itself."""

    token = tokens[idx]
    src = str(token.attrGet("src") or "")
    alt = self.renderInlineAsText(token.children or [], options, env) or src
    return f'<a href="{escape(src)}">{escape(alt)}</a>'


def _markdown() -> MarkdownIt:
    md = MarkdownIt("commonmark", {"html": False}).enable(["table", "strikethrough"])
    md.add_render_rule("image", _image_as_link)
    return md


_MD = _markdown()


def render_markdown(text: str) -> str:
    return _MD.render(text)


def _is_markdown(annotation: Any) -> bool:
    if get_origin(annotation) is Annotated:
        return any(isinstance(item, MarkdownSource) for item in get_args(annotation)[1:])
    return any(_is_markdown(arg) for arg in get_args(annotation))


def _with_html(value: object, data: object) -> object:
    """``data`` (``value`` dumped as JSON) with each Markdown field rendered to HTML."""

    if isinstance(value, BaseModel) and isinstance(data, dict):
        fields = cast("dict[str, object]", data)  # model_dump keys are field names
        for name, field in type(value).model_fields.items():
            key = field.alias or name
            if key not in fields:
                continue
            dumped = fields[key]
            if isinstance(dumped, str) and (
                any(isinstance(item, MarkdownSource) for item in field.metadata)
                or _is_markdown(field.annotation)
            ):
                fields[key] = render_markdown(dumped)
            else:
                fields[key] = _with_html(getattr(value, name), dumped)
        return fields
    if isinstance(value, (list, tuple)) and isinstance(data, list):
        items = cast("tuple[object, ...]", value)
        return [
            _with_html(item, dumped)
            for item, dumped in zip(items, cast("list[object]", data), strict=False)
        ]
    return data


def _send(model: BaseModel) -> JSONResponse:
    return JSONResponse(_with_html(model, model.model_dump(mode="json")))


# Shared reads


class _Shared[T]:
    """A read computed at most once per ``ttl`` and shared by every request in that time."""

    def __init__(self, compute: Callable[[], T], ttl: float) -> None:
        self._compute = compute
        self._ttl = ttl
        self._lock = threading.Lock()
        self._at = float("-inf")
        self._value: T | None = None

    def get(self) -> T:
        with self._lock:
            if self._value is None or time.monotonic() - self._at > self._ttl:
                self._value = self._compute()
                self._at = time.monotonic()
            return self._value


# Several open tabs poll `meridian live`'s listing; they share one read of it.
_live = _Shared(lambda: live_sync(LiveInput()).listing, _LIVE_TTL_SECS)
_primaries = _Shared(lambda: live_primaries(_live.get()), _LIVE_TTL_SECS)
_overview_all = _Shared(lambda: work_overview(None, _live.get()), 4.0)
_model_aliases = _Shared(model_aliases_view, 60.0)
_graph_cache: dict[
    tuple[str, GraphWindow, str | None, str | None, tuple[tuple[str, int], ...]],
    tuple[float, GraphView],
] = {}
_graph_lock = threading.Lock()
_GRAPH_TTL_SECS = 4.0


def _installed_version() -> str | None:
    try:
        return importlib.metadata.version("meridian-cli")
    except importlib.metadata.PackageNotFoundError:
        return None


async def _guard(request: Request, call_next: RequestResponseEndpoint) -> Response:
    if request.method not in ("GET", "HEAD"):
        response: Response = JSONResponse({"error": "The dashboard only reads."}, 405)
    else:
        try:
            response = await call_next(request)
        except Exception:
            # Caught here, not by Starlette's outermost handler, so the response still
            # carries the headers below; the restart notice matters most when reads fail.
            _LOG.exception("%s %s failed", request.method, request.url.path)
            response = JSONResponse({"error": "The dashboard failed to read this."}, 500)
    if request.url.path.startswith("/work-pages/"):
        response.headers.update(_WORK_PAGE_HEADERS)
    else:
        response.headers.update(_HEADERS)
    # The page and its script revalidate (ETag), so a restarted, upgraded server's page loads.
    response.headers["Cache-Control"] = "no-cache"
    if request.url.path.startswith("/api/"):
        response.headers["Cache-Control"] = "no-store"
        installed = _installed_version()
        if installed is not None and installed != __version__:
            # An older process can't read what a newer build writes: the page asks for a restart.
            response.headers["X-Meridian-Installed"] = installed
    return response


def _not_found(_request: Request, exc: Exception) -> Response:
    return JSONResponse({"error": str(exc).strip("'\"")}, 404)


def _bad_request(_request: Request, exc: Exception) -> Response:
    return JSONResponse({"error": str(exc)}, 400)


def _index_unavailable(_request: Request, exc: Exception) -> Response:
    """A project's history index that is mid-rebuild, or was written by a newer build."""

    return JSONResponse({"error": str(exc)}, 503)


# Routes

router = APIRouter()


@router.get("/", include_in_schema=False)
def page() -> FileResponse:
    return FileResponse(_STATIC / "index.html")


@router.get("/api/version")
def version() -> dict[str, str | None]:
    return {"running": __version__, "installed": _installed_version()}


@router.get("/api/projects")
def projects() -> JSONResponse:
    return _send(recent_projects())


@router.get("/api/model-aliases")
def model_aliases() -> JSONResponse:
    return _send(_model_aliases.get())


@router.get("/api/work")
def overview(project: str = "all") -> JSONResponse:
    if project == "all":
        return _send(_overview_all.get())
    return _send(work_overview(project, _live.get()))


@router.get("/api/work/sessions")
def sessions(project: str, work: str | None = None) -> JSONResponse:
    return _send(work_sessions_view(project, work or None, _live.get()))


@router.get("/api/work/files")
def files(project: str, work: str) -> JSONResponse:
    return _send(work_files(project, work))


@router.get("/api/work/file")
def file(project: str, work: str, path: str) -> JSONResponse:
    return _send(work_file(project, work, path))


@router.get("/work-pages/{project}/{work}/{path:path}", include_in_schema=False)
def work_page_asset(project: str, work: str, path: str) -> FileResponse:
    target, media_type = work_catch_up_file(project, work, path)
    return FileResponse(target, media_type=media_type)


@router.get("/api/work/reports")
def reports(project: str, work: str) -> JSONResponse:
    return _send(work_reports(project, work))


@router.get("/api/live")
def live() -> JSONResponse:
    return _send(_primaries.get())


@router.get("/api/graph")
def graph(
    project: str = "all",
    window: GraphWindow = "live",
    work: str | None = None,
    ref: str | None = None,
    expand: str | None = None,
) -> JSONResponse:
    if ref is not None and not _SPAWN_REF.match(ref):
        raise ValueError(f"{ref!r} is no chat or spawn ID.")
    expanded_map: dict[str, int] = {}
    for raw in (expand or "").split(","):
        part = raw.strip()
        if not part:
            continue
        if ":" in part:
            sid, raw_count = part.split(":", 1)
            sid = sid.strip()
            try:
                count = max(1, min(200, int(raw_count)))
            except ValueError:
                continue
        else:
            sid, count = part, 8
        if _SPAWN_REF.match(sid):
            expanded_map[sid] = count
    expanded_key = tuple(sorted(expanded_map.items()))
    key = (project, window, work or None, ref or None, expanded_key)
    now = time.monotonic()
    with _graph_lock:
        cached = _graph_cache.get(key)
        if cached is not None and now - cached[0] < _GRAPH_TTL_SECS:
            return _send(cached[1])
        listing = _live.get()
        value = graph_view(
            project_id=None if project == "all" else project,
            window=window,
            listing=listing,
            work_id=work or None,
            ref=ref or None,
            expanded=expanded_map,
            primaries=_primaries.get().primaries,
        )
        if len(_graph_cache) >= 32:
            _graph_cache.clear()
        _graph_cache[key] = (time.monotonic(), value)
    return _send(value)


@router.get("/api/tree")
def tree(
    project: str,
    ref: str,
    work: str | None = None,
    depth: Annotated[int, Query(ge=1, le=50)] = 1,
) -> JSONResponse:
    if not _SPAWN_REF.match(ref):
        raise ValueError(f"{ref!r} is no chat or spawn ID.")
    folder = project_ref(project, work or None).folder
    return _send(
        spawn_tree_sync(
            SpawnTreeInput(ref=ref, work=work or None, depth=depth, project_root=folder)
        )
    )


@router.get("/api/trace")
def trace(project: str, work: str) -> JSONResponse:
    folder = project_ref(project, work).folder
    return _send(spawn_trace_sync(SpawnTraceInput(work=work, project_root=folder)))


@router.get("/api/session")
def session(
    project: str,
    ref: str,
    mode: str = "triage",
    before: Annotated[int | None, Query(ge=0)] = None,
    limit: Annotated[int | None, Query(ge=1, le=50)] = None,
) -> JSONResponse:
    if not _SPAWN_REF.match(ref):
        raise ValueError(f"{ref!r} is no chat or spawn ID.")
    if mode not in ("triage", "full"):
        raise ValueError("mode is triage or full.")
    folder = project_ref(project).folder
    return _send(
        session_view_sync(
            SessionViewInput(
                ref=ref,
                full=mode == "full",
                before=before,
                limit=limit,
                project_root=folder,
            )
        )
    )


def create_app() -> FastAPI:
    # Plain `def` routes run on worker threads; each builds its read objects fresh, since
    # Meridian's (history index, project names, idle store) are made for one command each.
    app = FastAPI(docs_url=None, redoc_url=None, openapi_url=None)
    app.include_router(router)
    app.mount("/static", StaticFiles(directory=_STATIC), name="static")
    app.add_exception_handler(LookupError, _not_found)
    app.add_exception_handler(ValueError, _bad_request)
    app.add_exception_handler(HistoryIndexIncomplete, _index_unavailable)
    app.add_exception_handler(HistoryCoordinationError, _index_unavailable)
    app.add_middleware(BaseHTTPMiddleware, dispatch=_guard)
    # Added last so it runs first: a page on another site that rebinds its name to
    # 127.0.0.1 sends its own Host and is refused. Any port passes, so a tunnel that
    # forwards to another local port still works.
    app.add_middleware(TrustedHostMiddleware, allowed_hosts=["localhost", "127.0.0.1"])
    return app


def bind(port: int) -> socket.socket:
    """A listening socket on 127.0.0.1; ``port`` 0 takes a free one."""

    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    try:
        sock.bind(("127.0.0.1", port))
    except OSError as exc:
        sock.close()
        raise ValueError(
            f"Port {port} on 127.0.0.1 is taken: a dashboard may already run there. "
            "Open it, or pass --port 0 for a free port."
        ) from exc
    sock.listen(64)
    return sock


def serve(sock: socket.socket) -> None:
    """Serve the dashboard on ``sock`` until interrupted."""

    config = uvicorn.Config(create_app(), log_level="warning", access_log=False, lifespan="off")
    uvicorn.Server(config).run(sockets=[sock])


def run(*, port: int, open_browser: bool, project_id: str | None) -> None:
    """Bind, print the URL, and serve until interrupted.

    The server reads every project as no session's caller: it drops the variables that
    name a session or project, and runs from the home directory, so the commands it prints
    each carry ``-C`` with their project.
    """

    for name in [*project_scoped_env_names(os.environ), "MERIDIAN_PROJECT_DIR"]:
        os.environ.pop(name, None)
    os.chdir(get_home_path())
    sock = bind(port)
    host, bound = sock.getsockname()[:2]
    url = f"http://{host}:{bound}/"
    if project_id:
        url += f"#project={quote(project_id, safe='')}"
    print(f"Meridian dashboard on {url}  (it only reads; Ctrl+C stops it)", flush=True)
    if open_browser:
        webbrowser.open(url)
    serve(sock)


__all__ = ["bind", "create_app", "render_markdown", "router", "run", "serve"]
