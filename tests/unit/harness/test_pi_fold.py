from meridian.lib.harness.connections.base import RawHarnessEvent
from meridian.lib.harness.extractors.pi import PI_EXTRACTOR


def test_pi_message_end_folds_report_and_usage_without_native_history() -> None:
    fold = PI_EXTRACTOR.create_fold()
    fold(
        RawHarnessEvent(
            harness_id="pi",
            event_type="message_end",
            payload={
                "message": {
                    "role": "assistant",
                    "content": [{"type": "text", "text": "streamed report"}],
                    "usage": {"input": 7, "output": 9},
                },
            },
        )
    )

    assert fold.facts.final_text == "streamed report"
    usage = fold.facts.usage
    assert usage is not None
    assert (usage.input_tokens, usage.output_tokens) == (7, 9)
