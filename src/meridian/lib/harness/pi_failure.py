import logging
import re
from collections.abc import Mapping
from typing import cast

from meridian.lib.harness.common import moment_after, resets_in
from meridian.lib.harness.pi_lifecycle_events import PI_PHASE_EVENT_TYPE
from meridian.lib.state.usage_limit import UsageLimit

# Pi passes each provider's error on as text, so the provider's own wording decides.
_CREDIT = re.compile(
    r"\b402\b|run out of credits|credit balance is too low|insufficient balance", re.IGNORECASE
)
_QUOTA = re.compile(
    r"GoUsageLimitError|FreeUsageLimitError|usage_limit_reached|insufficient_quota|quota exceeded"
    r"|subscription_sharing_\w*usage_limit_exceeded|Subscription Sharing usage limit"
    r"|usage limit reached|hit your ChatGPT usage limit.*Try again in",
    re.IGNORECASE,
)
_RATE_LIMIT = re.compile(r"\b429\b|rate.?limit|too many requests", re.IGNORECASE)
_PROVIDER_BUSY = re.compile(r"\b(?:at|over) capacity\b|overloaded", re.IGNORECASE)
_TRY_AGAIN_MINUTES = re.compile(r"try again in ~(\d+) min", re.IGNORECASE)


def pi_usage_limit(message: Mapping[str, object]) -> UsageLimit | None:
    """The limit an assistant message that ended in an error names."""
    error = message.get("errorMessage")
    if message.get("stopReason") != "error" or not isinstance(error, str):
        return None
    provider = message.get("provider")
    account = provider if isinstance(provider, str) else None
    if _QUOTA.search(error):
        minutes = _TRY_AGAIN_MINUTES.search(error)
        return UsageLimit(
            reported_by="Pi",
            kind="quota",
            account=account,
            resets_at=moment_after(int(minutes[1]) * 60) if minutes else resets_in(error),
        )
    if _CREDIT.search(error):
        return UsageLimit(reported_by="Pi", kind="credit", account=account)
    if _RATE_LIMIT.search(error) and not _PROVIDER_BUSY.search(error):
        return UsageLimit(reported_by="Pi", kind="rate_limit", account=account)
    return None


def _pi_failure_output_verbose() -> bool:
    return logging.getLogger().isEnabledFor(logging.INFO)


def _is_js_stack_trace_line(line: str) -> bool:
    stripped = line.strip()
    if not stripped:
        return False
    if stripped.startswith("at "):
        return True
    if stripped.startswith("(") and "file:///" in stripped:
        return True
    return "file:///" in stripped and ("/index.js:" in stripped or ".ts:" in stripped)


def compact_pi_failure_output(message: str, *, verbose: bool | None = None) -> str:
    text = message.strip()
    if not text:
        return text
    show_verbose = _pi_failure_output_verbose() if verbose is None else verbose
    if show_verbose:
        return text

    lines = text.splitlines()
    has_stack = any(_is_js_stack_trace_line(line) for line in lines)
    first_line = lines[0].strip() if lines else ""
    is_extension_error = first_line.startswith("Extension ") and " error:" in first_line
    if not has_stack and not is_extension_error:
        return text

    compact: list[str] = []
    for line in lines:
        if _is_js_stack_trace_line(line):
            break
        stripped = line.strip()
        if stripped:
            compact.append(stripped)
    if not compact:
        return first_line or text
    return compact[0] if is_extension_error else "\n".join(compact)


def _event_name(payload: dict[str, object]) -> str:
    return (
        str(payload.get("event_type", payload.get("event", payload.get("type", ""))))
        .strip()
        .lower()
    )


def _failure_text_from_value(value: object) -> str:
    if isinstance(value, str):
        return value.strip()

    if isinstance(value, list):
        parts = [_failure_text_from_value(item) for item in cast("list[object]", value)]
        return "\n".join(part for part in parts if part).strip()

    if isinstance(value, dict):
        payload = cast("dict[str, object]", value)
        parts: list[str] = []
        for key in ("text", "message", "output"):
            if key in payload:
                text = _failure_text_from_value(payload[key])
                if text:
                    parts.append(text)
        if "content" in payload:
            text = _failure_text_from_value(payload["content"])
            if text:
                parts.append(text)
        return "\n".join(parts).strip()

    return ""


def pi_failure_from_payload(payload: dict[str, object]) -> str | None:
    event_type = _event_name(payload)
    if event_type == "response":
        command = str(payload.get("command", "")).strip().lower()
        is_inject_response = payload.get("meridian_control_action") == "inject"
        if command == "prompt" and payload.get("success") is False and not is_inject_response:
            error = _failure_text_from_value(payload.get("error"))
            return error or "pi_prompt_rejected"
    if event_type == PI_PHASE_EVENT_TYPE:
        phase = str(payload.get("phase", "")).strip().lower()
        if phase == "finalized":
            error = _failure_text_from_value(payload.get("error"))
            if error:
                return error
    if event_type == "error":
        message = _failure_text_from_value(payload.get("message"))
        if message:
            return message
    nested = payload.get("payload")
    if isinstance(nested, dict):
        return pi_failure_from_payload(cast("dict[str, object]", nested))
    return None
