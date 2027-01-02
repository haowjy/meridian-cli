import asyncio
import json
import time
from datetime import UTC, datetime
from pathlib import Path

from pytest import MonkeyPatch

from meridian.lib.harness.agy import idle as agy_idle
from meridian.lib.harness.agy.idle import AgyIdleSensor
from meridian.lib.harness.agy.transcript import transcript_path
from meridian.lib.harness.idle_types import CompactionOutcome


def test_agy_sensor_sends_compact_and_confirms(tmp_path: Path, monkeypatch: MonkeyPatch) -> None:
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path))
    proc_dir = tmp_path / "agy" / "100-1"
    proc_dir.mkdir(parents=True)
    conv = "conv-compact"
    transcript = transcript_path(tmp_path / ".gemini" / "antigravity-cli" / "brain", conv)
    transcript.parent.mkdir(parents=True)
    transcript.write_text("", encoding="utf-8")

    monkeypatch.setattr(agy_idle, "conversation_present", lambda *_a, **_kw: True)
    calls: list[str] = []

    class FakeTerminal:
        async def verify(self, _proc_dir: Path) -> None:
            calls.append("verify")

        async def follow_live(self) -> None:
            calls.append("follow_live")

        async def send_compact(self) -> None:
            calls.append("send_compact")
            now = datetime.now(UTC).isoformat()
            with transcript.open("a", encoding="utf-8") as handle:
                handle.write(
                    json.dumps(
                        {
                            "type": "USER_INPUT",
                            "source": "USER_EXPLICIT",
                            "step_index": 5,
                            "content": "<USER_REQUEST>\n/compact\n</USER_REQUEST>",
                            "created_at": now,
                        }
                    )
                    + "\n"
                    + json.dumps({"type": "CHECKPOINT"})
                    + "\n"
                )

    sensor = AgyIdleSensor(
        proc_dir, conv, stored_turn_id=None, report_activity=lambda _: None, poll_seconds=0
    )
    sensor._compact_offset = 0
    sensor._terminal = FakeTerminal()  # type: ignore[assignment]
    expires_at = time.time_ns() // 1_000_000 + 60_000

    assert asyncio.run(sensor.compact(expires_at=expires_at)) == CompactionOutcome()
    assert calls == ["verify", "follow_live", "send_compact"]
