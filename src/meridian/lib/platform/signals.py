import os
import signal
import time
from collections.abc import Callable, Generator
from contextlib import contextmanager
from threading import Lock, RLock, current_thread, main_thread
from types import FrameType
from typing import Final, Protocol, cast, overload

# A stop from outside a launch: a kill, or a closed terminal. A launch handles a SIGHUP as it
# does a SIGTERM; left at its default, it would kill the runner before it records the cancel.
STOP_SIGNALS: Final[tuple[signal.Signals, ...]] = (signal.SIGTERM, signal.SIGHUP)
# Every signal that cancels a launch. A primary leaves SIGINT out: its TUI owns Ctrl-C.
# The same signals are deferred for the length of a ``mask_termination`` section, then
# re-delivered, so none of them can kill a runner halfway through its terminal write.
CANCEL_SIGNALS: Final[tuple[signal.Signals, ...]] = (signal.SIGINT, *STOP_SIGNALS)
# A repeat of a deferred signal this long after the first one is a deliberate force-quit and
# passes through the mask; a closer repeat is a burst (a closing terminal sends SIGHUP twice).
MASK_ESCAPE_GRACE_SECS: Final = 1.0


@overload
def signal_to_exit_code(received_signal: signal.Signals) -> int: ...
@overload
def signal_to_exit_code(received_signal: None) -> None: ...
def signal_to_exit_code(received_signal: signal.Signals | None) -> int | None:
    """Shell convention for death by signal: 128 + signal number."""

    return None if received_signal is None else 128 + received_signal.value


class SignalReceiver(Protocol):
    @property
    def target_signals(self) -> tuple[signal.Signals, ...]: ...

    def forward_signal(self, signum: signal.Signals) -> None: ...


class SignalCallbackReceiver:
    def __init__(
        self,
        *,
        target_signals: tuple[signal.Signals, ...],
        callback: Callable[[signal.Signals], None],
        escalate_on_repeat: bool = False,
        escalate_repeat_grace_secs: float = 1.0,
    ) -> None:
        self._target_signals = tuple(target_signals)
        self._callback = callback
        self._escalate_on_repeat = escalate_on_repeat
        self._escalate_repeat_grace_secs = escalate_repeat_grace_secs
        self._first_seen_seconds: dict[signal.Signals, float] = {}

    @property
    def target_signals(self) -> tuple[signal.Signals, ...]:
        return self._target_signals

    def forward_signal(self, signum: signal.Signals) -> None:
        if self._escalate_on_repeat:
            now = time.monotonic()
            first_seen = self._first_seen_seconds.get(signum)
            if first_seen is None:
                self._first_seen_seconds[signum] = now
            # A delayed repeat is a force-quit; terminal close can send a rapid burst.
            elif now - first_seen >= self._escalate_repeat_grace_secs:
                signal.signal(signum, signal.SIG_DFL)
                os.kill(os.getpid(), signum)
                return
        self._callback(signum)


class SignalCoordinator:
    """Process-global signal demultiplexer for active receivers."""

    def __init__(self) -> None:
        self._lock = RLock()
        self._receivers: set[SignalReceiver] = set()
        self._previous_handlers: dict[signal.Signals, signal.Handlers] = {}
        self._installed_signals: set[signal.Signals] = set()
        self._termination_mask_depth = 0
        # First arrival time of each signal deferred by the current mask, in arrival order.
        self._deferred_termination: dict[signal.Signals, float] = {}

    def register_receiver(self, receiver: SignalReceiver) -> None:
        with self._lock:
            if current_thread() is not main_thread():
                return
            self._receivers.add(receiver)
            self._reconcile_handlers_locked()

    def unregister_receiver(self, receiver: SignalReceiver) -> None:
        with self._lock:
            self._receivers.discard(receiver)
            self._reconcile_handlers_locked()

    @contextmanager
    def mask_termination(self) -> Generator[None, None, None]:
        # Only the main thread can change handlers; otherwise a mask could swallow its signal.
        if current_thread() is not main_thread():
            yield
            return
        try:
            with self._lock:
                self._termination_mask_depth += 1
                self._reconcile_handlers_locked()
            yield
        finally:
            with self._lock:
                self._termination_mask_depth -= 1
                self._reconcile_handlers_locked()
                deferred = (
                    tuple(self._deferred_termination) if self._termination_mask_depth == 0 else ()
                )
                if deferred:
                    self._deferred_termination = {}
            for signum in deferred:
                os.kill(os.getpid(), signum)

    def deferred_signal(self) -> signal.Signals | None:
        with self._lock:
            return next(iter(self._deferred_termination), None)

    def _desired_signals_locked(self) -> set[signal.Signals]:
        desired: set[signal.Signals] = set()
        for receiver in self._receivers:
            desired.update(receiver.target_signals)
        if self._termination_mask_depth > 0:
            desired.update(CANCEL_SIGNALS)
        return desired

    def _reconcile_handlers_locked(self) -> None:

        desired = self._desired_signals_locked()
        if desired == self._installed_signals:
            return

        if current_thread() is not main_thread():
            # Signal handlers can only be changed from the main thread.
            return

        for signum in desired - self._installed_signals:
            previous = cast("signal.Handlers", signal.getsignal(signum))
            if previous == signal.SIG_IGN:
                continue
            self._previous_handlers[signum] = previous
            signal.signal(signum, self._on_signal)
            self._installed_signals.add(signum)
        for signum in self._installed_signals - desired:
            signal.signal(signum, self._previous_handlers.pop(signum, signal.SIG_DFL))
            self._installed_signals.discard(signum)

    def _dispatch_previous_handler(
        self,
        signum: signal.Signals,
        frame: FrameType | None,
        previous_handler: signal.Handlers,
    ) -> None:
        if previous_handler == signal.SIG_IGN:
            return
        if previous_handler == signal.SIG_DFL:
            # Re-emit to preserve default process semantics when no receivers are active.
            signal.signal(signum, signal.SIG_DFL)
            try:
                os.kill(os.getpid(), signum)
            finally:
                with self._lock:
                    if signum in self._installed_signals:
                        signal.signal(signum, self._on_signal)
            return
        if callable(previous_handler):
            previous_handler(signum.value, frame)

    def _on_signal(self, raw_signum: int, frame: FrameType | None) -> None:
        signum = signal.Signals(raw_signum)
        with self._lock:
            previous_handler = self._previous_handlers.get(signum, signal.SIG_DFL)
            if signum in CANCEL_SIGNALS and self._termination_mask_depth > 0:
                now = time.monotonic()
                first_seen = self._deferred_termination.setdefault(signum, now)
                if now - first_seen < MASK_ESCAPE_GRACE_SECS:
                    return
                # A deliberate repeat: force-quit through the pre-mask handler, and do not
                # re-deliver it again on unmask.
                del self._deferred_termination[signum]
                receivers = ()
            else:
                receivers = tuple(
                    receiver for receiver in self._receivers if signum in receiver.target_signals
                )

        if receivers:
            for receiver in receivers:
                receiver.forward_signal(signum)
            return

        self._dispatch_previous_handler(signum, frame, previous_handler)


_COORDINATOR_LOCK = Lock()
_coordinator: SignalCoordinator | None = None


def signal_coordinator() -> SignalCoordinator:

    global _coordinator
    if _coordinator is None:
        with _COORDINATOR_LOCK:
            if _coordinator is None:
                _coordinator = SignalCoordinator()
    return _coordinator
