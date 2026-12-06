"""Report MCP server RSS high-water marks and stop at the memory ceiling."""

from __future__ import annotations

import os
import sys
import threading
from collections.abc import Callable, Generator, Sequence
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

_RSS_THRESHOLDS_BYTES = (1 << 30, 4 << 30, 8 << 30)
_POLL_SECONDS = 10
_SHUTDOWN_SECONDS = 5
_EVENT = "mcp.memory.threshold"


@dataclass(frozen=True)
class ReportTarget:
    """One copy of a memory report: the runtime root and owner it is filed under."""

    runtime_root: Path
    owner: str
    ids: dict[str, str]
    data: dict[str, object]


type ReportTargets = Callable[[], Sequence[ReportTarget]]
"""Where a server that serves sessions files its report; empty falls back to its caller."""


@contextmanager
def watch_memory(
    report_targets: ReportTargets | None,
    request_shutdown: Callable[[], None],
) -> Generator[None]:
    stop = threading.Event()
    with suppress(Exception):
        threading.Thread(
            target=_watch,
            args=(stop, report_targets, request_shutdown),
            name="meridian-mcp-memory-watch",
            daemon=True,
        ).start()
    try:
        yield
    finally:
        stop.set()


def _watch(
    stop: threading.Event,
    report_targets: ReportTargets | None,
    request_shutdown: Callable[[], None],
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
                    if thresholds:
                        _record(process, rss, crossed, report_targets, stopping=False)
                    else:
                        _stop_server(process, rss, crossed, report_targets, request_shutdown)


def _stop_server(
    process: psutil.Process,
    rss: int,
    crossed: list[int],
    report_targets: ReportTargets | None,
    request_shutdown: Callable[[], None],
) -> None:
    # Bound report I/O and teardown too, not just cancellation of the event loop.
    deadline = threading.Timer(_SHUTDOWN_SECONDS, os._exit, args=(1,))
    deadline.daemon = True
    deadline.start()
    paths: list[Path] | None = []
    with suppress(Exception):
        paths = _record(process, rss, crossed, report_targets, stopping=True)
    if paths is None:
        report = "memory report above on stderr"
    elif paths:
        report = "memory report: " + ", ".join(map(str, paths))
    else:
        report = "could not write the memory report"
    with suppress(Exception):
        print(
            f"Meridian MCP server stopped at its memory ceiling; {report}",
            file=sys.stderr,
            flush=True,
        )
    request_shutdown()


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
    report_targets: ReportTargets | None,
    *,
    stopping: bool,
) -> list[Path] | None:
    ts = utc_timestamp()
    data: dict[str, object] = {"pid": process.pid, "rss_bytes": rss, "stopping": stopping}
    with suppress(Exception):
        data["threads"] = _thread_snapshot(process)
    if sys.platform == "linux":
        with suppress(OSError, ValueError):
            for line in Path("/proc/self/status").read_text().splitlines():
                if line.startswith("VmSwap:"):
                    data["swap_bytes"] = int(line.split()[1]) * 1024
                    break

    validate_event("server", _EVENT, "warning")

    def report(ids: dict[str, str] | None, extra: dict[str, object]) -> TelemetryEnvelope:
        return TelemetryEnvelope(
            v=1,
            ts=ts,
            domain="server",
            event=_EVENT,
            scope="mcp.server",
            severity="warning",
            ids=ids,
            data={**data, "crossed_thresholds_bytes": crossed, **extra},
        )

    paths: list[Path] = []

    def write(root: Path, owner: str, event: TelemetryEnvelope) -> None:
        sink = LocalJSONLSink(root, logical_owner=owner)
        path = sink.active_path
        sink.write_batch([event])
        paths.append(path)

    targets: Sequence[ReportTarget] = ()
    if report_targets is not None:
        with suppress(Exception):
            targets = report_targets()
    if not targets:
        caller: CallerIdentity | None = None
        with suppress(Exception):
            caller = caller_identity(os.environ)
        if caller is not None and is_spawn_id(caller.spawn_id):
            write(caller.runtime_root, caller.spawn_id, report({"spawn_id": caller.spawn_id}, {}))
            return paths
        StderrSink().write_batch([report(None, {})])
        return None

    for target in targets:
        with suppress(Exception):
            write(target.runtime_root, target.owner, report(target.ids, target.data))
    return paths
