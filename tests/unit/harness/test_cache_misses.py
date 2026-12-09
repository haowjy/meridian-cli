from __future__ import annotations

import json

from meridian.lib.harness.cost import CacheMissCounter


def test_claude_streaming_dedup_and_compaction_exclusion() -> None:
    counter = CacheMissCounter("claude")
    # Turn 0: two streaming events sharing message.id — last one wins.
    counter.observe(
        {
            "message": {
                "id": "msg_0",
                "usage": {
                    "cache_read_input_tokens": 0,
                    "cache_creation_input_tokens": 1000,
                    "input_tokens": 100,
                },
            }
        }
    )
    counter.observe(
        {
            "message": {
                "id": "msg_0",
                "usage": {
                    "cache_read_input_tokens": 0,
                    "cache_creation_input_tokens": 20_000,
                    "input_tokens": 200,
                },
            }
        }
    )
    # Turn 1: cache hit (20k read).
    counter.observe(
        {
            "message": {
                "id": "msg_1",
                "usage": {
                    "cache_read_input_tokens": 20_000,
                    "cache_creation_input_tokens": 1_000,
                    "input_tokens": 100,
                },
            }
        }
    )
    # Turn 2: compaction shrinks context below 60% of prior — not a miss.
    counter.observe(
        {
            "message": {
                "id": "msg_2",
                "usage": {
                    "cache_read_input_tokens": 0,
                    "cache_creation_input_tokens": 8_000,
                    "input_tokens": 100,
                },
            }
        }
    )
    # Turn 3: real cache bust (same context size, 0 cache read).
    counter.observe(
        {
            "message": {
                "id": "msg_3",
                "usage": {
                    "cache_read_input_tokens": 0,
                    "cache_creation_input_tokens": 8_500,
                    "input_tokens": 100,
                },
            }
        }
    )
    assert counter.finish() == 1


def test_codex_sequence_does_not_collide_keys() -> None:
    counter = CacheMissCounter("codex")
    # 20 alternating warm/busted turns where event dicts are immediately discarded.
    for i in range(20):
        cached = 0 if i % 2 == 1 else 15_000
        counter.observe(
            {
                "payload": {
                    "info": {
                        "last_token_usage": {
                            "input_tokens": 16_000,
                            "cached_input_tokens": cached,
                        }
                    }
                }
            }
        )
    assert counter.finish() == 10


def test_pi_and_opencode_v1_v2_shapes() -> None:
    pi = CacheMissCounter("pi")
    pi.observe({"message": {"usage": {"cacheRead": 0, "cacheWrite": 12_000, "input": 100}}})
    pi.observe({"message": {"usage": {"cacheRead": 0, "cacheWrite": 13_000, "input": 100}}})
    assert pi.finish() == 1

    oc_v2 = CacheMissCounter("opencode")
    oc_v2.observe({"data": {"tokens": {"input": 100, "cache": {"read": 0, "write": 10_000}}}})
    oc_v2.observe({"data": {"tokens": {"input": 100, "cache": {"read": 10_000, "write": 500}}}})
    oc_v2.observe({"data": {"tokens": {"input": 100, "cache": {"read": 0, "write": 11_000}}}})
    assert oc_v2.finish() == 1

    oc_v1 = CacheMissCounter("opencode")
    oc_v1.observe(
        {
            "table": "message",
            "row": {
                "id": "m1",
                "data": json.dumps(
                    {"tokens": {"input": 100, "cache": {"read": 0, "write": 9_000}}}
                ),
            },
        }
    )
    oc_v1.observe(
        {
            "table": "message",
            "row": {
                "id": "m2",
                "data": json.dumps(
                    {"tokens": {"input": 100, "cache": {"read": 0, "write": 9_500}}}
                ),
            },
        }
    )
    assert oc_v1.finish() == 1


def test_unhashable_id_and_empty_stream() -> None:
    counter = CacheMissCounter("claude")
    assert counter.finish() is None
    counter.observe(
        {
            "message": {
                "id": ["not", "hashable"],
                "usage": {"cache_read_input_tokens": 0, "cache_creation_input_tokens": 10_000},
            }
        }
    )
    assert counter.finish() == 0
