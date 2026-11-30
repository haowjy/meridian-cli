"""Signal ownership for the complete lifetime of a spawn's row."""

import signal
from collections.abc import Callable, Generator
from contextlib import contextmanager
from contextvars import ContextVar
from threading import current_thread, main_thread

from meridian.lib.platform.signals import (
    CANCEL_SIGNALS,
    SignalCallbackReceiver,
    signal_coordinator,
    signal_to_exit_code,
)


class SpawnCancellation:
    def __init__(self) -> None:
        self.received_signal: signal.Signals | None = None
        self._listeners: set[Callable[[signal.Signals], None]] = set()

    @property
    def exit_code(self) -> int | None:
        if current_thread() is not main_thread():
            return None
        return signal_to_exit_code(self.received_signal or signal_coordinator().deferred_signal())

    def receive(self, signum: signal.Signals) -> None:
        if self.received_signal is None:
            self.received_signal = signum
        for listener in tuple(self._listeners):
            listener(self.received_signal)

    def subscribe(self, listener: Callable[[signal.Signals], None]) -> Callable[[], None]:
        self._listeners.add(listener)
        if self.received_signal is not None:
            listener(self.received_signal)
        return lambda: self._listeners.discard(listener)


_current: ContextVar[SpawnCancellation | None] = ContextVar("spawn_cancellation", default=None)


def current_spawn_cancellation() -> SpawnCancellation | None:
    # A worker must not inherit its server's signal state through copied context.
    return _current.get() if current_thread() is main_thread() else None


@contextmanager
def spawn_signal_scope() -> Generator[SpawnCancellation, None, None]:
    cancellation = SpawnCancellation()
    if current_thread() is not main_thread():
        yield cancellation
        return
    coordinator = signal_coordinator()
    receiver = SignalCallbackReceiver(target_signals=CANCEL_SIGNALS, callback=cancellation.receive)
    token = _current.set(cancellation)
    coordinator.register_receiver(receiver)
    try:
        yield cancellation
    finally:
        with coordinator.mask_termination():
            coordinator.unregister_receiver(receiver)
            _current.reset(token)
