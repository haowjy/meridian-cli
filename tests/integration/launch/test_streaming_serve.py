# qa-validated: test-suite-redesign
from __future__ import annotations

import asyncio
import signal
from collections.abc import Callable, Generator
from pathlib import Path

import pytest

from meridian.cli import streaming_serve as streaming_serve_module
from meridian.cli.invocation import GlobalOptions, invocation_scope
from meridian.cli.output import OutputConfig
from meridian.lib.core.execution_policy import ResolvedExecutionPolicy
from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.connections.base import ConnectionConfig
from meridian.lib.launch import streaming_runner
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.ops.runtime import resolve_runtime_root
from meridian.lib.state.spawn_store import get_spawn
from meridian.lib.streaming import spawn_manager
from meridian.lib.streaming.spawn_manager import DrainOutcome
from tests.support.fixtures import write_agent, write_minimal_mars_config
from tests.support.launch import stub_bundle_request_and_resolve
from tests.support.launch_paths import launch_paths
from tests.support.pi import NoopControlServer
from tests.support.resident_drain import FakeResidentConnection


@pytest.fixture(autouse=True)
def _streaming_serve_cli_context(monkeypatch: pytest.MonkeyPatch) -> Generator[None]:
    stub_bundle_request_and_resolve(
        monkeypatch,
        model="gpt-5.4",
        harness=HarnessId.CODEX,
        harness_model="gpt-5.4",
    )
    with invocation_scope(GlobalOptions(output=OutputConfig(format="text"))):
        yield


@pytest.mark.asyncio
async def test_streaming_serve_shutdown_finalizes_once_as_cancelled(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    write_minimal_mars_config(tmp_path)
    runtime_root = resolve_runtime_root(tmp_path)
    helper_calls: list[tuple[str, str]] = []
    codex_home = tmp_path / "codex-home"
    monkeypatch.setenv("CODEX_HOME", codex_home.as_posix())
    write_agent(
        tmp_path,
        name="lead",
        model="gpt-5.4",
        harness="codex",
        sandbox="workspace-write",
        subagents=("reviewer",),
    )
    stub_bundle_request_and_resolve(
        monkeypatch,
        model="gpt-5.4",
        harness=HarnessId.CODEX,
        harness_model="gpt-5.4",
        execution_policy=ResolvedExecutionPolicy(sandbox="workspace-write"),
    )

    async def _run_streaming_spawn(**kwargs: object) -> DrainOutcome:
        helper_calls.append((str(kwargs["spawn_id"]), str(kwargs["runtime_root"])))
        return DrainOutcome(status="cancelled", exit_code=1)

    monkeypatch.setattr(streaming_serve_module, "run_streaming_spawn", _run_streaming_spawn)

    await streaming_serve_module.streaming_serve("codex", "hello", agent="lead")

    assert helper_calls == [("p1", str(runtime_root))]
    row = get_spawn(runtime_root, "p1")
    assert row is not None
    assert row.status == "cancelled"
    assert row.terminal.exit_code == 1


@pytest.mark.asyncio
@pytest.mark.parametrize("run_fails", [False, True])
async def test_enrichment_failure_never_blocks_terminal_write(tmp_path, monkeypatch, run_fails):
    async def run(**kwargs):
        if run_fails:
            raise RuntimeError("original run error")
        return DrainOutcome(status="succeeded", exit_code=0)

    def enrich(**kwargs):
        raise OSError("report disk failed")

    monkeypatch.setattr(streaming_serve_module, "run_streaming_spawn", run)
    monkeypatch.setattr(streaming_serve_module, "enrich_finalize", enrich)
    if run_fails:
        with pytest.raises(RuntimeError, match="original run error"):
            await streaming_serve_module.streaming_serve("codex", "hello")
    else:
        await streaming_serve_module.streaming_serve("codex", "hello")
    row = get_spawn(resolve_runtime_root(tmp_path), "p1")
    assert row.status == ("failed" if run_fails else "succeeded")
    assert row.terminal.input_tokens is None
    assert row.terminal.error == ("original run error" if run_fails else None)


@pytest.mark.asyncio
async def test_streaming_runner_cancels_with_the_received_signal_status(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    cancels: list[None] = []

    class Connection(FakeResidentConnection):
        async def send_cancel(self) -> None:
            cancels.append(None)

    connection = Connection(HarnessId.CODEX)

    def receive_sigterm(
        loop: asyncio.AbstractEventLoop,
        shutdown: asyncio.Event,
        received: list[signal.Signals | None],
    ) -> Callable[[], None]:
        received[0] = signal.SIGTERM
        shutdown.set()
        return lambda: None

    monkeypatch.setattr(spawn_manager, "ControlSocketServer", lambda *_, **__: NoopControlServer())
    monkeypatch.setattr(
        "meridian.lib.harness.connections.get_connection_class",
        lambda *_args, **_kwargs: lambda **_options: connection,
    )
    monkeypatch.setattr(streaming_runner, "_receive_cancel_signals", receive_sigterm)

    spawn_id = SpawnId("p-test-signal")
    outcome = await streaming_runner.run_streaming_spawn(
        config=ConnectionConfig(
            launch=launch_paths(tmp_path, spawn_id),
            harness_id=HarnessId.CODEX,
            prompt="hello",
            control_root=tmp_path,
            child_env={},
        ),
        spec=ResolvedLaunchSpec(prompt="hello"),
        runtime_root=resolve_runtime_root(tmp_path),
        project_root=tmp_path,
        spawn_id=spawn_id,
        startup_timeout_seconds=5.0,
    )

    assert (outcome.status, outcome.exit_code) == ("cancelled", 143)
    assert len(cancels) == 1
