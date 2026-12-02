"""Identify and type into an agy TUI in herdr or tmux; never submit to an unknown box."""

from __future__ import annotations

import asyncio
import json
import os
import re
from contextlib import suppress
from dataclasses import dataclass
from pathlib import Path
from typing import Literal, cast

import psutil

from meridian.lib.harness.agy.state import process_dir_alive


class TerminalUnavailable(Exception):
    """A terminal operation that cannot be proved safe or did not complete."""


async def _run(*argv: str) -> str:
    try:
        proc = await asyncio.create_subprocess_exec(
            *argv, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL
        )
    except OSError as exc:
        raise TerminalUnavailable(f"could not run {argv[0]}: {exc.strerror}") from exc
    try:
        async with asyncio.timeout(2):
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


def _empty_box(screen: str) -> bool:
    """Require the current footer and an empty line between both prompt box rules."""

    lines = [line.strip() for line in screen.rstrip().splitlines()]
    if len(lines) < 4 or not lines.pop().startswith("? for shortcuts"):
        return False
    # agy adds a task panel and a second rule below the box while its watcher runs.
    if set(lines[-1]) != {"─"}:
        return False
    lines.pop()
    if lines and re.match(r"^● \[\d\d:\d\d:\d\d\] ", lines[-1]):
        while lines and re.match(r"^● \[\d\d:\d\d:\d\d\] ", lines[-1]):
            lines.pop()
        if not lines or set(lines.pop()) != {"─"}:
            return False
    if len(lines) < 2:
        return False
    top, box = lines[-2:]
    return set(top) == {"─"} and (box == ">" or box.startswith("> Auto mode: "))


@dataclass(frozen=True)
class Terminal:
    kind: Literal["herdr", "tmux"]
    target: str
    socket: str = ""

    @classmethod
    def from_request(cls, value: object) -> Terminal | None:
        if not isinstance(value, dict):
            return None
        fields = cast("dict[str, object]", value)
        pane = fields.get("tmux_pane")
        socket = fields.get("tmux_socket")
        if isinstance(pane, str):
            if re.fullmatch(r"%[0-9]+", pane) and isinstance(socket, str) and os.path.isabs(socket):
                return cls("tmux", pane, socket)
            return None
        terminal = fields.get("herdr_terminal")
        if isinstance(terminal, str) and re.fullmatch(r"t[0-9a-z]+", terminal):
            return cls("herdr", terminal)
        return None

    async def verify(self, proc_dir: Path) -> None:
        """Require the registered agy's birth token, terminal, ancestry and foreground group."""

        pid = int(proc_dir.name.partition("-")[0])
        tty = None
        if self.kind == "herdr":
            try:
                root: object = json.loads(await _run("hc", "get", self.target, "--json"))[
                    "foreground"
                ]["pid"]
            except (ValueError, KeyError, TypeError) as exc:
                raise TerminalUnavailable("herdr did not identify its foreground process") from exc
        else:
            pane = (
                await self._tmux(
                    "display-message", "-p", "-t", self.target, "#{pane_pid} #{pane_tty}"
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

    async def require_empty_box(self) -> None:
        if self.kind == "herdr":
            screen = await _run("hc", "read", self.target)
        else:
            screen = await self._tmux("capture-pane", "-p", "-t", self.target)
        if not _empty_box(screen):
            raise TerminalUnavailable("prompt box is not visibly empty (a draft or active turn)")

    async def type_compact(self) -> None:
        if self.kind == "herdr":
            await _run("hc", "keys", self.target, *"/compact", "enter")
        else:
            await self._tmux(
                "send-keys",
                "-t",
                self.target,
                "-l",
                "/compact",
                ";",
                "send-keys",
                "-t",
                self.target,
                "Enter",
            )

    async def _tmux(self, *args: str) -> str:
        return await _run("tmux", "-S", self.socket, *args)
