import os
import signal

import pytest

from meridian.lib.platform.signals import (
    SignalCallbackReceiver,
    SignalCoordinator,
)


def _install_signal_spies(
    monkeypatch: pytest.MonkeyPatch,
) -> tuple[list[tuple[int, object]], list[tuple[int, signal.Signals]]]:
    import meridian.lib.platform.signals as signals_module

    installed: list[tuple[int, object]] = []
    kills: list[tuple[int, signal.Signals]] = []
    monkeypatch.setattr(
        signals_module.signal,
        "signal",
        lambda signum, handler: installed.append((signum, handler)),
    )
    monkeypatch.setattr(
        signals_module.os,
        "kill",
        lambda pid, signum: kills.append((pid, signum)),
    )
    return installed, kills


def test_signal_callback_receiver_sub_grace_stream_escalates_on_later_signal(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import meridian.lib.platform.signals as signals_module

    clock = {"now": 100.0}
    monkeypatch.setattr(signals_module.time, "monotonic", lambda: clock["now"])
    installed, kills = _install_signal_spies(monkeypatch)
    calls: list[signal.Signals] = []
    receiver = SignalCallbackReceiver(
        target_signals=(signal.SIGHUP,),
        callback=calls.append,
        escalate_on_repeat=True,
    )

    receiver.forward_signal(signal.SIGHUP)
    clock["now"] += 0.9
    receiver.forward_signal(signal.SIGHUP)
    clock["now"] += 0.9
    receiver.forward_signal(signal.SIGHUP)

    assert calls == [signal.SIGHUP, signal.SIGHUP]
    assert installed == [(signal.SIGHUP, signal.SIG_DFL)]
    assert kills == [(os.getpid(), signal.SIGHUP)]


def test_mask_termination_defers_then_redelivers_once_and_a_late_repeat_escapes(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import meridian.lib.platform.signals as signals_module

    clock = {"now": 100.0}
    monkeypatch.setattr(signals_module.time, "monotonic", lambda: clock["now"])
    seen: list[str] = []
    previous = signal.signal(signal.SIGINT, lambda *_: seen.append("previous"))
    try:
        coordinator = SignalCoordinator()
        with coordinator.mask_termination():
            os.kill(os.getpid(), signal.SIGINT)
            os.kill(os.getpid(), signal.SIGINT)  # a burst counts once
            assert seen == []
            assert coordinator.deferred_signal() == signal.SIGINT
            clock["now"] += 1.5
            os.kill(os.getpid(), signal.SIGINT)  # a deliberate repeat force-quits
            assert seen == ["previous"]
            assert coordinator.deferred_signal() is None
        assert seen == ["previous"]

        with coordinator.mask_termination():
            os.kill(os.getpid(), signal.SIGINT)
        assert seen == ["previous", "previous"]
    finally:
        signal.signal(signal.SIGINT, previous)
