import signal

from meridian.lib.launch.streaming_runner import StreamingRunConclusion


def test_terminal_facts_treat_signal_without_terminal_as_cancelled() -> None:
    conclusion = StreamingRunConclusion(exit_code=0, failure_reason=None)

    facts = conclusion.terminal_facts(received_signal=signal.SIGINT)
    assert facts.exit_code == 0
    assert facts.failure_reason is None
    assert facts.cancellation_observed is True
