#!/usr/bin/env python3
"""Emit native lifecycle payloads through the packaged recorder in a real process."""

import json
import os
import subprocess
import sys
from pathlib import Path

ENTRY_SESSION_TOKEN = "__MERIDIAN_ENTRY_SESSION_ID__"


def main() -> None:
    config = json.loads(Path(os.environ["_MERIDIAN_CLAUDE_BOUNDARY_FIXTURE_CONFIG"]).read_text())
    entry = sys.argv[sys.argv.index("--session-id") + 1] if "--session-id" in sys.argv else ""
    plugins = [Path(sys.argv[i + 1]) for i, arg in enumerate(sys.argv) if arg == "--plugin-dir"]
    recorder = next(
        plugin / "hooks/record.py"
        for plugin in plugins
        if json.loads((plugin / ".claude-plugin/plugin.json").read_text())["name"]
        == "meridian-session-boundary"
    )
    for event in config["events"]:
        payload = {
            **event,
            "session_id": event["session_id"].replace(ENTRY_SESSION_TOKEN, entry),
            "transcript_path": event["transcript_path"].replace(ENTRY_SESSION_TOKEN, entry),
        }
        transcript = Path(payload["transcript_path"])
        if event.get("write_transcript", True):
            transcript.parent.mkdir(parents=True, exist_ok=True)
            transcript.write_text(json.dumps({"sessionId": payload["session_id"]}) + "\n")
        subprocess.run(
            [sys.executable, str(recorder)],
            input=json.dumps(payload),
            text=True,
            check=True,
        )
    with Path(config["ready_pipe"]).open("wb") as ready:
        ready.write(b"ready")
    with Path(config["release_pipe"]).open("rb") as release:
        release.read(1)


if __name__ == "__main__":
    main()
