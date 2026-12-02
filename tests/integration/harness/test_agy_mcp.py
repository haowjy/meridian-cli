"""A synced agy plugin must expose the tool in runner-owned spawns."""

from datetime import timedelta
from pathlib import Path

import pytest
from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from mcp.types import TextContent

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
