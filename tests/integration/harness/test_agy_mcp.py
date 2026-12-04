"""A synced agy plugin must expose the tool in runner-owned spawns."""

from datetime import timedelta
from pathlib import Path

import pytest
from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from mcp.types import TextContent

from meridian.lib.mcp.server import format_result
from meridian.lib.platform.python_module import module_argv


@pytest.mark.asyncio
async def test_agy_runner_serves_meridian_without_a_plugin_held_row(tmp_path: Path) -> None:
    command, *args = module_argv("meridian", "harness-mcp", "agy")
    params = StdioServerParameters(
        command=command,
        args=args,
        cwd=tmp_path,
        env={"_MERIDIAN_AGY_RUNNER": "1", "MERIDIAN_HOME": str(tmp_path / "state")},
    )
    async with (
        stdio_client(params) as (reader, writer),
        ClientSession(reader, writer, read_timeout_seconds=timedelta(seconds=10)) as client,
    ):
        await client.initialize()
        tools = await client.list_tools()
        assert [tool.name for tool in tools.tools] == ["meridian"]
        result = await client.call_tool("meridian", {"args": ["-h"]})
        assert not result.isError
        (content,) = result.content
        assert isinstance(content, TextContent)
        assert "Usage: meridian " in content.text


def test_two_servers_adopt_one_conversation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from concurrent.futures import ThreadPoolExecutor
    from threading import Event

    from meridian.lib.harness.agy import holds
    from meridian.lib.harness.agy.holds import ConversationHolds
    from meridian.lib.harness.agy.state import request_path, write_private_json
    from meridian.lib.state import session_store

    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path / "meridian"))
    monkeypatch.setenv("HOME", str(tmp_path / "home"))
    project = tmp_path / "project"
    project.mkdir()
    proc = tmp_path / "process"
    conversation = "agy-conversation"
    write_private_json(request_path(proc, conversation), {"role": "primary", "cwd": str(project)})
    native_chats = session_store.native_chats
    first_read = Event()
    peer_at_lock = Event()
    lock_file = holds.lock_file

    def overlap_reads(root: Path, native_id: str) -> tuple[str, ...]:
        chats = native_chats(root, native_id)
        if native_id == conversation and not chats and not first_read.is_set():
            first_read.set()
            assert peer_at_lock.wait(10), "peer never attempted adoption"
        return chats

    def observe_lock(path, *args, **kwargs):
        if first_read.is_set() and path.name == f"{conversation}.lock":
            peer_at_lock.set()
        return lock_file(path, *args, **kwargs)

    monkeypatch.setattr(session_store, "native_chats", overlap_reads)
    monkeypatch.setattr(holds, "lock_file", observe_lock)
    first, second = ConversationHolds(proc), ConversationHolds(proc)
    try:
        with ThreadPoolExecutor() as pool:
            first_result = pool.submit(first.row_for, conversation)
            assert first_read.wait(10)
            second_result = pool.submit(second.row_for, conversation)
            row = first_result.result()
            peer_row = second_result.result()
        assert native_chats(row.runtime_root, conversation) == (row.chat_id,)
        assert peer_row == row
    finally:
        first.close()
        second.close()


def test_first_background_launch_registers_mcp_before_exec(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import json
    import os
    import subprocess

    from tests.support.executables import prepend_fake_executables

    home = tmp_path / "home"
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path / "state"))
    prepend_fake_executables(monkeypatch, tmp_path, "agy")
    project = tmp_path / "project"
    project.mkdir()
    (project / "meridian.toml").write_text('[project]\nid = "agy-mcp-bg"\n')
    fake_agy = tmp_path / "fake-bin" / "agy"
    fake_agy.write_text(
        "#!/bin/sh\n"
        'if [ -n "$_MERIDIAN_AGY_RUNNER" ]; then\n'
        '  cat "$HOME/.gemini/config/mcp_config.json" > mcp-at-start.json\n'
        '  cat "$HOME/.gemini/antigravity-cli/settings.json" > settings-at-start.json\n'
        "fi\n"
    )

    def meridian(*args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            module_argv("meridian", *args),
            cwd=project,
            env=os.environ.copy(),
            text=True,
            capture_output=True,
            timeout=20,
            check=False,
        )

    launched = meridian(
        "--json", "--harness", "agy", "spawn", "--bg", "-m", "gemini-4-hydrogen-low", "-p", "test"
    )
    assert launched.returncode == 0, launched.stderr
    spawn_id = json.loads(launched.stdout)["spawn_id"]
    # The fake harness emits no session; wait for the worker to leave its snapshot and exit.
    meridian("spawn", "wait", spawn_id)
    config = json.loads((project / "mcp-at-start.json").read_text())
    assert config["mcpServers"]["meridian"]["args"] == ["harness-mcp", "agy"]
    settings = json.loads((project / "settings-at-start.json").read_text())
    assert "mcp(meridian/meridian)" in settings["permissions"]["allow"]


def test_tool_result_shows_stdout_stderr_and_exit_code() -> None:
    assert format_result("out\n", "", 0) == "out\n[exit code 0]"
    assert format_result("", "bad\n", 2) == "[stderr]\nbad\n[exit code 2]"
