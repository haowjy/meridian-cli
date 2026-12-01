"""Outstanding stdin turns hold agy open through earlier results."""

from meridian.lib.harness.connections.base import RawHarnessEvent
from meridian.lib.streaming.completion_contracts import DiagnosticBlocker


class AgyNativeTaskSource:
    def __init__(self) -> None:
        self._pending = 0
        self._generation = 0

    def sent(self) -> None:
        # Count before writing: a result may arrive as soon as stdin drains.
        self._pending += 1
        self._generation += 1

    def observe_event(self, event: RawHarnessEvent) -> None:
        if event.event_type == "result":
            self._pending -= 1
            self._generation += 1

    @property
    def blockers(self) -> tuple[DiagnosticBlocker, ...]:
        if self._pending > 0:
            return (DiagnosticBlocker(source="native_task", code="awaiting_followup_result"),)
        return ()

    @property
    def cleared_in_turn(self) -> bool:
        return False

    @property
    def generation(self) -> int:
        return self._generation
