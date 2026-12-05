"""Best-effort diagnostics at the MCP process's RSS high-water marks."""

from __future__ import annotations

import os
import sys
import threading
from collections.abc import Callable, Generator
from contextlib import contextmanager, suppress
from dataclasses import dataclass
from pathlib import Path
from traceback import walk_stack

import psutil

from meridian.lib.core.refs import is_spawn_id
from meridian.lib.state.caller import CallerIdentity, caller_identity
from meridian.lib.telemetry.events import TelemetryEnvelope, utc_timestamp, validate_event
from meridian.lib.telemetry.local_jsonl import LocalJSONLSink
from meridian.lib.telemetry.sinks import StderrSink

_RSS_THRESHOLDS_BYTES = (1 << 30, 4 << 30, 16 << 30)
_POLL_SECONDS = 10
_EVENT = "mcp.memory.threshold"


@dataclass(frozen=True)
class HeldConversation:
    conversation: str
    spawn_id: str
    chat_id: str
    runtime_root: Path


@contextmanager
def watch_memory(
    held_conversations: Callable[[], tuple[HeldConversation, ...]] | None,
) -> Generator[None]:
    stop = threading.Event()
    with suppress(Exception):
        threading.Thread(
            target=_watch,
            args=(stop, held_conversations),
            name="meridian-mcp-memory-watch",
            daemon=True,
        ).start()
    try:
        yield
    finally:
        stop.set()


def _watch(
    stop: threading.Event,
    held_conversations: Callable[[], tuple[HeldConversation, ...]] | None,
) -> None:
    with suppress(Exception):
        process = psutil.Process()
        thresholds = list(_RSS_THRESHOLDS_BYTES)
        while thresholds and not stop.wait(_POLL_SECONDS):
            with suppress(Exception):
                rss = process.memory_info().rss
                crossed: list[int] = []
                while thresholds and rss >= thresholds[0]:
                    crossed.append(thresholds.pop(0))
                if crossed:
                    _record(process, rss, crossed, held_conversations)


def _thread_snapshot(process: psutil.Process) -> list[dict[str, object]]:
    threads = threading.enumerate()
    frames = sys._current_frames()  # pyright: ignore[reportPrivateUsage] -- documented diagnostic API
    snapshot: dict[int, dict[str, object]] = {}
    try:
        for thread in threads:
            tid = thread.native_id
            if tid is None:
                continue
            sample: dict[str, object] = {"native_id": tid, "name": thread.name}
            if (ident := thread.ident) is not None and ident in frames:
                sample["stack"] = [
                    {"file": f.f_code.co_filename, "line": line, "function": f.f_code.co_name}
                    for f, line in walk_stack(frames[ident])
                ][::-1]
            snapshot[tid] = sample
    finally:
        # The returned frames include this watcher. Don't retain them or any locals.
        frames.clear()

    # psutil 7.2.2 returns synthetic thread indices on macOS, not Thread.native_id.
    if sys.platform == "linux":
        with suppress(psutil.Error, OSError):
            for tid, user_time, system_time in process.threads():
                if tid not in snapshot:
                    name = None
                    with suppress(OSError):
                        name = (
                            Path(f"/proc/{process.pid}/task/{tid}/comm")
                            .read_text(errors="replace")
                            .removesuffix("\n")
                        )
                    snapshot[tid] = {"native_id": tid, "name": name}
                snapshot[tid].update(user_cpu_seconds=user_time, system_cpu_seconds=system_time)
    return list(snapshot.values())


def _record(
    process: psutil.Process,
    rss: int,
    crossed: list[int],
    held_conversations: Callable[[], tuple[HeldConversation, ...]] | None,
) -> None:
    ts = utc_timestamp()
    data: dict[str, object] = {"pid": process.pid, "rss_bytes": rss}
    with suppress(Exception):
        data["threads"] = _thread_snapshot(process)
    if sys.platform == "linux":
        with suppress(OSError, ValueError):
            for line in Path("/proc/self/status").read_text().splitlines():
                if line.startswith("VmSwap:"):
                    data["swap_bytes"] = int(line.split()[1]) * 1024
                    break

    validate_event("server", _EVENT, "warning")

    def report(ids: dict[str, str] | None, held: list[dict[str, str]]) -> TelemetryEnvelope:
        return TelemetryEnvelope(
            v=1,
            ts=ts,
            domain="server",
            event=_EVENT,
            scope="mcp.server",
            severity="warning",
            ids=ids,
            data={**data, "crossed_thresholds_bytes": crossed, "held_conversations": held},
        )

    rows: tuple[HeldConversation, ...] = ()
    if held_conversations is not None:
        with suppress(Exception):
            rows = held_conversations()
    if not rows:
        caller: CallerIdentity | None = None
        with suppress(Exception):
            caller = caller_identity(os.environ)
        if caller is not None and is_spawn_id(caller.spawn_id):
            sink = LocalJSONLSink(caller.runtime_root, logical_owner=caller.spawn_id)
            sink.write_batch([report({"spawn_id": caller.spawn_id}, [])])
        else:
            StderrSink().write_batch([report(None, [])])
        return

    by_root: dict[Path, list[dict[str, str]]] = {}
    for row in rows:
        by_root.setdefault(row.runtime_root, []).append(
            {"conversation": row.conversation, "spawn_id": row.spawn_id, "chat_id": row.chat_id}
        )
    for row in rows:
        with suppress(Exception):
            sink = LocalJSONLSink(row.runtime_root, logical_owner=row.spawn_id)
            sink.write_batch(
                [
                    report(
                        {"spawn_id": row.spawn_id, "chat_id": row.chat_id},
                        by_root[row.runtime_root],
                    )
                ]
            )
