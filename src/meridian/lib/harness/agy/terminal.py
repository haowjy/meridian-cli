"""Identify an agy TUI in herdr or tmux and type into it."""

from __future__ import annotations

import asyncio
import json
import os
from contextlib import suppress
from dataclasses import dataclass
from pathlib import Path
from typing import cast

import psutil

from meridian.lib.harness.agy.state import process_dir_alive
from meridian.lib.platform.mux import MuxTerminal, valid_id

# Ctrl-U removes one logical line, then its newline on a second press.
_CLEAR_PRESSES = 50


class TerminalUnavailable(Exception):
    """A terminal operation that cannot be proved safe or did not complete."""


async def _run(*argv: str, timeout: float = 2) -> str:
    try:
        proc = await asyncio.create_subprocess_exec(
            *argv, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL
        )
    except OSError as exc:
        raise TerminalUnavailable(f"could not run {argv[0]}: {exc.strerror}") from exc
    try:
        async with asyncio.timeout(timeout):
            output, _ = await proc.communicate()
    except (TimeoutError, asyncio.CancelledError) as exc:
        if proc.returncode is None:
            with suppress(ProcessLookupError):
                proc.kill()
        await proc.communicate()
        if isinstance(exc, asyncio.CancelledError):
            raise
        raise TerminalUnavailable(f"{argv[0]} timed out") from exc
    if proc.returncode:
        raise TerminalUnavailable(f"{argv[0]} exited {proc.returncode}")
    return output.decode(errors="replace")


def _same_terminal_job(pid: int, root: int, tty: str | None) -> bool:
    """The known agy belongs to this terminal's process tree and foreground job.

    ``meridian agy`` keeps a launcher parent in the foreground job; herdr can report
    that PID instead of agy's. A tmux pane can also have an interactive shell above it.
    """

    try:
        process = psutil.Process(pid)
        terminal = process.terminal()
        return (
            bool(terminal)
            and terminal == (tty if tty is not None else psutil.Process(root).terminal())
            and (pid == root or any(parent.pid == root for parent in process.parents()))
        )
    except (OSError, psutil.Error):
        return False


@dataclass(frozen=True)
class Terminal:
    mux: MuxTerminal

    @classmethod
    def from_request(cls, value: object) -> Terminal | None:
        if not isinstance(value, dict):
            return None
        fields = cast("dict[str, object]", value)
        pane = fields.get("tmux_pane")
        socket = fields.get("tmux_socket")
        if isinstance(pane, str):
            if valid_id("tmux", pane) and isinstance(socket, str) and os.path.isabs(socket):
                return cls(MuxTerminal(kind="tmux", id=pane, socket=socket))
            return None
        terminal = fields.get("herdr_terminal")
        if isinstance(terminal, str) and valid_id("herdr", terminal):
            return cls(MuxTerminal(kind="herdr", id=terminal))
        return None

    async def verify(self, proc_dir: Path) -> None:
        """Require the registered agy's birth token, terminal, ancestry and foreground group."""

        pid = int(proc_dir.name.partition("-")[0])
        tty = None
        if self.mux.kind == "herdr":
            try:
                root: object = json.loads(await _run("hc", "get", self.mux.id, "--json"))[
                    "foreground"
                ]["pid"]
            except (ValueError, KeyError, TypeError) as exc:
                raise TerminalUnavailable("herdr did not identify its foreground process") from exc
        else:
            pane = (
                await self._tmux(
                    "display-message", "-p", "-t", self.mux.id, "#{pane_pid} #{pane_tty}"
                )
            ).split()
            if len(pane) != 2 or not pane[0].isdigit():
                raise TerminalUnavailable("tmux did not identify its pane process")
            root, tty = int(pane[0]), pane[1]
        if (
            type(root) is not int
            or root <= 0
            or not await asyncio.to_thread(_same_terminal_job, pid, root, tty)
        ):
            raise TerminalUnavailable("terminal no longer belongs to this agy")
        groups = (await _run("ps", "-o", "pgid=", "-o", "tpgid=", "-p", str(pid))).split()
        if (
            len(groups) != 2
            or groups[0] != groups[1]
            or not groups[0].isdigit()
            or int(groups[0]) <= 0
            or not await asyncio.to_thread(process_dir_alive, proc_dir)
        ):
            raise TerminalUnavailable("agy is no longer the terminal's foreground job")

    async def follow_live(self) -> None:
        """Leave tmux copy mode, which would take the keys."""

        if self.mux.kind == "tmux":
            mode = (
                await self._tmux("display-message", "-p", "-t", self.mux.id, "#{pane_mode}")
            ).strip()
            if mode == "copy-mode":
                await self._tmux("send-keys", "-t", self.mux.id, "-X", "cancel")
            elif mode:
                raise TerminalUnavailable("tmux is showing something other than the agy pane")

    async def send_compact(self) -> None:
        """Clear the input box, dropping any draft, and run /compact."""

        # agy's Ctrl-End returns from its own scrollback and moves to the end of any draft.
        await self._keys(
            "ctrl+end",
            *("ctrl+u",) * _CLEAR_PRESSES,
            tmux_keys=("C-End", *("C-u",) * _CLEAR_PRESSES),
        )
        if self.mux.kind == "herdr":
            await _run("hc", "keys", self.mux.id, *"/compact")
        else:
            await self._tmux("send-keys", "-t", self.mux.id, "-l", "--", "/compact")
        await self._keys("enter", tmux_keys=("Enter",))

    async def _keys(self, *herdr_keys: str, tmux_keys: tuple[str, ...]) -> None:
        if self.mux.kind == "herdr":
            # hc spaces keys about 30 ms apart.
            await _run("hc", "keys", self.mux.id, *herdr_keys, timeout=10)
        else:
            await self._tmux("send-keys", "-t", self.mux.id, *tmux_keys)

    async def _tmux(self, *args: str) -> str:
        return await _run("tmux", "-S", self.mux.socket, *args)
