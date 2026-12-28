"""Run the real Pi RPC transport against a scripted executable."""

from __future__ import annotations

import os
import sys
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from pathlib import Path
from textwrap import indent
from typing import TYPE_CHECKING

from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.connections.base import ConnectionConfig, RawHarnessEvent
from meridian.lib.harness.connections.pi_rpc import PiRpcConnection, PiRpcTimingPolicy
from meridian.lib.harness.pi_drain import PiDrainCoordinator
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.streaming import spawn_manager
from meridian.lib.streaming.drain_coordinator import DrainStep
from meridian.lib.streaming.drain_plan_factory import build_drain_plan
from meridian.lib.streaming.spawn_manager import SpawnManager
from tests.support.fakes import FakeClock
from tests.support.history import warm_history_index
from tests.support.launch_paths import launch_paths
from tests.support.pi import NoopControlServer, start_row
from tests.support.pi_extensions import configure_pi_extension_projection
from tests.support.resident_drain import wait_until

if TYPE_CHECKING:
    import pytest

_HELP = (
    "--mode rpc --model --system-prompt --append-system-prompt --session --session-id --fork "
    "--session-dir --no-extensions -e --extension PI_CODING_AGENT_SESSION_DIR"
)


class PiRpcHarness:
    def __init__(
        self,
        root: Path,
        monkeypatch: pytest.MonkeyPatch,
        *,
        on_prompt: str = "pass",
        startup: str = "",
        prompt: str = "FIRST",
        log_commands: bool = False,
        spec: ResolvedLaunchSpec | None = None,
    ) -> None:
        configure_pi_extension_projection(monkeypatch, root)
        self.root = root
        self.spawn_id = SpawnId("p1")
        self.clock = FakeClock(100.0)
        self.commands = root / "commands.jsonl"
        self.output: list[RawHarnessEvent] = []
        self.settled_turns = 0
        self.timing = PiRpcTimingPolicy(clock=self.clock)
        self.connection = PiRpcConnection(timing=self.timing)
        self.spec = spec or ResolvedLaunchSpec(harness="pi", prompt=prompt)
        shim = root / "pi"
        shim.write_text(
            f"#!{sys.executable}\nimport json, os, sys\n"
            "def emit(**payload): print(json.dumps(payload), flush=True)\n"
            "if '--version' in sys.argv[1:]: print('pi 1.1.0'); raise SystemExit\n"
            f"if '--help' in sys.argv[1:]: print({_HELP!r}); raise SystemExit\n"
            f"{startup}\n"
            "prompt_count = 0\n"
            "for line in sys.stdin:\n"
            "    command = json.loads(line)\n"
            + (
                f"    with open({str(self.commands)!r}, 'a') as log: log.write(line)\n"
                if log_commands
                else ""
            )
            + "    if command['type'] == 'abort': raise SystemExit\n"
            "    if command['type'] != 'prompt': continue\n"
            "    prompt_count += 1\n" + indent(on_prompt, "    ") + "\n",
            encoding="utf8",
        )
        shim.chmod(0o755)
        self.config = ConnectionConfig(
            harness_id=HarnessId.PI,
            prompt=prompt,
            control_root=root,
            launch=launch_paths(root, self.spawn_id),
            pi_session_role="spawned",
            child_env={**os.environ, "MERIDIAN_PI_BINARY": str(shim)},
        )
        start_row(root, str(self.spawn_id), HarnessId.PI, None)

    @asynccontextmanager
    async def process(
        self, connection: PiRpcConnection | None = None
    ) -> AsyncIterator[PiRpcConnection]:
        connection = connection or self.connection
        try:
            await connection.start(self.config, self.spec)
            yield connection
        finally:
            await connection.stop()

    @asynccontextmanager
    async def manager(
        self, monkeypatch: pytest.MonkeyPatch, *, track_settled_turns: bool = False
    ) -> AsyncIterator[SpawnManager]:
        def on_step(step: DrainStep) -> None:
            if isinstance(step, RawHarnessEvent) and step.event_type == "agent_settled":
                self.settled_turns += 1

        def build(**kwargs):
            plan = build_drain_plan(
                **kwargs,
                clock=self.clock,
                on_step=on_step if track_settled_turns else None,
            )
            assert isinstance(plan.coordinator, PiDrainCoordinator)
            self.coordinator = plan.coordinator
            return plan

        monkeypatch.setattr(spawn_manager, "build_drain_plan", build)
        warm_history_index(self.root)

        async def start_connection(
            config: ConnectionConfig, spec: ResolvedLaunchSpec
        ) -> PiRpcConnection:
            await self.connection.start(config, spec)
            return self.connection

        manager = SpawnManager(
            runtime_root=self.root,
            project_root=self.root,
            start_connection=start_connection,
            control_server_factory=lambda *_: NoopControlServer(),
        )
        manager.register_event_hook(self.spawn_id, self.output.append)
        try:
            await manager.start_spawn(self.config, self.spec)
            yield manager
        finally:
            await manager.shutdown()

    async def stabilize(self, settled_turns: int | None = None) -> None:
        await wait_until(
            lambda: (
                (settled_turns is None or self.settled_turns == settled_turns)
                and self.coordinator._coordinator.state.phase == "stabilizing"
            ),
            description="Pi stabilization after assessed evidence",
        )
        # The drain's timer for the window is the only one now. Advance after it sleeps:
        # a drain that finds the window already over sleeps 1 ms on a clock nobody moves.
        await wait_until(lambda: self.clock.next_deadline() is not None, description="Pi timer")
        deadline = self.clock.next_deadline()
        assert deadline is not None
        self.clock.advance(deadline - self.clock.monotonic() + 0.001)

    def expire_first_event_window(self) -> None:
        """Move past the first-event deadline, which ``start`` has already set."""
        # The whole window, not the next timer: the drain's descendant poll is due sooner.
        self.clock.advance(self.timing.first_event_timeout_seconds + 0.001)
