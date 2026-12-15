import json
import re

import pytest

from meridian.lib.statusline.payload import StatuslineData, parse_payload
from meridian.lib.statusline.render import render_statusline


def test_statusline_parses_claude() -> None:
    assert parse_payload(
        "claude",
        json.dumps(
            {
                "model": {"display_name": "Claude"},
                "workspace": {"current_dir": "/workspace/project"},
                "cwd": "/unused",
                "context_window": {
                    "used_percentage": 29.4,
                    "total_input_tokens": 58_800,
                    "context_window_size": 200_500,
                },
                "rate_limits": {
                    "five_hour": {"used_percentage": 85},
                    "seven_day": {"used_percentage": 0},
                },
                "prompt_cache": {"warm": False, "expires_at": 100},
                "cost": {"total_cost_usd": 0.47},
            }
        ),
    ) == StatuslineData(
        model="Claude",
        cwd="/workspace/project",
        ctx_size_k=200,
        ctx_tokens_k=59,
        five_h_pct=85,
        seven_d_pct=0,
        cache_warm=False,
        cache_expires_at=100,
        cost_usd=0.47,
    )


@pytest.mark.parametrize(("model", "expected"), [("Gemini Pro", (25, 90)), ("Other", (30, 0))])
def test_statusline_parses_agy_quota_pool(model: str, expected: tuple[int, int]) -> None:
    assert parse_payload(
        "agy",
        json.dumps(
            {
                "model": {"id": model, "display_name": "Display"},
                "cwd": "/workspace/project",
                "context_window": {
                    "used_percentage": 45.7,
                    "total_input_tokens": 182_800,
                    "context_window_size": 1_000_000,
                },
                "quota": {
                    "gemini-5h": {"remaining_fraction": 0.75},
                    "gemini-weekly": {"remaining_fraction": 0.1},
                    "3p-5h": {"remaining_fraction": 0.7},
                    "3p-weekly": {"remaining_fraction": 1},
                },
                "vcs": {"branch": "feature"},
                "terminal_width": 100,
                "session_id": "ag1",
                "cost": {"total_usd": 0.19},
            }
        ),
    ) == StatuslineData(
        model="Display",
        cwd="/workspace/project",
        ctx_size_k=1000,
        five_h_pct=expected[0],
        seven_d_pct=expected[1],
        branch="feature",
        term_width=100,
        conversation_id="ag1",
        cost_usd=0.19,
        ctx_tokens_k=183,
    )


@pytest.mark.parametrize(
    "payload",
    [
        "",
        "<invalid JSON>",
        "[]",
        '{"model":[null],"workspace":0,"context_window":{"used_percentage":NaN}}',
    ],
)
def test_statusline_payload_ignores_malformed_input(payload: str) -> None:
    assert parse_payload("claude", payload) == StatuslineData()


def test_statusline_layout_colors_and_missing_fields() -> None:
    data = StatuslineData(
        model="Model",
        cwd="/tmp/repo",
        ctx_tokens_k=100,
        ctx_size_k=200,
        five_h_pct=85,
        seven_d_pct=59,
        branch="main",
        cost_usd=1.234,
    )
    line = render_statusline(
        data,
        harness="agy",
        segments=(
            "model",
            "context",
            "quota",
            "cache",
            "agent",
            "meridian_id",
            "cost",
            "cwd",
            "branch",
        ),
        agent="tech-\nlead",
        meridian_id="p123",
        width=78,
    )
    assert line == (
        "\x1b[36mModel\x1b[0m \x1b[33m100k/200k\x1b[0m 5h \x1b[31m85%\x1b[0m "
        "7d \x1b[32m59%\x1b[0m \x1b[38;5;111mtech-lead\x1b[0m \x1b[38;5;111mp123\x1b[0m "
        "\x1b[2m$1.23\x1b[0m \x1b[2mrepo\x1b[0m" + " " * 15 + "\x1b[35mmain\x1b[0m"
    )
    assert len(re.sub(r"\x1b\[[\d;]*m", "", line)) == 74
    assert render_statusline(StatuslineData(), harness="claude") == "\x1b[36m?\x1b[0m"
    # The token thresholds cap at 300k and 500k.
    assert render_statusline(
        StatuslineData(ctx_size_k=1000, ctx_tokens_k=300),
        harness="claude",
        segments=("context",),
    ) == ("\x1b[33m300k/1000k\x1b[0m")
    assert render_statusline(
        StatuslineData(ctx_size_k=1000, ctx_tokens_k=500),
        harness="claude",
        segments=("context",),
    ) == ("\x1b[31m500k/1000k\x1b[0m")


@pytest.mark.parametrize(
    ("harness", "width", "plain"),
    [
        ("claude", 19, "Model p123 main"),
        ("claude", 14, "Model main"),
        ("agy", 14, "Model tech-lead p123 main"),
    ],
)
def test_statusline_narrow_layout(harness: str, width: int, plain: str) -> None:
    data = StatuslineData(model="Model", branch="main", term_width=width)
    line = render_statusline(data, harness=harness, agent="tech-lead", meridian_id="p123")
    assert re.sub(r"\x1b\[[\d;]*m", "", line) == plain
    reordered = render_statusline(data, harness=harness, segments=("branch", "model"), width=80)
    assert re.sub(r"\x1b\[[\d;]*m", "", reordered) == "main Model"


@pytest.mark.parametrize(
    ("warm", "left", "segment"),
    [
        (True, 3690, "CW \x1b[32m1h1m\x1b[0m"),
        (True, 601, "CW \x1b[32m10m\x1b[0m"),
        (True, 600, "CW \x1b[33m10m\x1b[0m"),
        (True, 120, "CW \x1b[31m2m\x1b[0m"),
        (True, 119, "CW \x1b[31m119s\x1b[0m"),
        (True, 0, "CW \x1b[31mcold\x1b[0m"),
        (False, 500, "CW \x1b[31mcold\x1b[0m"),
        (None, 500, ""),
    ],
)
def test_statusline_cache_timer(warm: bool | None, left: int, segment: str) -> None:
    data = StatuslineData(cache_warm=warm, cache_expires_at=1000 + left)
    assert render_statusline(data, harness="claude", segments=["cache"], now=1000) == segment
