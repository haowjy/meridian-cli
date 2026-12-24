# qa-validated: pi-rpc-quiescence
"""Real-process Pi RPC wiring, delivery and full-duplex framing."""

from __future__ import annotations

import asyncio
import json
import os
from dataclasses import replace
from pathlib import Path

import pytest

from meridian.lib.core.delivery import DeliveryError, DeliveryKind
from meridian.lib.harness.connections.pi_rpc import PiRpcConnection
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.state.native_identity import NativeIdentity
from tests.support.pi_rpc import PiRpcHarness
from tests.support.resident_drain import wait_until

_FINISH_TURN = (
    "emit(type='agent_end', messages=[{'role': 'assistant', 'stopReason': 'stop'}])\n"
    "emit(type='agent_settled', aborted=False)"
)
_ACK = "emit(type='response', command='prompt', id=command['id'], success=True)"


@pytest.mark.asyncio
async def test_pi_rpc_redacts_secret_like_cli_args(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    store = tmp_path / "sessions"
    rpc = PiRpcHarness(
        tmp_path,
        monkeypatch,
        startup="emit(type='session', id='ses-redacted')",
        spec=ResolvedLaunchSpec(
            native_identity=NativeIdentity("pi", "create", str(store), "planned-id", None, None),
            harness="pi",
            prompt="FIRST",
            extra_args=("--api-key", "secret-value", "--profile", "safe"),
        ),
    )
    env = dict(rpc.config.child_env)
    env.pop("MERIDIAN_PI_BINARY")
    env["PATH"] = os.pathsep.join((str(tmp_path), env["PATH"]))
    rpc.config = replace(rpc.config, child_env=env, pi_session_role=None)
    async with rpc.process(PiRpcConnection()) as connection:
        events = connection.events()
        try:
            first = await asyncio.wait_for(anext(events), 10)
            assert first.event_type == "meridian.pi.lifecycle.phase"
            assert first.payload.get("phase") == "process_spawned"
            command = first.payload["command"]
            assert isinstance(command, list)
            assert command[command.index("--session-dir") + 1] == str(store)
            assert "--api-key" in command
            assert "secret-value" not in command
            assert "<redacted>" in command
            async with asyncio.timeout(10):
                while (await anext(events)).event_type != "session":
                    pass
                await connection.stop(reason="test")
                remainder = [event async for event in events]
                assert all(
                    event.payload.get("phase") != "session_event_absent" for event in remainder
                )
        finally:
            await events.aclose()


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("on_prompt", "marker", "expected_error"),
    [
        pytest.param(
            "emit(type='agent_start')\n" + _FINISH_TURN,
            "session_event_absent",
            None,
            id="no-session",
        ),
        pytest.param(
            "pass",
            "first_pi_event_timeout",
            "pi_rpc_no_response_after_initial_prompt",
            id="first-event-timeout",
        ),
    ],
)
async def test_pi_spawn_manager_startup_diagnostics(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    on_prompt: str,
    marker: str,
    expected_error: str | None,
) -> None:
    rpc = PiRpcHarness(tmp_path, monkeypatch, on_prompt=on_prompt, log_commands=True)
    async with rpc.manager(monkeypatch) as manager:
        if expected_error is not None:
            await wait_until(rpc.commands.is_file, description="initial prompt read by Pi")
            rpc.expire_first_event_window()
        else:
            await rpc.stabilize()
        outcome = await asyncio.wait_for(manager.wait_for_completion(rpc.spawn_id), 10)
        assert outcome is not None
        assert outcome.status == ("succeeded" if expected_error is None else "failed")
        assert outcome.error == expected_error
        assert any(
            event.event_type == "meridian.pi.lifecycle.phase"
            and event.payload.get("phase") == marker
            for event in rpc.output
        )


@pytest.mark.asyncio
async def test_pi_initial_prompt_rejection_fails_spawn(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    error = "No API key configured"
    rpc = PiRpcHarness(
        tmp_path,
        monkeypatch,
        on_prompt=(
            f"emit(type='response', command='prompt', success=False, error={error!r})\n"
            + _FINISH_TURN
        ),
    )
    async with rpc.manager(monkeypatch) as manager:
        outcome = await asyncio.wait_for(manager.wait_for_completion(rpc.spawn_id), 10)
        assert outcome is not None
        assert outcome.status == "failed"
        assert outcome.error == error
        rejected = [
            event.payload["error"]
            for event in rpc.output
            if event.event_type == "response" and event.payload.get("success") is False
        ]
        assert rejected == [error]


@pytest.mark.asyncio
async def test_malformed_line_does_not_satisfy_first_event_watchdog(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    rpc = PiRpcHarness(tmp_path, monkeypatch, on_prompt="print('{bad json', flush=True)")
    async with rpc.process() as connection:
        events = connection.events()
        try:
            while (
                await asyncio.wait_for(anext(events), 10)
            ).event_type != "meridian.lifecycle.parse_error":
                pass
            rpc.expire_first_event_window()
            async with asyncio.timeout(10):
                closed = [
                    event
                    async for event in events
                    if event.event_type == "meridian/error/connectionClosed"
                ]
        finally:
            await events.aclose()
        assert len(closed) == 1
        assert "pi_rpc_no_response_after_initial_prompt" in str(closed[0].payload["message"])


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("rejection", "prompts"),
    [
        pytest.param(None, ["FIRST", "SECOND"], id="acknowledged"),
        pytest.param("Future Pi prompt rejection", ["FIRST", "SECOND", "SECOND"], id="rejected"),
    ],
)
async def test_pi_inject_ack_outcomes(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    rejection: str | None,
    prompts: list[str],
) -> None:
    on_prompt = (
        f"accepted = prompt_count == 1 or {rejection!r} is None\n"
        "response = {'command': 'prompt', 'id': command['id'], 'success': accepted}\n"
        f"if not accepted: response['error'] = {rejection!r}\n"
        "emit(type='response', **response)\n"
        "if accepted: emit(type='agent_start')\n"
        "if prompt_count > 1:\n" + "\n".join("    " + line for line in _FINISH_TURN.splitlines())
    )
    rpc = PiRpcHarness(tmp_path, monkeypatch, on_prompt=on_prompt, log_commands=True)
    async with rpc.manager(monkeypatch, track_settled_turns=True) as manager:
        async with asyncio.timeout(10):
            if rejection is None:
                assert (
                    await manager.deliver(rpc.spawn_id, "SECOND", source="test")
                    == DeliveryKind.ACKNOWLEDGED
                )
            else:
                with pytest.raises(DeliveryError, match=rejection):
                    await manager.deliver(rpc.spawn_id, "SECOND", source="test")
        await rpc.stabilize(settled_turns=len(prompts) - 1)
        outcome = await asyncio.wait_for(manager.wait_for_completion(rpc.spawn_id), 10)
        assert outcome is not None and outcome.status == "succeeded"

    commands = [json.loads(line) for line in rpc.commands.read_text().splitlines()]
    sent = [command for command in commands if command["type"] == "prompt"]
    assert [command["message"] for command in sent] == prompts
    if rejection is None:
        assert all(command["streamingBehavior"] == "followUp" for command in sent)


@pytest.mark.asyncio
@pytest.mark.parametrize("event_type", ["message_end", "agent_end"])
async def test_large_frame_preserves_tool_output_and_next_response(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, event_type: str
) -> None:
    aggregate = event_type == "agent_end"
    size = (13 if aggregate else 11) * 1024 * 1024
    content = (
        f"{{'type':'image','mimeType':'image/png','data':'x'*{size}}}"
        if aggregate
        else f"{{'type':'text','text':'x'*{size}}}"
    )
    body = (
        "message={'role':'toolResult',"
        "'toolCallId':'large-tool','toolName':'bash',"
        f"'content':[{content}]}}\n"
        f"print(json.dumps({{'type':{event_type!r},"
        + ("'messages':[message]" if aggregate else "'message':message")
        + "}),flush=True)\n"
        "print(json.dumps({'type':'response','command':'prompt','id':command['id'],'success':True}),flush=True)"
    )
    rpc = PiRpcHarness(
        tmp_path,
        monkeypatch,
        on_prompt="if prompt_count > 1:\n"
        + "\n".join("    " + line for line in body.splitlines())
        + "\nelse: "
        + _ACK,
    )
    async with rpc.process() as connection:
        sent = asyncio.create_task(connection.send_user_message("large"))
        events = connection.events()
        try:
            while True:
                event = await asyncio.wait_for(anext(events), 10)
                if event.event_type == event_type:
                    break
                assert event.event_type != "meridian/error/connectionClosed", event.payload
            message = event.payload["messages"][0] if aggregate else event.payload["message"]
            assert len(message["content"][0]["data" if aggregate else "text"]) == size
            assert message["toolName"] == "bash"
            await asyncio.wait_for(sent, 10)
        finally:
            sent.cancel()
            await asyncio.gather(sent, return_exceptions=True)
            await events.aclose()


@pytest.mark.asyncio
async def test_large_prompt_and_startup_frame_do_not_block_each_other(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    startup = (
        "print(json.dumps({'type':'session','id':'startup','data':'x'*(512*1024)}),flush=True)"
    )
    rpc = PiRpcHarness(
        tmp_path, monkeypatch, on_prompt=_ACK, startup=startup, prompt="x" * (512 * 1024)
    )
    async with rpc.process() as connection:
        events = connection.events()
        try:
            while (event := await asyncio.wait_for(anext(events), 10)).event_type != "response":
                pass
            assert event.payload["success"] is True
            assert connection.session_id == "startup"
        finally:
            await events.aclose()
