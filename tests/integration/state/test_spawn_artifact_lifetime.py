"""Uncertain delivery must not be silently retried."""

from pathlib import Path

import pytest

from meridian.lib.core.delivery import DeliveryError
from meridian.lib.harness.control_action import ControlActionCoordinator, ControlActionType
from tests.support.launch_paths import launch_paths
from tests.support.state_fixtures import spawn_row


@pytest.mark.asyncio
async def test_regression_failure_after_send_is_not_resent_and_warns_sender(tmp_path: Path) -> None:
    """A failure that may follow the write is sent once, and the sender is told."""
    runtime_root = tmp_path / "runtime"
    spawn_row(runtime_root, spawn_id="p1")
    coordinator = ControlActionCoordinator(launch=launch_paths(runtime_root, "p1"))
    sends = 0

    async def _send() -> None:
        nonlocal sends
        sends += 1
        raise ConnectionResetError("reset by peer")

    with pytest.raises(DeliveryError, match=r"may have arrived and was not resent"):
        await coordinator.run_action(
            action=ControlActionType.INJECT, payload={"text": "x"}, source="test", send=_send
        )

    assert sends == 1
