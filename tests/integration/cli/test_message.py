"""CLI to a Claude primary: message, control socket, published inbox."""

from __future__ import annotations

import asyncio
import json
import os
import socket
import threading
import time
from pathlib import Path
from types import SimpleNamespace

import pytest

from meridian.lib.core.delivery import (
    DeliveryKind,
    DeliveryRefused,
    MessageRoute,
    TransportDead,
)
from meridian.lib.harness.claude_boundary import claude_boundary_journal_path
from meridian.lib.harness.claude_peer_socket import claude_primary_message_route
from meridian.lib.launch.process.primary_control_socket import primary_control_socket
from meridian.lib.message import send as message_cli
from meridian.lib.message.reply import local_sender
from meridian.lib.message.result import Delivered, Failed
from meridian.lib.ops import locate as locate_module
from meridian.lib.state import spawn_store
from meridian.lib.state.machine_ids import allocate, claim_root
from meridian.lib.streaming.control_socket import (
    ControlSocketServer,
    control_socket_path,
    legacy_control_socket_path,
    legacy_socket_directory,
    prepare_socket_directory,
)
from tests.conftest import posix_only
from tests.support.launch_paths import launch_paths
from tests.support.process_observation import HANG_GUARD


@pytest.mark.asyncio
async def test_claude_primary_message_reaches_published_inbox(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    live_launches,
) -> None:
    spawn_store.start_spawn(
        tmp_path,
        launch_lock=live_launches(),
        spawn_id="p1",
        chat_id="c1",
        model="test-model",
        agent="test-agent",
        harness="claude",
        kind="primary",
        prompt="primary",
        worker_pid=os.getpid(),
    )
    # Claude binds its inbox under a short directory; pytest's macOS tmp_path is too long.
    inbox = legacy_socket_directory().parent / "claude-inbox.sock"
    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    server.bind(str(inbox))
    server.listen()
    received: list[bytes] = []
    received_eof = threading.Event()

    def receive() -> None:
        with server.accept()[0] as connection:
            chunks: list[bytes] = []
            while chunk := connection.recv(4096):
                chunks.append(chunk)
            received.append(b"".join(chunks))
            received_eof.set()

    receiver = threading.Thread(target=receive, daemon=True)
    receiver.start()
    journal = claude_boundary_journal_path(launch_paths(tmp_path, "p1"))
    journal.parent.mkdir(parents=True, exist_ok=True)
    journal.write_text(
        json.dumps(
            {
                "v": 2,
                "launch_nonce": "test",
                "pid": os.getpid(),
                "recorded_at": time.time(),
                "source": "startup",
                "session_id": "session",
                "transcript_path": str(tmp_path / "session.jsonl"),
                "messaging_socket": str(inbox),
            }
        )
        + "\n",
        encoding="utf-8",
    )
    monkeypatch.setattr(
        message_cli, "resolve_project_authority", lambda: SimpleNamespace(project_root=tmp_path)
    )
    monkeypatch.setattr(message_cli, "resolve_runtime_root_for_read", lambda _root: tmp_path)
    monkeypatch.setattr(locate_module, "resolve_runtime_root_for_read", lambda _root: tmp_path)

    spawn_store.start_spawn(
        tmp_path,
        launch_lock=live_launches(),
        spawn_id="p2",
        chat_id="c1",
        owner_chat_id="c9",
        model="test-model",
        agent="test-agent",
        harness="claude",
        prompt="child",
    )

    # The child sender is reachable only while its control socket exists.
    child_socket = control_socket_path(tmp_path, "p2")
    prepare_socket_directory(child_socket.parent)
    child_socket.touch()

    try:
        with primary_control_socket(
            launch_paths(tmp_path, "p1"), claude_primary_message_route
        ) as serve:
            serve(os.getpid())
            result = await message_cli.send_message("p1", "Reply exactly ACK", sender_spawn_id="p2")
        assert received_eof.wait(HANG_GUARD), "Claude inbox did not receive EOF"
        receiver.join()
    finally:
        server.close()
        inbox.unlink(missing_ok=True)
    framed = (
        "[Meridian] Message from spawn p2 (chat c1). To answer, run "
        '`meridian message c1 "..."`.\n\nReply exactly ACK'
    )
    assert received == [
        json.dumps(
            {"type": "user", "message": {"role": "user", "content": framed}},
            separators=(",", ":"),
        ).encode()
        + b"\n"
    ]
    assert not control_socket_path(tmp_path, "p1").exists()
    assert isinstance(result, Delivered)
    assert result.delivery == DeliveryKind.POSTED
    assert result.receiver.spawn_id == "p1"
    assert result.note is not None and result.note.startswith("Claude may hold or refuse")


@pytest.fixture
def running_session(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, live_launches) -> Path:
    """A running spawn ``p1`` in ``tmp_path`` whose control socket the test serves."""

    spawn_store.start_spawn(
        tmp_path,
        launch_lock=live_launches(),
        spawn_id="p1",
        chat_id="c1",
        model="test-model",
        agent="test-agent",
        harness="claude",
        prompt="x",
        worker_pid=os.getpid(),
    )
    monkeypatch.setattr(
        message_cli, "resolve_project_authority", lambda: SimpleNamespace(project_root=tmp_path)
    )
    monkeypatch.setattr(message_cli, "resolve_runtime_root_for_read", lambda _root: tmp_path)
    monkeypatch.setattr(locate_module, "resolve_runtime_root_for_read", lambda _root: tmp_path)
    path = control_socket_path(tmp_path, "p1")
    prepare_socket_directory(path.parent)
    return path


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("failure", "kind"),
    [
        (DeliveryRefused("no"), "refused"),
        (TransportDead("gone"), "not_running"),
        (RuntimeError("after the write"), "maybe_delivered"),
    ],
)
async def test_server_failure_kind_reaches_the_sender(
    running_session: Path, failure: Exception, kind: str
) -> None:
    async def deliver(_text: str, _sender: object) -> DeliveryKind:
        raise failure

    server = ControlSocketServer(running_session, MessageRoute(deliver=deliver))
    await server.start()
    try:
        result = await message_cli.send_message("p1", "hello")
    finally:
        await server.stop()

    assert isinstance(result, Failed)
    assert (result.kind, result.text) == (kind, str(failure))


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "reply",
    [
        b'{"ok":false,"error":"older build, no kind"}\n',
        b'{"ok":false,"error":"' + b"x" * 100_000 + b'"}\n',
        b"not json\n",
        b"",
    ],
    ids=["no-kind", "over-64KiB-line", "not-json", "no-reply"],
)
async def test_message_that_got_no_parsed_answer_may_have_arrived(
    running_session: Path, reply: bytes
) -> None:
    async def answer(reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        await reader.readline()
        writer.write(reply)
        await writer.drain()
        writer.close()

    server = await asyncio.start_unix_server(answer, path=str(running_session))
    try:
        result = await message_cli.send_message("p1", "hello")
    finally:
        server.close()

    assert isinstance(result, Failed)
    assert result.kind == "maybe_delivered"


def test_reply_address_names_dash_c_after_the_address_for_a_legacy_sender_only(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path / "home"))
    claimed = allocate("c", tmp_path / "runtime-root")

    def reply(chat_id: str) -> str:
        return message_cli.framed_message(
            "hi",
            local_sender(
                "p9",
                chat_id=chat_id,
                reply_id=chat_id,
                claimed=claim_root(chat_id) is not None,
                reply_project=Path("/work/repo"),
            ),
        )

    assert f'`meridian message {claimed} "..."`' in reply(claimed)
    assert '`meridian message c5 -C /work/repo "..."`' in reply("c5")


@posix_only
@pytest.mark.asyncio
async def test_send_polls_new_socket_when_legacy_dir_is_unreadable(
    running_session: Path,
) -> None:
    legacy_dir = legacy_socket_directory()
    legacy_dir.mkdir(mode=0o700, exist_ok=True)
    legacy_dir.chmod(0o000)

    async def deliver(_text: str, _sender: object) -> DeliveryKind:
        return DeliveryKind.POSTED

    server = ControlSocketServer(running_session, MessageRoute(deliver=deliver))

    async def start_later() -> None:
        await asyncio.sleep(0.2)
        await server.start()

    starter = asyncio.create_task(start_later())
    try:
        result = await message_cli.send_message("p1", "hello")
        await starter
    finally:
        legacy_dir.chmod(0o700)
        await server.stop()

    assert isinstance(result, Delivered)


@posix_only
@pytest.mark.asyncio
async def test_send_falls_back_to_legacy_socket_when_new_dir_is_unreadable(
    tmp_path: Path,
    running_session: Path,
) -> None:
    legacy_path = legacy_control_socket_path(tmp_path, "p1")
    assert legacy_path != running_session

    async def deliver(_text: str, _sender: object) -> DeliveryKind:
        return DeliveryKind.POSTED

    server = ControlSocketServer(legacy_path, MessageRoute(deliver=deliver))
    await server.start()
    running_session.parent.chmod(0o000)
    try:
        result = await message_cli.send_message("p1", "hello")
    finally:
        running_session.parent.chmod(0o700)
        await server.stop()

    assert isinstance(result, Delivered)


@posix_only
@pytest.mark.asyncio
async def test_send_returns_sandboxed_immediately_when_new_dir_denied_and_no_legacy(
    running_session: Path,
) -> None:
    running_session.parent.chmod(0o000)
    try:
        started = time.monotonic()
        result = await message_cli.send_message("p1", "hello")
        elapsed = time.monotonic() - started
    finally:
        running_session.parent.chmod(0o700)

    assert isinstance(result, Failed)
    assert result.kind == "sandboxed"
    assert elapsed < 2.0


@posix_only
@pytest.mark.asyncio
async def test_send_inside_sandbox_polls_when_socket_dir_visible_and_fails_when_hidden(
    running_session: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(message_cli, "inside_launcher_sandbox", lambda: True)

    async def deliver(_text: str, _sender: object) -> DeliveryKind:
        return DeliveryKind.POSTED

    # Socket dir exists and is visible -> ENOENT means "not bound yet", so polling succeeds.
    server = ControlSocketServer(running_session, MessageRoute(deliver=deliver))

    async def start_later() -> None:
        await asyncio.sleep(0.2)
        await server.start()

    starter = asyncio.create_task(start_later())
    try:
        result = await message_cli.send_message("p1", "hello")
        await starter
    finally:
        await server.stop()

    assert isinstance(result, Delivered)

    # Socket dir itself is hidden -> immediate sandboxed failure.
    running_session.parent.rmdir()
    started = time.monotonic()
    hidden = await message_cli.send_message("p1", "hello")
    elapsed = time.monotonic() - started

    assert isinstance(hidden, Failed)
    assert hidden.kind == "sandboxed"
    assert elapsed < 2.0


@pytest.mark.asyncio
async def test_fast_delivery_emits_no_wait_notice(running_session: Path) -> None:
    async def deliver(_text: str, _sender: object) -> DeliveryKind:
        return DeliveryKind.POSTED

    notices: list[str] = []
    server = ControlSocketServer(running_session, MessageRoute(deliver=deliver))
    await server.start()
    try:
        result = await message_cli.send_message("p1", "hello", on_wait=notices.append)
    finally:
        await server.stop()

    assert isinstance(result, Delivered)
    assert notices == []


def test_no_route_json_keeps_stdout_clean_while_wait_notice_goes_to_stderr(
    tmp_path: Path,
    running_session: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    from meridian.cli import invocation as invocation_module
    from meridian.cli import message as cli_message

    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path / "mhome"))
    for var in ("MERIDIAN_SPAWN_ID", "MERIDIAN_CHAT_ID", "MERIDIAN_PROJECT_DIR"):
        monkeypatch.delenv(var, raising=False)
    monkeypatch.chdir(tmp_path)
    monkeypatch.setattr(message_cli, "_ENDPOINT_DISCOVERY_TIMEOUT_SECONDS", 0.25)
    monkeypatch.setattr(message_cli, "_ENDPOINT_DISCOVERY_POLL_SECONDS", 0.02)
    monkeypatch.setattr(message_cli, "_DISCOVERY_WAIT_NOTICE_SECONDS", 0.05)
    monkeypatch.setattr(
        cli_message,
        "get_global_options",
        lambda: invocation_module.GlobalOptions(
            output=invocation_module.OutputConfig(format="json")
        ),
    )

    with pytest.raises(SystemExit) as exc:
        cli_message.run_message("p1", "hello")

    assert exc.value.code == 1
    captured = capsys.readouterr()
    assert len(captured.err.splitlines()) == 1
    assert "Waiting for p1's message socket" in captured.err
    payload = json.loads(captured.out)
    assert payload["ok"] is False
    error = payload["error"]
    assert error["kind"] == "no_route"
    saved = Path(error["saved_path"])
    assert saved.is_file()
    assert saved.read_text(encoding="utf-8") == "hello"
    assert error["command"].startswith("meridian message p1 --prompt-file ")
    assert error["alternative_command"].startswith("meridian spawn --continue p1 --prompt-file ")
