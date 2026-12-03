"""OpenCode session API request-shape and retry contract coverage."""

from __future__ import annotations

import asyncio
from collections.abc import Coroutine, Mapping
from pathlib import Path
from typing import Any, cast

import pytest

from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.connections.base import ConnectionConfig
from meridian.lib.harness.connections.opencode_http import OpenCodeConnection
from meridian.lib.harness.projections.project_opencode_streaming import (
    HarnessCapabilityMismatch,
)
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from tests.support.fakes import FakeClock
from tests.support.launch_paths import launch_paths
from tests.support.opencode import QueuedOpenCodeConnection


class _PayloadTimeoutOpenCodeConnection(OpenCodeConnection):
    def __init__(self) -> None:
        super().__init__()
        self.payloads: list[dict[str, object]] = []
        self.requested = asyncio.Event()

    async def _post_json(
        self,
        path: str,
        payload: Mapping[str, object],
        *,
        skip_body_on_statuses: frozenset[int] | None = None,
        tolerate_incomplete_body: bool = False,
    ) -> tuple[int, object | None, str]:
        _ = path, skip_body_on_statuses, tolerate_incomplete_body
        payload_dict = dict(payload)
        self.payloads.append(payload_dict)
        self.requested.set()
        await asyncio.Future[None]()
        raise AssertionError("unreachable")


@pytest.mark.asyncio
@pytest.mark.parametrize("model", [None, "openai/spec-model"])
async def test_create_session_projects_the_v1_payload(tmp_path: Path, model: str | None) -> None:
    connection = QueuedOpenCodeConnection(responses=[(200, {"session_id": "sess-new"}, "")])

    connection._config = ConnectionConfig(
        launch=launch_paths(tmp_path, SpawnId("p-test-v1-create")),
        harness_id=HarnessId.OPENCODE,
        prompt="hello",
        control_root=tmp_path,
        child_env={},
    )

    session_id = await connection._create_session(
        ResolvedLaunchSpec(prompt="hello", model=model, agent_name="worker", skills=("skill-a",)),
    )

    assert session_id == "sess-new"
    assert len(connection.requests) == 1
    method, path, payload = connection.requests[0]
    assert (method, path) == ("POST", "/session")
    assert payload["agent"] == "worker"
    assert payload["skills"] == ["skill-a"]
    assert "modelID" not in payload
    if model:
        assert payload["model"] == {"id": "spec-model", "providerID": "openai"}
    else:
        assert "model" not in payload


@pytest.mark.asyncio
async def test_create_session_raises_when_continue_fork_requested() -> None:
    connection = QueuedOpenCodeConnection(responses=[])
    spec = ResolvedLaunchSpec(
        prompt="hello",
        model="openai/gpt-5.3-codex",
        continue_session_id="sess-parent",
        continue_fork=True,
    )

    with pytest.raises(HarnessCapabilityMismatch, match="continue_fork"):
        await connection._create_session(spec)
    assert connection.requests == []


@pytest.mark.asyncio
async def test_session_creation_does_not_replay_when_projected_payload_hangs() -> None:
    connection = _PayloadTimeoutOpenCodeConnection()
    clock = FakeClock()

    async def expire_when_requested(request: Coroutine[Any, Any, str], seconds: float) -> str:
        task = asyncio.create_task(request)
        try:
            await connection.requested.wait()
            assert seconds == 1.0
            clock.advance(seconds)
            raise TimeoutError
        finally:
            task.cancel()
            with pytest.raises(asyncio.CancelledError):
                await task

    with pytest.raises(TimeoutError, match="did not become ready"):
        await connection._create_session_with_retry(
            ResolvedLaunchSpec(model="openai/gpt-5.5", agent_name="prober"),
            timeout_seconds=1.0,
            clock=clock,
            wait_for_session=expire_when_requested,
        )
    assert connection.payloads == [
        {"model": {"id": "gpt-5.5", "providerID": "openai"}, "agent": "prober"},
    ]


@pytest.mark.asyncio
@pytest.mark.parametrize("resume", [False, True], ids=["fresh-post", "resume-get"])
async def test_session_creation_retries_a_404_until_endpoint_is_ready(resume: bool) -> None:
    connection = QueuedOpenCodeConnection(
        responses=[] if resume else [(404, None, ""), (200, {"session_id": "sess-fresh"}, "")],
        get_responses=[(404, None, ""), (404, None, ""), (200, {"id": "sess-parent"}, "")]
        if resume
        else [],
    )
    clock = FakeClock()
    spec = ResolvedLaunchSpec(
        prompt="hello",
        model=None if resume else "openai/gpt-5.3-codex",
        continue_session_id="sess-parent" if resume else None,
    )

    async with asyncio.timeout(10), asyncio.TaskGroup() as tasks:
        create = tasks.create_task(
            connection._create_session_with_retry(
                spec,
                timeout_seconds=1.0,
                clock=clock,
            )
        )
        for _ in range(2 if resume else 1):
            while (deadline := clock.next_deadline()) is None:
                assert not create.done(), "creation finished without the expected retry"
                await asyncio.sleep(0)
            clock.advance(deadline - clock.monotonic())

    if resume:
        assert create.result() == "sess-parent"
        assert connection.requests == [("GET", "/session/sess-parent", {})] * 3
    else:
        assert create.result() == "sess-fresh"
        assert [(method, path) for method, path, _ in connection.requests] == [
            ("POST", "/session"),
            ("POST", "/session"),
        ]


@pytest.mark.asyncio
async def test_v1_resume_with_explicit_model_fails_loudly() -> None:
    connection = QueuedOpenCodeConnection(responses=[])
    spec = ResolvedLaunchSpec(
        prompt="hello",
        model="openai/gpt-5.3-codex",
        continue_session_id="sess-parent",
    )

    with pytest.raises(HarnessCapabilityMismatch, match="cannot switch the model"):
        await connection._create_session(spec)
    assert connection.requests == []


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("response", "error"),
    [
        pytest.param((400, {"error": "invalid model"}, ""), RuntimeError, id="rejected"),
        pytest.param(ConnectionResetError("lost reply"), ConnectionResetError, id="reply-lost"),
    ],
)
async def test_rejected_or_uncertain_session_creation_never_replays_empty_payload(
    response: tuple[int, object, str] | Exception, error: type[Exception]
) -> None:
    connection = QueuedOpenCodeConnection(responses=[response])
    with pytest.raises(error):
        await connection._create_session_with_retry(
            ResolvedLaunchSpec(model="openai/selected"),
            timeout_seconds=1,
        )
    assert connection.requests == [
        ("POST", "/session", {"model": {"id": "selected", "providerID": "openai"}})
    ]


@pytest.mark.asyncio
async def test_followup_preserves_committed_native_model_agent_and_variant() -> None:
    connection = QueuedOpenCodeConnection(
        responses=[(204, None, "")],
        get_responses=[
            (
                200,
                {
                    "agent": "plan",
                    "model": {"id": "switched", "providerID": "native", "variant": "high"},
                },
                "",
            )
        ],
    )
    connection._session_id = "existing"
    await connection._post_session_message("followup", model="openai/old-launch-model")
    assert connection.requests[-1][2] == {
        "parts": [{"type": "text", "text": "followup"}],
        "agent": "plan",
        "model": {"providerID": "native", "modelID": "switched"},
        "variant": "high",
    }


@pytest.mark.parametrize("version", ["v1", "v2"])
def test_launch_config_binds_compiled_permissions_to_reserved_agent(version: str) -> None:
    import json
    from pathlib import Path

    from meridian.lib.core.permission_policy import PermissionPolicy, PlatformCommand, PlatformRule
    from meridian.lib.core.tools import ToolRule
    from meridian.lib.harness.opencode_backend import OpenCodeVersion
    from meridian.lib.harness.projections.permissions_opencode import (
        compile_opencode_permissions,
    )
    from meridian.lib.harness.projections.project_opencode_config import (
        project_opencode_launch_config,
    )

    config = {
        "theme": "native",
        "agent": {"build": {"model": "old/model", "temperature": 0.2}},
        "agents": {"build": {"model": "new/model", "temperature": 0.4}},
        "instructions": ["/user/instructions.md"],
    }
    permissions, report = compile_opencode_permissions(
        ResolvedLaunchSpec(
            opencode_version=cast("OpenCodeVersion", version),
            permission_policy=PermissionPolicy(
                rules=(
                    ToolRule(capability="*", action="deny"),
                    ToolRule(
                        capability="bash",
                        pattern="git *",
                        action="allow",
                        native=("bash(git *)",),
                    ),
                    ToolRule(
                        capability="bash",
                        pattern="git push *",
                        action="deny",
                        native=("bash(git push *)",),
                    ),
                    ToolRule(
                        capability="bash",
                        pattern="meridian spawn *",
                        action="deny",
                        native=("bash(meridian spawn *)",),
                    ),
                    ToolRule(
                        capability="bash",
                        pattern="meridian spawn rearm",
                        action="ask",
                        native=("bash(meridian spawn rearm)",),
                    ),
                    ToolRule(
                        capability="write",
                        pattern="/tmp/**",
                        action="allow",
                        native=("write(/tmp/**)",),
                    ),
                    ToolRule(capability="edit", action="deny", native=("edit",)),
                ),
                platform_rules=(
                    PlatformRule(
                        kind="meridian-commands",
                        commands=(
                            PlatformCommand(
                                command="meridian spawn done",
                                match="prefix",
                                role="completion",
                            ),
                            PlatformCommand(
                                command="meridian spawn rearm",
                                match="prefix",
                                role="completion",
                            ),
                            PlatformCommand(
                                command="meridian task-dir",
                                match="exact",
                                role="read",
                            ),
                        ),
                    ),
                ),
            ),
        ),
    )
    projected = json.loads(
        project_opencode_launch_config(
            json.dumps(config),
            version=cast("OpenCodeVersion", version),
            roots=(Path("/repo"),),
            agent_id="meridian-coder",
            prompt_file=Path("/spawns/p1/system-prompt.md"),
            permissions=permissions,
            model="openai/selected",
        )
    )
    agents_key = "agent" if version == "v1" else "agents"
    permission_key = "permission" if version == "v1" else "permissions"
    prompt_key = "prompt" if version == "v1" else "system"
    agent = projected[agents_key]["meridian-coder"]
    assert projected["theme"] == "native"
    assert projected["model"] == "openai/selected"
    assert projected["default_agent"] == "meridian-coder"
    assert projected["instructions"] == ["/user/instructions.md"]
    assert projected["agent"]["build"] == {"model": "old/model", "temperature": 0.2}
    assert projected["agents"]["build"] == {"model": "new/model", "temperature": 0.4}
    assert agent["mode"] == "primary"
    assert agent[prompt_key] == "{file:/spawns/p1/system-prompt.md}"
    if version == "v1":
        assert agent[permission_key] == {
            "*": "deny",
            "bash": {
                "git *": "allow",
                "git push *": "deny",
                "meridian spawn *": "deny",
                "meridian spawn done": "allow",
                "meridian spawn done *": "allow",
                "meridian spawn rearm": "allow",
                "meridian spawn rearm *": "allow",
                "meridian task-dir": "allow",
            },
            "external_directory": {"/repo/**": "allow"},
            "write": {"/tmp/**": "allow"},
            "edit": "deny",
        }
    else:
        shell = "shell"
        assert agent[permission_key] == [
            {"action": "*", "resource": "*", "effect": "deny"},
            {"action": shell, "resource": "git *", "effect": "allow"},
            {"action": "edit", "resource": "/tmp/**", "effect": "allow"},
            {"action": shell, "resource": "git push *", "effect": "deny"},
            {"action": shell, "resource": "meridian spawn *", "effect": "deny"},
            {"action": "edit", "resource": "*", "effect": "deny"},
            {"action": "execute", "resource": "*", "effect": "deny"},
            {"action": shell, "resource": "meridian spawn done", "effect": "allow"},
            {"action": shell, "resource": "meridian spawn done *", "effect": "allow"},
            {"action": shell, "resource": "meridian spawn rearm", "effect": "allow"},
            {"action": shell, "resource": "meridian spawn rearm *", "effect": "allow"},
            {"action": shell, "resource": "meridian task-dir", "effect": "allow"},
            {"action": "external_directory", "resource": "/repo/**", "effect": "allow"},
        ]
        write_line = next(
            line for line in report if line.element == "tools: write(/tmp/**) = allow"
        )
        assert write_line.status == "partial"
        assert "V2 conflates write/patch as edit" in write_line.note
    completion_line = next(
        line for line in report if line.element.startswith("platform: allow Meridian commands")
    )
    assert completion_line.status == "platform"
    assert config["agent"]["build"]["model"] == "old/model"


@pytest.mark.asyncio
async def test_followup_recovers_last_committed_user_choice_when_session_has_none() -> None:
    connection = QueuedOpenCodeConnection(
        responses=[(204, None, "")],
        get_responses=[
            (200, {"id": "existing"}, ""),
            (
                200,
                [
                    {
                        "info": {
                            "role": "user",
                            "agent": "plan",
                            "model": {
                                "providerID": "native",
                                "modelID": "last-choice",
                                "variant": "high",
                            },
                        }
                    },
                    {"info": {"role": "assistant"}},
                ],
                "",
            ),
        ],
    )
    connection._session_id = "existing"
    await connection._post_session_message("continue", model="openai/old-launch")
    assert connection.requests[-1][2] == {
        "parts": [{"type": "text", "text": "continue"}],
        "agent": "plan",
        "model": {"providerID": "native", "modelID": "last-choice"},
        "variant": "high",
    }


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("decision", "expected_response", "status", "session_id"),
    (
        ("accept", "once", 204, "ses_1"),
        # No connection-level session: the pending request's own session is used, and 200
        # is an accepted reply status.
        ("reject", "reject", 200, None),
    ),
)
async def test_respond_request_v1_posts_to_permissions_endpoint(
    decision: str,
    expected_response: str,
    status: int,
    session_id: str | None,
) -> None:
    connection = QueuedOpenCodeConnection([(status, None, "")])
    if session_id is not None:
        connection._session_id = session_id
    connection._pending_requests["per_1"] = "ses_1"

    await connection.respond_request("per_1", decision)

    assert connection.requests == [
        ("POST", "/session/ses_1/permissions/per_1", {"response": expected_response}),
    ]
    assert connection._pending_requests == {}


@pytest.mark.asyncio
async def test_respond_request_v1_refuses_unknown_decision_without_posting() -> None:
    connection = QueuedOpenCodeConnection([(204, None, "")])
    connection._pending_requests["per_1"] = "ses_1"

    with pytest.raises(ValueError, match="Unknown OpenCode approval decision"):
        await connection.respond_request("per_1", "unrecognized")

    assert connection.requests == []
    assert connection._pending_requests == {"per_1": "ses_1"}


@pytest.mark.asyncio
async def test_respond_request_v1_raises_without_a_session() -> None:
    connection = QueuedOpenCodeConnection([])

    with pytest.raises(ValueError, match="No pending OpenCode permission request"):
        await connection.respond_request("per_missing", "reject")
