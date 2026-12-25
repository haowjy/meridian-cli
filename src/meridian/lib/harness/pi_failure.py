import json
import logging
import re
from collections.abc import Mapping
from typing import cast

from meridian.lib.harness.common import moment_after, moment_after_duration
from meridian.lib.harness.pi_lifecycle_events import PI_PHASE_EVENT_TYPE
from meridian.lib.state.usage_limit import UsageLimit
from meridian.lib.utils.json_shapes import json_object

# Pi passes each provider's error on as text, so the provider's own wording decides.
_CREDIT = re.compile(
    r"(?:you have run out of credits|(?:your )?credit balance is too low|insufficient balance)",
    re.IGNORECASE,
)
_QUOTA = re.compile(
    r"(?:GoUsageLimitError|FreeUsageLimitError|usage_limit_reached|insufficient_quota"
    r"|quota exceeded|subscription_sharing_\w*usage_limit_exceeded"
    r"|Subscription Sharing usage limit|usage limit reached|you've hit your ChatGPT usage limit)\b",
    re.IGNORECASE,
)
_RATE_LIMIT = re.compile(r"(?:rate[ _-]?limit|too many requests)\b", re.IGNORECASE)
_PROVIDER_BUSY = re.compile(r"\b(?:at|over) capacity\b|overloaded", re.IGNORECASE)
_TRY_AGAIN_MINUTES = re.compile(r"try again in ~(\d{1,9}) min", re.IGNORECASE)
_HTTP_ERROR = re.compile(r"^(?:[\w.-]+ API error \((\d{3})\):\s*|(\d{3})\s+)", re.IGNORECASE)


def _provider_error(text: str) -> tuple[str | None, str, str]:
    envelope = _HTTP_ERROR.match(text)
    status = (envelope[1] or envelope[2]) if envelope else None
    body = text[envelope.end() :].lstrip() if envelope else text
    if status and body.startswith(status + " "):
        body = body[len(status) :].lstrip()
    try:
        decoded: object = json.loads(body)
    except ValueError:
        return status, "", body
    if isinstance(decoded, str):
        return status, "", decoded
    obj = json_object(decoded) or {}
    error = json_object(obj.get("error")) or obj
    return (
        status,
        str(error.get("code") or error.get("type") or ""),
        str(error.get("message") or ""),
    )


def pi_usage_limit(message: Mapping[str, object]) -> UsageLimit | None:
    """The limit an assistant message that ended in an error names."""
    error = message.get("errorMessage")
    if message.get("stopReason") != "error" or not isinstance(error, str):
        return None
    provider = message.get("provider")
    account = provider if isinstance(provider, str) else None
    status, code, text = _provider_error(error.strip())
    if status not in {None, "402", "403", "429"}:
        return None
    if _QUOTA.fullmatch(code) or _QUOTA.match(text):
        minutes = _TRY_AGAIN_MINUTES.search(text)
        return UsageLimit(
            reported_by="Pi",
            kind="quota",
            account=account,
            resets_at=moment_after(int(minutes[1]) * 60)
            if minutes
            else moment_after_duration(text.lower().partition("resets in ")[2]),
        )
    if status == "402" or _CREDIT.match(text):
        return UsageLimit(reported_by="Pi", kind="credit", account=account)
    if (status == "429" or _RATE_LIMIT.match(text)) and not _PROVIDER_BUSY.search(f"{code} {text}"):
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
