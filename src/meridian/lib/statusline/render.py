"""Render the per-turn statusline without importing Meridian's command tree."""

from __future__ import annotations

import os
import re
import subprocess
import sys
import time
from collections.abc import Sequence
from pathlib import Path

from meridian.lib.harness.statusline_identity import StatuslineIdentity, resolve_statusline_identity
from meridian.lib.statusline.fast_config import DEFAULT_SEGMENTS, load_fast_statusline_config
from meridian.lib.statusline.payload import StatuslineData, parse_payload

_GREEN = "\033[32m"
_YELLOW = "\033[33m"
_RED = "\033[31m"
_CYAN = "\033[36m"
_MAGENTA = "\033[35m"
_DIM = "\033[2m"
_ID = "\033[38;5;111m"
_WORK = "\033[38;5;180m"
_RESET = "\033[0m"
_COLOR = re.compile(r"\033\[[\d;]*m")

SAMPLE_PAYLOADS: dict[str, dict[str, object]] = {
    "claude": {
        "model": {"display_name": "Claude Opus"},
        "workspace": {"current_dir": "/work/meridian-cli"},
        "context_window": {
            "used_percentage": 12,
            "total_input_tokens": 46_693,
            "context_window_size": 1_000_000,
        },
        "rate_limits": {
            "five_hour": {"used_percentage": 61},
            "seven_day": {"used_percentage": 22},
        },
        "prompt_cache": {"warm": True, "expires_at": int(time.time()) + 780},
        "cost": {"total_cost_usd": 0.74},
    },
    "agy": {
        "model": {"id": "gemini-pro", "display_name": "Gemini Pro"},
        "workspace": {"current_dir": "/work/meridian-cli"},
        "context_window": {
            "used_percentage": 14.24,
            "total_input_tokens": 56_960,
            "context_window_size": 1_048_576,
        },
        "quota": {
            "gemini-5h": {"remaining_fraction": 0.67},
            "gemini-weekly": {"remaining_fraction": 0.14},
        },
        "vcs": {"branch": "feat/statusline"},
        "terminal_width": 96,
        "cost": {"total_usd": 0.29},
        "conversation_id": "sample-conversation",
    },
}


def _colored(color: str, value: str) -> str:
    return color + value + _RESET


def _display_text(value: str) -> str:
    # Never pass terminal controls from a payload, row or branch name through to stdout.
    return "".join(char for char in value if char.isprintable())


def _pct_color(value: int, warn: int, critical: int) -> str:
    return _RED if value >= critical else _YELLOW if value >= warn else _GREEN


def _quota(label: str, pct: int | None) -> str:
    return f"{label} {_colored(_pct_color(pct, 60, 85), f'{pct}%')}" if pct is not None else ""


def _cache(data: StatuslineData, now: float | None) -> str:
    if data.cache_warm is False:
        return f"CW {_colored(_RED, 'cold')}"
    if not data.cache_warm or data.cache_expires_at is None:
        return ""
    left = data.cache_expires_at - int(time.time() if now is None else now)
    if left <= 0:
        return f"CW {_colored(_RED, 'cold')}"
    if left >= 3600:
        remaining = f"{left // 3600}h{left % 3600 // 60}m"
    elif left >= 120:
        remaining = f"{left // 60}m"
    else:
        remaining = f"{left}s"
    color = _GREEN if left > 600 else _YELLOW if left > 120 else _RED
    return f"CW {_colored(color, remaining)}"


def _git_branch(cwd: str) -> str:
    try:
        return subprocess.run(
            ["git", "-C", cwd, "branch", "--show-current"],
            capture_output=True,
            text=True,
            timeout=0.5,
            check=False,
        ).stdout.strip()
    except (OSError, ValueError, subprocess.SubprocessError):
        return ""


def _visible_length(value: str) -> int:
    return len(_COLOR.sub("", value))


def _truncate_work(text: str, max_len: int) -> str:
    if len(text) <= max_len:
        return text
    if max_len <= 1:
        return "…"[:max_len]
    return text[: max_len - 1] + "…"


def render_statusline(
    data: StatuslineData,
    *,
    harness: str,
    segments: Sequence[str] = DEFAULT_SEGMENTS,
    agent: str = "",
    meridian_id: str = "",
    work: str = "",
    now: float | None = None,
    width: int | None = None,
    git_branch_lookup: bool = True,
) -> str:
    branch = data.branch
    if not branch and data.cwd and git_branch_lookup and "branch" in segments:
        branch = _git_branch(data.cwd)
    branch = _display_text(branch)

    context = ""
    if data.ctx_tokens_k is not None and data.ctx_size_k:
        tokens, size = data.ctx_tokens_k, data.ctx_size_k
        color = (
            _RED
            if tokens >= min(size * 0.7, 500)
            else _YELLOW
            if tokens >= min(size * 0.5, 300)
            else _GREEN
        )
        context = _colored(color, f"{tokens}k/{size}k")
    elif data.ctx_pct is not None:
        text = f"{data.ctx_pct}%" + (f"/{data.ctx_size_k}k" if data.ctx_size_k else "")
        context = _colored(_pct_color(data.ctx_pct, 40, 60), text)
    # Claude Code already names the agent on the prompt border.
    profile = _display_text(agent) if harness != "claude" else ""
    mid = _display_text(meridian_id)
    work_text = _display_text(work)
    rendered = {
        "model": _colored(_CYAN, _display_text(data.model) or "?"),
        "context": context,
        "quota": " ".join(
            filter(None, (_quota("5h", data.five_h_pct), _quota("7d", data.seven_d_pct)))
        ),
        "cache": _cache(data, now) if "cache" in segments else "",
        "agent": _colored(_ID, profile) if profile else "",
        "meridian_id": _colored(_ID, mid) if mid else "",
        "work": _colored(_WORK, work_text) if work_text else "",
        "cost": _colored(_DIM, f"${data.cost_usd:.2f}") if data.cost_usd is not None else "",
        "cwd": _colored(_DIM, _display_text(Path(data.cwd).name)) if data.cwd else "",
        "branch": _colored(_MAGENTA, branch) if branch else "",
    }
    shown = [segment for segment in segments if rendered.get(segment)]
    cols = width if width is not None else data.term_width
    usable = cols - 4 if cols is not None and 4 < cols <= 65535 else 0
    if not shown or shown[-1] != "branch":
        line = " ".join(rendered[segment] for segment in shown)
        if usable and "work" in shown:
            overflow = _visible_length(line) - usable
            if overflow > 0:
                target = max(6, len(work_text) - overflow)
                if target < len(work_text):
                    rendered["work"] = _colored(_WORK, _truncate_work(work_text, target))
                    line = " ".join(rendered[segment] for segment in shown)
        return line

    left_segments = shown[:-1]
    left = " ".join(rendered[segment] for segment in left_segments)
    gap = usable - _visible_length(left) - len(branch)
    if usable and gap < 1 and "work" in left_segments:
        target = max(6, len(work_text) + gap - 1)
        if target < len(work_text):
            rendered["work"] = _colored(_WORK, _truncate_work(work_text, target))
            left = " ".join(rendered[segment] for segment in left_segments)
            gap = usable - _visible_length(left) - len(branch)
    if usable and harness == "claude" and gap < 1 and "meridian_id" in left_segments:
        left_segments = [segment for segment in left_segments if segment != "meridian_id"]
        left = " ".join(rendered[segment] for segment in left_segments)
        gap = usable - _visible_length(left) - len(branch)
    padding = " " * gap if gap >= 1 else " " if left else ""
    return left + padding + rendered["branch"]


def run_render_fast_path(argv: Sequence[str]) -> int:
    harness = ""
    if len(argv) == 2 and argv[0] == "--harness":
        harness = argv[1]
    elif len(argv) == 1 and argv[0].startswith("--harness="):
        harness = argv[0].partition("=")[2]
    if harness not in {"claude", "agy"}:
        print("Usage: meridian statusline render --harness {claude,agy}", file=sys.stderr)
        return 2
    try:
        raw = sys.stdin.read()
    except (OSError, UnicodeError):
        raw = ""
    data = parse_payload(harness, raw)
    config = load_fast_statusline_config()
    identity = (
        resolve_statusline_identity(harness, conversation_id=data.conversation_id)
        if any(segment in config.segments for segment in ("agent", "meridian_id", "work"))
        else StatuslineIdentity()
    )
    width = data.term_width
    if not width:
        try:
            width = int(os.environ.get("COLUMNS", ""))
        except ValueError:
            width = None
    print(
        render_statusline(
            data,
            harness=harness,
            segments=config.segments,
            agent=identity.agent,
            meridian_id=identity.meridian_id,
            work=identity.work_id,
            width=width,
        )
    )
    return 0
