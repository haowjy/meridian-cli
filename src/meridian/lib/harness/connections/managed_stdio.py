from __future__ import annotations

import asyncio
import os
import signal
from collections.abc import Awaitable, Mapping, Sequence
from contextlib import suppress
from io import BufferedWriter
from pathlib import Path
from typing import Final

from meridian.lib.core.clock import Clock
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.connections.base import ConnectionConfig
from meridian.lib.harness.connections.managed_backend import (
    kill_and_reap_unowned_process,
    register_spawn_owned_process,
)
from meridian.lib.harness.errors import HarnessBinaryNotFound
from meridian.lib.platform import IS_WINDOWS
from meridian.lib.platform.launch_gate import LaunchGate
from meridian.lib.platform.process_scope.base import ProcessScopeSnapshot, ScopedProcessHandle

STDIO_STDERR_TAIL_MAX_BYTES: Final[int] = 16 * 1024


async def wait_with_clock[T](operation: Awaitable[T], timeout: float, *, clock: Clock | None) -> T:
    if clock is None:
        return await asyncio.wait_for(operation, timeout)

    deadline = clock.monotonic() + timeout
    pending = asyncio.ensure_future(operation)
    timer = asyncio.create_task(clock.sleep_until(deadline))
    try:
        await asyncio.wait((pending, timer), return_when=asyncio.FIRST_COMPLETED)
        if pending.done():
            return pending.result()
        timer.result()
        raise TimeoutError
    finally:
        pending.cancel()
        timer.cancel()
        await asyncio.gather(pending, timer, return_exceptions=True)


class ManagedStdioProcess:
    """Own a spawn-lifetime stdio child and its durable process scope."""

    def __init__(
        self,
        *,
        process: asyncio.subprocess.Process,
        scope_handle: ScopedProcessHandle,
        stderr_handle: BufferedWriter,
        stderr_log_path: Path,
        stderr_read_offset: int,
        kill_grace_seconds: float,
        terminate_reason: str,
    ) -> None:
        self._process: asyncio.subprocess.Process | None = process
        self._scope_handle: ScopedProcessHandle | None = scope_handle
        self._stderr_handle: BufferedWriter | None = stderr_handle
        self._stderr_log_path: Path | None = stderr_log_path
        self._stderr_read_offset = stderr_read_offset
        self._kill_grace_seconds = kill_grace_seconds
        self._terminate_reason = terminate_reason

    @property
    def process(self) -> asyncio.subprocess.Process | None:
        return self._process

    @property
    def pid(self) -> int | None:
        process = self._process
        return None if process is None else process.pid

    @property
    def returncode(self) -> int | None:
        process = self._process
        return None if process is None else process.returncode

    @property
    def stdout(self) -> asyncio.StreamReader | None:
        process = self._process
        return None if process is None else process.stdout

    @property
    def stdin(self) -> asyncio.StreamWriter | None:
        process = self._process
        return None if process is None else process.stdin

    @property
    def scope_snapshot(self) -> ProcessScopeSnapshot | None:
        handle = self._scope_handle
        return None if handle is None else handle.snapshot

    @property
    def stderr_log_path(self) -> Path | None:
        return self._stderr_log_path

    async def wait_for_exit(self, *, timeout: float, clock: Clock | None = None) -> bool:
        process = self._process
        if process is None or process.returncode is not None:
            return True
        try:
            await wait_with_clock(process.wait(), timeout, clock=clock)
            return True
        except TimeoutError:
            return False

    async def terminate(self) -> bool:
        process = self._process
        if process is None:
            return False

        scope_handle = self._scope_handle
        if scope_handle is not None:
            result = await scope_handle.terminate(
                grace_seconds=self._kill_grace_seconds,
                reason=self._terminate_reason,
            )
            self._scope_handle = None
            self._process = None
            return result.kill_escalated
        if process.returncode is not None:
            self._process = None
            return False

        if process.stdin is not None:
            with suppress(Exception):
                process.stdin.close()
        if IS_WINDOWS:
            with suppress(ProcessLookupError):
                process.terminate()
        else:
            with suppress(ProcessLookupError):
                process.send_signal(signal.SIGTERM)
        try:
            await asyncio.wait_for(process.wait(), timeout=self._kill_grace_seconds)
        except TimeoutError:
            with suppress(ProcessLookupError):
                process.kill()
            await process.wait()
        self._process = None
        return True

    def read_stderr_tail(
        self,
        *,
        max_bytes: int = STDIO_STDERR_TAIL_MAX_BYTES,
    ) -> str | None:
        handle = self._stderr_handle
        if handle is not None:
            with suppress(OSError):
                handle.flush()
        path = self._stderr_log_path
        if path is None or not path.is_file():
            return None
        try:
            with path.open("rb") as reader:
                end = reader.seek(0, os.SEEK_END)
                start = min(self._stderr_read_offset, end)
                read_from = max(start, end - max_bytes)
                reader.seek(read_from)
                raw = reader.read(end - read_from)
        except OSError:
            return None
        decoded = raw.decode("utf-8", errors="replace").strip()
        return decoded or None

    def close_stderr_handle(self) -> None:
        handle = self._stderr_handle
        if handle is None:
            return
        with suppress(OSError):
            handle.flush()
        handle.close()
        self._stderr_handle = None


async def launch_managed_stdio(
    *,
    config: ConnectionConfig,
    harness_id: HarnessId,
    command: Sequence[str],
    env: Mapping[str, str],
    cwd: str,
    stdin: int,
    stdout_limit: int,
    kill_grace_seconds: float,
    terminate_reason: str,
) -> ManagedStdioProcess:

    stderr_log_path = config.launch.stderr_log
    stderr_handle = stderr_log_path.open("ab")
    stderr_read_offset = stderr_handle.tell()
    gate = LaunchGate(grace_seconds=kill_grace_seconds)
    process: asyncio.subprocess.Process | None = None
    try:
        try:
            launch = gate.spawn_kwargs(command, env, cwd=cwd)
            process = await asyncio.create_subprocess_exec(
                *launch["args"],
                cwd=cwd,
                env=launch["env"],
                stdin=stdin,
                stdout=asyncio.subprocess.PIPE,
                stderr=stderr_handle,
                limit=stdout_limit,
                start_new_session=launch["start_new_session"],
                pass_fds=launch["pass_fds"],
            )
        except (FileNotFoundError, NotADirectoryError) as exc:
            raise HarnessBinaryNotFound.from_os_error(
                harness_id=harness_id,
                error=exc,
                binary_name=command[0],
                searched_path=os.pathsep.join(os.get_exec_path(dict(env))),
            ) from exc
        identity = await gate.adopt_async(
            process.pid, kill_and_reap=lambda: kill_and_reap_unowned_process(process)
        )
        scope_handle = await register_spawn_owned_process(
            launch=config.launch,
            process=process,
            scope_id="stdio",
            role="harness_stdio",
            identity=identity,
            gate=gate,
        )
        gate.open()
    except BaseException:
        gate.close()
        if process is not None and process.returncode is None:
            await kill_and_reap_unowned_process(process)
        with suppress(OSError):
            stderr_handle.flush()
        stderr_handle.close()
        raise

    return ManagedStdioProcess(
        process=process,
        scope_handle=scope_handle,
        stderr_handle=stderr_handle,
        stderr_log_path=stderr_log_path,
        stderr_read_offset=stderr_read_offset,
        kill_grace_seconds=kill_grace_seconds,
        terminate_reason=terminate_reason,
    )


__all__ = [
    "STDIO_STDERR_TAIL_MAX_BYTES",
    "ManagedStdioProcess",
    "launch_managed_stdio",
    "wait_with_clock",
]
