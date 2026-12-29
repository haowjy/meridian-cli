"""A continued Codex thread gets the instructions it lacks, once Codex accepts them."""

from __future__ import annotations

import asyncio
from contextlib import suppress
from pathlib import Path
from typing import Any, Literal, cast

import pytest

from meridian.lib.core.caller_boundary import CALLER_BOUNDARY_ENV
from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.bundle import bind_launch_runtime
from meridian.lib.harness.connections.base import ConnectionConfig
from meridian.lib.harness.connections.codex_ws import CodexConnection, _CodexRpcError
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.launch.native_run import bind_entry
from meridian.lib.launch.session_scope import SessionAttempt
from meridian.lib.state import session_store
from meridian.lib.state.paths import LaunchPaths


class _FakeProcess:
    pid = 99999
    returncode: int | None = None

    async def wait(self) -> int:
        await asyncio.Future()
        return 0


class _FakeHandle:
    process = _FakeProcess()
    scope_handle = None


class _FakeWs:
    async def close(self) -> None:
        return None


def _start_codex_recording_rpc(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    spec: ResolvedLaunchSpec,
    *,
    fails: str | None = None,
) -> tuple[CodexConnection, list[tuple[str, dict[str, object] | None]]]:
    calls: list[tuple[str, dict[str, object] | None]] = []
    connection = CodexConnection()

    async def fake_launch_backend(*_args: Any, **_kwargs: Any) -> _FakeHandle:
        return _FakeHandle()

    async def fake_connect(*_args: Any, **_kwargs: Any) -> _FakeWs:
        return _FakeWs()

    async def fake_noop(*_args: Any, **_kwargs: Any) -> None:
        await asyncio.Future()

    async def fake_request(
        method: str,
        params: dict[str, object] | None = None,
        *,
        timeout_seconds: float = 30.0,
    ) -> dict[str, object]:
        _ = timeout_seconds
        calls.append((method, params))
        if method == fails:
            raise _CodexRpcError(-32601, "refused")
        if method in {"thread/start", "thread/resume"}:
            return {"thread": {"id": "thread-123"}}
        return {}

    async def fake_notify(
        method: str,
        params: dict[str, object] | None = None,
    ) -> None:
        calls.append((method, params))

    monkeypatch.setattr(
        "meridian.lib.harness.connections.codex_ws.launch_managed_backend",
        fake_launch_backend,
    )
    monkeypatch.setattr(connection, "_connect_with_retry", fake_connect)
    monkeypatch.setattr(connection, "_watch_backend_exit", fake_noop)
    monkeypatch.setattr(connection, "_read_messages_loop", fake_noop)
    monkeypatch.setattr(connection, "_request", fake_request)
    monkeypatch.setattr(connection, "_notify", fake_notify)

    launch = LaunchPaths(tmp_path / "runtime", SpawnId("p-test"), 1)
    launch.dir.mkdir(parents=True, exist_ok=True)
    config = ConnectionConfig(
        launch=launch,
        harness_id=HarnessId.CODEX,
        prompt="hello",
        control_root=tmp_path,
        child_env={},
        ws_port=45678,
    )

    async def _run() -> None:
        with suppress(_CodexRpcError):
            await connection.start(config, spec)
        for task in (connection._reader_task, connection._backend_exit_task):
            if task is not None:
                task.cancel()
        if connection._stderr_handle is not None:
            connection._stderr_handle.close()

    asyncio.run(_run())
    return connection, calls


def _policy(text: str, *, held: str | None = None) -> LaunchPolicySnapshot:
    """A launch composed with ``text``; each text stands in for its own digest."""

    return LaunchPolicySnapshot(
        model="luna", harness="codex", instructions_digest=text, held_instructions_digest=held
    )


def _launch(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    policy: LaunchPolicySnapshot,
    *,
    operation: Literal["fresh", "resume", "fork"] = "resume",
    fails: str | None = None,
    dies: bool = False,
) -> tuple[CodexConnection, list[str], LaunchPolicySnapshot]:
    """Run one launch the way the runners do; return the text it injected and the policy its
    session stored. ``fails`` names the RPC the app-server refuses; ``dies`` ends Meridian
    after Codex accepted and before that was recorded."""

    chat = session_store.start_session(tmp_path, "codex", "", policy.model).chat_id
    record = session_store.chat_record(tmp_path, chat)
    assert record is not None
    spec = ResolvedLaunchSpec(
        harness="codex",
        model=policy.model,
        prompt="hi",
        continue_session_id=None if operation == "fresh" else "source-thread",
        continue_fork=operation == "fork",
        developer_instructions=policy.instructions_digest,
    )
    spec = bind_launch_runtime(HarnessId.CODEX, spec, env={CALLER_BOUNDARY_ENV: "x"}, policy=policy)
    native_run = bind_entry(
        SessionAttempt(tmp_path, chat, record.session_instance_id, None, record),
        spec.model_copy(update={"continue_session_id": None}),
        harness="codex",
        policy=policy,
    )
    connection, calls = _start_codex_recording_rpc(tmp_path, monkeypatch, spec, fails=fails)
    if connection.state == "connected" and not dies:
        native_run.connected(connection)
    session_store.stop_session(tmp_path, chat)

    injected = [
        item["content"][0]["text"]
        for method, params in calls
        if method == "thread/inject_items"
        for item in cast("Any", params)["items"]
    ]
    record = session_store.chat_record(tmp_path, chat)
    assert record is not None
    stored = session_store.get_session_launch_policy_snapshot(tmp_path, record)
    assert stored is not None
    return connection, injected, stored


ALPHA = "alpha's skills"
BETA = "beta's skills"


def test_a_continued_thread_is_sent_only_what_it_lacks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _, injected, stored = _launch(tmp_path, monkeypatch, _policy(ALPHA), operation="fresh")
    assert injected == []
    assert stored.held_instructions_digest == ALPHA

    _, injected, _ = _launch(tmp_path, monkeypatch, _policy(ALPHA, held=ALPHA))
    assert injected == []

    # None is a session an older build made: it may hold another agent's.
    for operation, held in (("resume", ALPHA), ("fork", ALPHA), ("resume", None)):
        _, injected, stored = _launch(
            tmp_path, monkeypatch, _policy(BETA, held=held), operation=operation
        )
        assert len(injected) == 1 and injected[0].endswith(BETA) and "replace" in injected[0]
        assert stored.held_instructions_digest == BETA


@pytest.mark.parametrize("fails", ["thread/resume", "thread/inject_items"])
def test_a_continue_after_a_refusal_sends_the_text_again(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, fails: str
) -> None:
    connection, _, stored = _launch(tmp_path, monkeypatch, _policy(BETA, held=ALPHA), fails=fails)
    # A refused injection lets the launch go on, and says what the model did not get.
    refused_injection = fails == "thread/inject_items"
    assert connection.state == ("connected" if refused_injection else "failed")
    assert (connection.instructions_refused is not None) == refused_injection
    assert stored.held_instructions_digest is None

    connection, injected, stored = _launch(tmp_path, monkeypatch, stored)
    assert connection.instructions_refused is None
    assert len(injected) == 1 and injected[0].endswith(BETA)
    assert stored.held_instructions_digest == BETA


def test_a_continue_after_an_unrecorded_change_sends_even_the_earlier_text(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _, _, stored = _launch(tmp_path, monkeypatch, _policy(BETA, held=ALPHA), dies=True)
    assert stored.held_instructions_digest is None

    # Back to alpha: the thread may hold beta's, so it is told again.
    _, injected, stored = _launch(tmp_path, monkeypatch, _policy(ALPHA, held=None))
    assert len(injected) == 1 and injected[0].endswith(ALPHA)
    assert stored.held_instructions_digest == ALPHA
