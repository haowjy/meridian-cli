"""OpenCode 2.x harness connection (session API + ``/api/event`` stream).

OpenCode 2 replaced the 1.x JSON routes with a versioned ``/api`` surface and
moved the terminal signal from ``session.idle`` to
``session.execution.succeeded`` / ``.failed`` / ``.interrupted``. The server also
requires basic auth (``opencode:<password>``), printing the password on stdout at
startup.

This transport subclasses the frozen 1.x connection to reuse its process
lifecycle, liveness policy, retry classification, and SSE framing. It overrides
the API surface, auth, payload shapes, resume model switch, and event-envelope
normalization. Verified against OpenCode 2.0.6.
"""

from __future__ import annotations

import asyncio
import contextlib
import json
import logging
import re
import time
from collections.abc import Mapping
from dataclasses import replace
from typing import ClassVar, cast
from urllib.parse import quote

import aiohttp

from meridian.lib.core.types import HarnessId
from meridian.lib.harness.bundle import project_managed_primary_backend_command
from meridian.lib.harness.connections.base import (
    RUNTIME_REQUEST_CANCELLED,
    RUNTIME_REQUEST_OPENED,
    RUNTIME_REQUEST_RESOLVED,
    ConnectionCapabilities,
    ConnectionConfig,
    ObserverEndpoint,
    RawHarnessEvent,
    ServerRequestHandler,
)
from meridian.lib.harness.connections.managed_backend import (
    ManagedBackendConfig,
    launch_managed_backend,
)
from meridian.lib.harness.connections.opencode_http import (
    OpenCodeV1Connection,
    SessionNotReadyError,
    find_free_port,
    map_approval_decision,
    permission_liveness_key,
    summarize_body,
)
from meridian.lib.harness.opencode_backend import v2_active_sessions, v2_session_running
from meridian.lib.harness.projections.project_opencode_streaming import (
    project_opencode_model,
    project_opencode_spec_to_session_payload,
)
from meridian.lib.harness.projections.projection_errors import HarnessCapabilityMismatch
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.telemetry.lifecycle import StartupPhase
from meridian.lib.utils.json_shapes import json_object

logger = logging.getLogger(__name__)

_SERVER_PASSWORD_RE = re.compile(r"server password (\S+)")

_V2_OUTCOME_EVENTS: dict[str, str] = {
    "succeeded": "session.execution.succeeded",
    "failed": "session.execution.failed",
    "interrupted": "session.execution.interrupted",
}

_RECONCILE_TIMEOUT_SECONDS = 5.0
# Stopping everything takes under 0.1 s (2.6.7), unless the server hangs.
_REST_LIMIT_SECONDS = 5.0
_REST_POLL_SECONDS = 0.02

# A form is the question tool's dialog. It ends with ``form.replied`` (answered) or
# ``form.cancelled`` (dismissed).
_FORM_CLOSED_EVENTS: dict[str, str] = {
    "form.replied": "accept",
    "form.cancelled": "reject",
}


def _v2_session_id(body: object | None) -> str | None:

    if not isinstance(body, Mapping):
        return None
    mapping = cast("Mapping[str, object]", body)
    data = mapping.get("data")
    candidates: list[Mapping[str, object]] = []
    if isinstance(data, Mapping):
        candidates.append(cast("Mapping[str, object]", data))
    candidates.append(mapping)
    for candidate in candidates:
        value = candidate.get("id")
        if isinstance(value, str) and value.strip():
            return value.strip()
    return None


def _v2_session_data(body: object | None) -> Mapping[str, object] | None:

    if not isinstance(body, Mapping):
        return None
    mapping = cast("Mapping[str, object]", body)
    data = mapping.get("data")
    if isinstance(data, Mapping):
        return cast("Mapping[str, object]", data)
    return mapping


def v2_session_idle_marker(body: object | None) -> tuple[str | None, float | None]:

    data = _v2_session_data(body)
    if data is None:
        return None, None
    raw_outcome = data.get("outcome") or data.get("idle_outcome")
    outcome = raw_outcome if isinstance(raw_outcome, str) else None
    time_block = data.get("time")
    raw_idle = (
        cast("Mapping[str, object]", time_block).get("idle")
        if isinstance(time_block, Mapping)
        else None
    )
    if isinstance(raw_idle, bool) or not isinstance(raw_idle, (int, float)):
        return outcome, None
    return outcome, float(raw_idle)


async def _drain_stream(stream: asyncio.StreamReader) -> None:
    """Keep the child's stdout pipe from filling after the handshake."""

    try:
        while await stream.read(4096):
            pass
    except asyncio.CancelledError:
        raise
    except Exception:  # pipe closed during teardown
        return


class OpenCodeV2Connection(OpenCodeV1Connection):
    """Bidirectional OpenCode 2.x connection over the ``/api`` server surface."""

    _CAPABILITIES: ClassVar[ConnectionCapabilities] = replace(
        OpenCodeV1Connection._CAPABILITIES,
        runtime_model_switch=True,
    )
    _HEALTH_PATHS: ClassVar[tuple[str, ...]] = ("/api/info",)
    _CREATE_SESSION_PATH: ClassVar[str] = "/api/session"
    _MESSAGE_PATH_TEMPLATES: ClassVar[tuple[str, ...]] = ("/api/session/{session_id}/prompt",)
    _EVENT_PATHS: ClassVar[tuple[str, ...]] = ("/api/event",)
    _CANCEL_PATH_TEMPLATES: ClassVar[tuple[str, ...]] = ("/api/session/{session_id}/interrupt",)
    _CANCEL_PAYLOAD_VARIANTS: ClassVar[tuple[dict[str, object], ...]] = ({},)
    # 2.x answers the stall probe from the active-session listing instead of the
    # 1.x status map, and encodes the session id differently in the response.
    _SESSION_RUNNING_PROBE_PATH: ClassVar[str] = "/api/session/active"

    def __init__(self, request_handler: ServerRequestHandler | None = None) -> None:
        super().__init__(request_handler)
        self._server_password: str | None = None
        self._stdout_drain_task: asyncio.Task[None] | None = None
        self._initial_prompt_posted_at: float | None = None
        self._subscribed_stream: aiohttp.ClientResponse | None = None
        # Open question forms: the person answers them in the TUI, never Meridian.
        self._open_forms: set[str] = set()
        self._location_directory: str | None = None

    @property
    def observer_endpoint(self) -> ObserverEndpoint | None:
        """V2 attaches with a bare TUI pointed at ``--server`` and the printed password.

        2.x dropped the ``attach`` subcommand; the TUI (or ``mini``) connects to
        an explicit server and authenticates with ``OPENCODE_PASSWORD`` in its
        environment (URL userinfo and ``--password`` are not supported). The
        password is process-local and only flows into the TUI child env.
        """

        endpoint = super().observer_endpoint
        if endpoint is None:
            return None
        client_env: dict[str, str] = {}
        if self._server_password:
            client_env["OPENCODE_PASSWORD"] = self._server_password
        return replace(endpoint, attach_style="server", client_env=client_env)

    async def _launch_process(self, config: ConnectionConfig, spec: ResolvedLaunchSpec) -> None:
        host = config.ws_bind_host or "127.0.0.1"
        port = config.ws_port if config.ws_port > 0 else find_free_port(host)
        self._base_url = f"http://{host}:{port}"
        command = project_managed_primary_backend_command(
            self.harness_id,
            spec,
            host=host,
            port=port,
        )
        launch = config.launch
        self._stderr_log_path = launch.stderr_log
        self._stderr_handle = self._stderr_log_path.open("ab")
        self._stderr_read_offset = self._stderr_handle.tell()
        handle = await launch_managed_backend(
            ManagedBackendConfig(
                launch=launch,
                harness_id=self.harness_id,
                command=tuple(command),
                cwd=config.control_root,
                env=config.child_env,
                grace_seconds=self._STOP_GRACE_SECONDS,
            ),
            stderr=self._stderr_handle,
            stdout=asyncio.subprocess.PIPE,
        )
        self._process = handle.process
        self._scope_handle = handle.scope_handle

    async def _wait_for_ready(self, *, timeout_seconds: float) -> None:
        await self._await_server_password(timeout_seconds)
        await super()._wait_for_ready(timeout_seconds=timeout_seconds)

    async def _await_server_password(self, timeout_seconds: float) -> None:
        if self._server_password:
            return
        process = self._process
        stream = process.stdout if process is not None else None
        if process is None or stream is None:
            raise RuntimeError("OpenCode V2 server stdout was not captured")
        deadline = time.monotonic() + max(timeout_seconds, 0.1)
        while True:
            if self._process_exited():
                raise self._startup_exit_exception()
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(
                    "OpenCode V2 server did not print its password within the readiness budget"
                )
            try:
                line = await asyncio.wait_for(stream.readline(), timeout=remaining)
            except TimeoutError as exc:
                raise TimeoutError(
                    "OpenCode V2 server did not print its password within the readiness budget"
                ) from exc
            if not line:
                # EOF usually means the server is exiting: its stderr says why, once it's reaped.
                with contextlib.suppress(TimeoutError):
                    await asyncio.wait_for(process.wait(), max(0.1, deadline - time.monotonic()))
                    raise self._startup_exit_exception()
                raise RuntimeError("OpenCode V2 server closed stdout before printing its password")
            match = _SERVER_PASSWORD_RE.search(line.decode("utf-8", errors="replace"))
            if match:
                self._server_password = match.group(1)
                self._stdout_drain_task = asyncio.create_task(_drain_stream(stream))
                return

    async def _ensure_http_client(self) -> aiohttp.ClientSession:
        if self._client is not None:
            return self._client
        timeout = aiohttp.ClientTimeout(total=None)
        self._client = aiohttp.ClientSession(
            timeout=timeout,
            auth=aiohttp.BasicAuth("opencode", self._server_password or ""),
        )
        return self._client

    async def _validate_selected_model(self, model: str) -> None:
        # V2 resolves the model from the session (set at create or via /model);
        # there is no V1-style provider/config inspection to run.
        _ = model

    async def _create_session(self, spec: ResolvedLaunchSpec) -> str:
        self._emit_startup_phase(StartupPhase.INITIALIZING_SESSION)

        if spec.continue_fork:
            raise HarnessCapabilityMismatch(
                "OpenCode V2 cannot express continue_fork over the session API."
            )

        continue_session_id = (spec.continue_session_id or "").strip()
        if continue_session_id:
            status, body, _ = await self._get_json(f"/api/session/{continue_session_id}")
            if status in self._SUCCESS_STATUSES:
                session_id = _v2_session_id(body)
                if session_id and session_id.strip() == continue_session_id:
                    # A resumed session keeps its stored agent and model; ``default_agent``
                    # only covers sessions with none, so select Meridian's agent here.
                    if spec.agent_name:
                        await self._switch_session_agent(continue_session_id, spec.agent_name)
                    if spec.model:
                        await self._switch_session_model(continue_session_id, spec.model)
                    return continue_session_id
                raise RuntimeError(
                    "OpenCode V2 session resume: GET returned mismatched id "
                    f"(expected={continue_session_id}, got={session_id})"
                )
            if status in self._PATH_RETRY_STATUSES:
                raise SessionNotReadyError(
                    f"OpenCode V2 session resume: session {continue_session_id} not yet "
                    f"loaded (status={status})"
                )
            raise RuntimeError(f"OpenCode V2 session resume: GET failed with status={status}")

        payload = project_opencode_spec_to_session_payload(spec)
        status, body, content_type = await self._post_json(self._CREATE_SESSION_PATH, payload)
        if status in self._SUCCESS_STATUSES:
            if "text/html" in content_type:
                raise RuntimeError(
                    "OpenCode V2 session creation returned an HTML fallback: "
                    f"status={status} content_type={content_type}"
                )
            session_id = _v2_session_id(body)
            if session_id is None:
                raise RuntimeError(
                    "OpenCode V2 session creation response missing session id: "
                    f"{summarize_body(body)}"
                )
            return session_id
        if status in self._PATH_RETRY_STATUSES:
            raise SessionNotReadyError(f"OpenCode V2 session endpoint unavailable: status={status}")
        raise RuntimeError(
            f"OpenCode V2 session create rejected payload: status={status} "
            f"body={summarize_body(body)}"
        )

    async def _switch_session_agent(self, session_id: str, agent: str) -> None:

        await self._post_session_switch(session_id, "agent", {"agent": agent})

    async def _switch_session_model(self, session_id: str, model: str) -> None:
        """Apply the resolved model to a resumed session.

        The server resets the variant to default when omitted.
        """

        projected = project_opencode_model(model, id_field="id")
        if projected is not None:
            await self._post_session_switch(session_id, "model", {"model": projected})

    async def _post_session_switch(
        self, session_id: str, route: str, payload: dict[str, object]
    ) -> None:
        # Unknown routes fall through to an SPA ``200 text/html`` response, so success
        # requires a non-HTML content type.
        status, body, content_type = await self._post_json(
            f"/api/session/{session_id}/{route}",
            payload,
            skip_body_on_statuses=self._SUCCESS_STATUSES,
        )
        if status in self._SUCCESS_STATUSES and "text/html" not in content_type:
            return
        raise HarnessCapabilityMismatch(
            f"OpenCode V2 session {route} switch failed: "
            f"status={status} body={summarize_body(body)}"
        )

    async def _post_session_message(
        self,
        text: str,
        *,
        fresh: bool = False,
        model: str | None = None,
    ) -> None:
        _ = fresh, model
        if self._initial_prompt_posted_at is None:
            self._initial_prompt_posted_at = time.time()
        await self._post_session_action(
            path_templates=self._MESSAGE_PATH_TEMPLATES,
            payload_variants=({"text": text},),
            accepted_statuses=self._SUCCESS_STATUSES,
        )

    def _accepted(self, status: int, content_type: str, accepted_statuses: frozenset[int]) -> bool:
        # Unknown routes fall through to the SPA ``200 text/html`` handler, which would
        # otherwise masquerade as a delivery and silently drop the prompt.
        return super()._accepted(status, content_type, accepted_statuses) and (
            "text/html" not in content_type
        )

    async def respond_request(
        self,
        request_id: str,
        decision: str,
        payload: dict[str, object] | None = None,
    ) -> None:
        if request_id not in self._pending_requests:
            raise ValueError(f"No pending OpenCode permission request: {request_id}")
        session_id = self._pending_requests[request_id] or (self._session_id or "")
        if not session_id:
            raise ValueError(f"No pending OpenCode permission request: {request_id}")
        # OpenCode 2.0.29 reads ``decision`` (once/always/reject); ``reply`` is rejected with
        # a 400, which left the request pending and the spawn waiting.
        body: dict[str, object] = {"decision": map_approval_decision(decision, payload)}
        message = payload.get("message") if payload is not None else None
        if isinstance(message, str) and message.strip():
            body["message"] = message
        status, response_body, content_type = await self._post_json(
            f"/api/session/{session_id}/permission/{request_id}/reply",
            body,
            skip_body_on_statuses=self._SUCCESS_STATUSES,
        )
        # Unknown routes fall through to the SPA ``200 text/html`` handler, which
        # would otherwise masquerade as an accepted reply.
        if status not in self._SUCCESS_STATUSES or "text/html" in content_type:
            raise RuntimeError(
                f"OpenCode V2 permission reply failed: status={status} "
                f"body={summarize_body(response_body)}"
            )
        self._pending_requests.pop(request_id, None)
        self._liveness.signal_request_resolved(permission_liveness_key(request_id))
        await self._notify_request_resolved(
            request_id,
            resolution={"decision": decision, **(payload or {})},
        )

    def _event_from_json_line(
        self,
        json_text: str,
        *,
        raw_text: str,
        event_type_hint: str | None = None,
    ) -> RawHarnessEvent | None:
        try:
            parsed = json.loads(json_text)
        except json.JSONDecodeError:
            logger.warning("Skipping malformed OpenCode V2 stream line: %s", raw_text)
            return None

        if not isinstance(parsed, dict):
            return RawHarnessEvent(
                event_type="unknown",
                payload={"value": cast("object", parsed)},
                harness_id=HarnessId.OPENCODE.value,
                raw_text=raw_text,
            )

        envelope = cast("dict[str, object]", parsed)
        data = envelope.get("data")
        flat: dict[str, object] = (
            dict(cast("Mapping[str, object]", data)) if isinstance(data, Mapping) else {}
        )
        envelope_id = envelope.get("id")
        if "id" not in flat and isinstance(envelope_id, str):
            flat["id"] = envelope_id
        durable = envelope.get("durable")
        if isinstance(durable, Mapping):
            aggregate = cast("Mapping[str, object]", durable).get("aggregateID")
            if isinstance(aggregate, str) and aggregate.strip():
                flat.setdefault("sessionID", aggregate)

        raw_type = envelope.get("type", event_type_hint or "unknown")
        event_type = raw_type if isinstance(raw_type, str) else "unknown"
        flat["type"] = event_type
        return RawHarnessEvent(
            event_type=event_type,
            payload=flat,
            harness_id=HarnessId.OPENCODE.value,
            raw_text=raw_text,
        )

    def _created_session_ids(self, payload: dict[str, object]) -> tuple[str | None, str | None]:
        # ``_event_from_json_line`` flattened ``data`` into the payload.
        session_id, parent_id = payload.get("sessionID"), payload.get("parentID")
        return (
            session_id if isinstance(session_id, str) else None,
            parent_id if isinstance(parent_id, str) and parent_id else None,
        )

    def _note_tui_session(self, event: RawHarnessEvent) -> None:
        """Also latch on the human's fork and on input to a session this run never saw.

        ``session.forked`` carries the new session's id (only the fork API and the
        TUI's Fork session emit it; subagents arrive as ``session.created`` with a
        parent). ``session.inbox.enqueued`` names the session receiving input, so an
        id that is neither ours nor a recorded child means the human is elsewhere,
        which also covers ``ctrl+x l`` to an existing session once they type. A child
        whose ``session.created`` fell in a reconnect gap reads as a move: the
        refusal stays honest.
        """
        if (
            self._primary_observer_mode
            and not self._tui_left_session
            and event.event_type in {"session.forked", "session.inbox.enqueued"}
        ):
            session_id = event.payload.get("sessionID")
            if (
                isinstance(session_id, str)
                and session_id != self._session_id
                and (
                    event.event_type == "session.forked"
                    or session_id not in self._child_session_ids
                )
            ):
                self._latch_tui_left(session_id, event.event_type)
            return
        super()._note_tui_session(event)

    async def _dispatch_inbound_event(self, event: RawHarnessEvent) -> bool:
        """Also surface each question form as a runtime request, open until it closes.

        The form's own events still reach subscribers. Forms skip the request
        handler: the person answers them in the TUI, and a reply from Meridian is
        not one the handler could make.
        """

        if event.event_type == "form.created":
            form = json_object(event.payload.get("form"))
            form_id = form.get("id") if form is not None else None
            if form is not None and isinstance(form_id, str) and form_id not in self._open_forms:
                self._open_forms.add(form_id)
                await self._inject_form_event(
                    RUNTIME_REQUEST_OPENED, form_id, {"params": dict(form)}
                )
        decision = _FORM_CLOSED_EVENTS.get(event.event_type)
        if decision is not None:
            await self._close_form(
                event.payload.get("id"), RUNTIME_REQUEST_RESOLVED, {"decision": decision}
            )
        return await super()._dispatch_inbound_event(event)

    async def _close_form(
        self, form_id: object, event_type: str, fields: dict[str, object]
    ) -> None:
        if isinstance(form_id, str) and form_id in self._open_forms:
            self._open_forms.discard(form_id)
            await self._inject_form_event(event_type, form_id, fields)

    async def _inject_form_event(
        self, event_type: str, form_id: str, fields: dict[str, object]
    ) -> None:
        await self.inject_runtime_event(
            RawHarnessEvent(
                event_type=event_type,
                payload={
                    "request_id": form_id,
                    "request_type": "user_input",
                    "method": "form.created",
                    **fields,
                },
                harness_id=HarnessId.OPENCODE.value,
                raw_text=None,
            )
        )

    async def _after_stream_reopened(self) -> None:
        """Close the asks and forms answered while the stream was closed.

        The stream is live-only, so their replies never arrive. When the server
        can't say what is still open, all of them close: a request that stays open
        for good keeps the primary reading ``waiting`` and stops stall detection.
        """

        if not self._pending_requests and not self._open_forms:
            return
        still_open = await self._list_open_asks()
        gone_forms = [
            form_id
            for form_id in self._open_forms
            if still_open is None or form_id not in still_open
        ]
        await self._clear_stale_pending_requests(
            reason="stream_reconnected",
            request_ids=None if still_open is None else set(self._pending_requests) - still_open,
        )
        for form_id in gone_forms:
            await self._close_form(
                form_id, RUNTIME_REQUEST_CANCELLED, {"reason": "stream_reconnected"}
            )

    async def _list_open_asks(self) -> set[str] | None:
        """Ids of the permission asks and forms the server holds open, None if unknown.

        Both listings are per location, so they include the asks of subagents.
        """

        try:
            if self._location_directory is None:
                session_id = quote(self._session_id or "", safe="")
                status, body, _ = await self._get_json(
                    f"/api/session/{session_id}", timeout=_RECONCILE_TIMEOUT_SECONDS
                )
                session = _v2_session_data(body) if status in self._SUCCESS_STATUSES else None
                location = json_object(session.get("location")) if session is not None else None
                directory = location.get("directory") if location is not None else None
                if not isinstance(directory, str) or not directory:
                    raise ValueError("session has no location")
                self._location_directory = directory
            query = f"location%5Bdirectory%5D={quote(self._location_directory, safe='')}"
            still_open: set[str] = set()
            for path in ("/api/permission/request", "/api/form"):
                status, body, _ = await self._get_json(
                    f"{path}?{query}", timeout=_RECONCILE_TIMEOUT_SECONDS
                )
                listing = json_object(body) if status in self._SUCCESS_STATUSES else None
                rows = listing.get("data") if listing is not None else None
                if not isinstance(rows, list):
                    raise ValueError(f"{path} answered {status} without a data array")
                for raw_row in cast("list[object]", rows):
                    row = json_object(raw_row)
                    row_id = row.get("id") if row is not None else None
                    if isinstance(row_id, str):
                        still_open.add(row_id)
            return still_open
        except (TimeoutError, OSError, aiohttp.ClientError, ValueError) as exc:
            logger.warning(
                "OpenCode open asks not re-checked after a stream reconnect; closing them: %s: %s",
                type(exc).__name__,
                exc,
            )
            return None

    async def _subscribe_before_prompt(self) -> None:
        # ``/api/event`` is live-only: a turn that ends before the drain attaches
        # would lose its text, and ``events()`` must stay open for a held child.
        self._subscribed_stream = await self._open_event_stream()

    async def _open_event_stream(self) -> aiohttp.ClientResponse:
        stream, self._subscribed_stream = self._subscribed_stream, None
        return stream if stream is not None else await super()._open_event_stream()

    async def _reconcile_on_stall(self) -> RawHarnessEvent | None:
        """Read the durable outcome when the live stream goes silent.

        The stream is live-only, so a terminal sent while it was dropped never
        arrives, and the connection would otherwise declare a stall. Accept the
        outcome only when the session went idle at/after the prompt was posted.
        """

        if self._initial_prompt_posted_at is None:
            return None
        if self._state not in ("connected", "stopping"):
            return None
        session_id = self._session_id
        if not session_id:
            return None
        try:
            status, body, _ = await self._get_json(
                f"/api/session/{session_id}",
                timeout=_RECONCILE_TIMEOUT_SECONDS,
            )
        except Exception:
            return None
        if status not in self._SUCCESS_STATUSES:
            return None
        outcome, idle_ms = v2_session_idle_marker(body)
        if not isinstance(outcome, str) or not outcome.strip():
            return None
        # ``time.updated`` is bumped by the prompt POST itself, so it cannot
        # distinguish this turn from a previous one on resume. ``time.idle`` is
        # the turn-end marker, so require it to fall at/after our prompt. A stale
        # outcome from a prior turn has an older idle stamp and is skipped.
        if idle_ms is None:
            return None
        # Strict: the turn must have ended at/after our prompt was posted. A
        # tolerance window lets a prior turn that ended within it on a fast
        # resume be mistaken for this turn and terminate the spawn early.
        if idle_ms < self._initial_prompt_posted_at * 1000.0:
            return None
        event_type = _V2_OUTCOME_EVENTS.get(outcome.strip().lower())
        if event_type is None:
            return None
        payload: dict[str, object] = {
            "type": event_type,
            "sessionID": session_id,
            "reconciled": True,
        }
        if event_type == "session.execution.failed":
            payload["error"] = "opencode_session_failed"
        logger.info(
            "Reconciled missed OpenCode V2 terminal from session outcome",
            extra={"session_id": session_id, "outcome": outcome},
        )
        return RawHarnessEvent(
            event_type=event_type,
            payload=payload,
            harness_id=HarnessId.OPENCODE.value,
            raw_text=None,
        )

    def _session_running_from_status(self, payload: object, session_id: str) -> bool:

        return v2_session_running(payload, session_id)

    async def _bring_to_rest(self) -> None:
        """Stop everything that runs in the server, so that nothing is left to resume.

        OpenCode marks a session in its database while it executes, and an execution that
        ends with its server keeps the mark. The background service, which a bare
        ``opencode`` starts, then runs every marked session on, without the permissions
        this launch set. A session leaves the active listing once its mark is cleared.
        """

        if self._process is None or self._process_exited() or self._server_password is None:
            return
        try:
            async with asyncio.timeout(_REST_LIMIT_SECONDS):
                while await self._stop_what_runs():
                    await asyncio.sleep(_REST_POLL_SECONDS)
        except Exception as exc:  # whatever went wrong, the caller still has to end the server
            if self._process_exited():
                return
            logger.warning(
                "OpenCode did not stop its running sessions, so its background service "
                "may resume them: %s: %s",
                type(exc).__name__,
                exc,
            )

    async def _stop_what_runs(self) -> bool:
        """Stop all running jobs and sessions, subagents' too; False when none ran."""

        # The job routes are experimental: without them, interrupting the sessions still works.
        _, body, _ = await self._get_json("/api/experimental/job")
        listing = json_object(body)
        jobs = listing.get("data") if listing is not None else None
        running_jobs = [
            job["id"]
            for job in map(
                json_object, cast("list[object]", jobs) if isinstance(jobs, list) else ()
            )
            if job is not None and job.get("status") == "running" and "id" in job
        ]
        # Jobs go first and quietly: each would otherwise wake its session with a notice.
        for job_id in running_jobs:
            await self._post_json(
                f"/api/experimental/job/{quote(str(job_id), safe='')}/cancel?quiet=true", {}
            )
        _, body, _ = await self._get_json(self._SESSION_RUNNING_PROBE_PATH)
        active = v2_active_sessions(body)
        for session_id in active:
            await self._post_json(f"/api/session/{quote(session_id, safe='')}/interrupt", {})
        return bool(running_jobs or active)

    async def _cleanup_runtime(self) -> None:
        await self._bring_to_rest()
        task = self._stdout_drain_task
        self._stdout_drain_task = None
        if task is not None and not task.done():
            task.cancel()
            with contextlib.suppress(asyncio.CancelledError):
                await task
        self._server_password = None
        self._subscribed_stream = None  # closed with the client
        self._open_forms = set()
        self._location_directory = None
        await super()._cleanup_runtime()


__all__ = ["OpenCodeV2Connection", "v2_session_idle_marker"]
