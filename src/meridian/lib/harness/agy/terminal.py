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

_SCREEN_SETTLE_POLLS = 10
_SCREEN_POLL_SECONDS = 0.05


class TerminalUnavailable(Exception):
    """A terminal operation that cannot be proved safe or did not complete."""


class DraftChanged(TerminalUnavailable):
    """The person may be typing. Stop touching the box or waking the model."""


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


def _screen_lines(screen: str) -> list[str]:
    return [line.rstrip() for line in screen.rstrip().splitlines()]


def _prompt_lines(lines: list[str]) -> tuple[str, ...] | None:
    """The input between its rules, above any background task panel."""

    def rule(line: str) -> bool:
        return set(line) == {"─"}

    if not lines or not rule(lines.pop()):
        return None
    if lines and re.match(r"^● \[\d\d:\d\d:\d\d\] ", lines[-1].lstrip()):
        while lines and re.match(r"^● \[\d\d:\d\d:\d\d\] ", lines[-1].lstrip()):
            lines.pop()
        if not lines or not rule(lines.pop()):
            return None
    for start in range(len(lines) - 1, -1, -1):
        if rule(lines[start]):
            box = lines[start + 1 :]
            if not box or not (box[0] == ">" or box[0].startswith("> ")):
                return None
            if any(line and not line.startswith("  ") for line in box[1:]):
                return None
            return (box[0][2:], *(line[2:] for line in box[1:]))
    return None


def _draft(screen: str) -> tuple[str, ...]:
    lines = _screen_lines(screen)
    footer = lines.pop().lstrip() if lines else ""
    shortcuts = footer.startswith("? for shortcuts")
    if not shortcuts and " · " not in footer:
        raise TerminalUnavailable("agy's input box is not visible at the bottom of the terminal")
    box = _prompt_lines(lines)
    if box is None:
        raise TerminalUnavailable("agy's input box could not be read")
    if box == ("",) or (shortcuts and len(box) == 1 and box[0].startswith("Auto mode: ")):
        return ()
    return box


def _require_compact_box(screen: str) -> None:
    lines = _screen_lines(screen)
    # Typing /compact opens agy's slash menu, replacing the shortcuts footer.
    if (
        len(lines) < 7
        or not lines[-1].lstrip().startswith("esc to cancel")
        or lines[-2].lstrip() != "↑/↓ Navigate · enter Select · tab Complete"
        or lines[-3] != ""
        or not lines[-4].lstrip().startswith("> /compact  ")
    ):
        draft = ()
        with suppress(TerminalUnavailable):
            draft = _draft(screen)
        if draft and draft != ("/compact",):
            raise DraftChanged("the input box changed before pressing Enter")
        raise TerminalUnavailable("agy did not show its /compact menu after typing")
    if _prompt_lines(lines[:-4]) != ("/compact",):
        raise DraftChanged("the input box changed before pressing Enter")


def _herdr_keys(text: str) -> list[str]:
    """Named printable keys are all hc supports without submitting the input."""

    return [
        "space" if char == " " else f"shift+{char.lower()}" if char.isupper() else char
        for char in text
        if char.isascii() and (char.isalnum() or char in " `\\[],=-.';/")
    ]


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

    async def follow_live(self) -> None:
        """Leave tmux scrollback. `hc read` already reads herdr's live screen, not a viewer."""

        if self.kind == "tmux":
            mode = (
                await self._tmux("display-message", "-p", "-t", self.target, "#{pane_mode}")
            ).strip()
            if mode == "copy-mode":
                await self._tmux("send-keys", "-t", self.target, "-X", "cancel")
            elif mode:
                raise TerminalUnavailable("tmux is showing something other than the agy pane")

    async def _screen(self) -> str:
        if self.kind == "herdr":
            return await _run("hc", "read", self.target)
        mode, _, screen = (
            await self._tmux(
                "display-message",
                "-p",
                "-t",
                self.target,
                "#{pane_in_mode}",
                ";",
                "capture-pane",
                "-p",
                "-t",
                self.target,
            )
        ).partition("\n")
        if mode != "0":
            raise DraftChanged("tmux is no longer showing the live pane")
        return screen

    async def read_draft(self) -> tuple[str, ...]:
        return _draft(await self._screen())

    async def clear_draft(self, draft: tuple[str, ...]) -> None:
        # Ctrl-U removes everything before the cursor, including wrapped rows, in agy.
        await self._keys("end", "ctrl+u", tmux_keys=("End", "C-u"))
        # tmux returns after writing keys, not after agy has painted the result.
        for _ in range(_SCREEN_SETTLE_POLLS):
            current = await self.read_draft()
            if not current:
                return
            if current != draft:
                raise DraftChanged("the input box changed while clearing the draft")
            await asyncio.sleep(_SCREEN_POLL_SECONDS)
        raise TerminalUnavailable("agy did not clear the draft")

    async def type_text(self, text: str) -> None:
        # Never pass line breaks or control characters back as keystrokes. Wrapped versus
        # intentionally broken lines cannot be distinguished in a capture.
        text = "".join(char for char in text if char.isprintable())
        if self.kind == "herdr":
            if keys := _herdr_keys(text):
                await _run("hc", "keys", self.target, *keys)
        elif text:
            await self._tmux("send-keys", "-t", self.target, "-l", "--", text)

    async def require_compact_box(self) -> None:
        for attempt in range(_SCREEN_SETTLE_POLLS):
            try:
                _require_compact_box(await self._screen())
            except DraftChanged:
                raise
            except TerminalUnavailable:
                if attempt == _SCREEN_SETTLE_POLLS - 1:
                    raise
                await asyncio.sleep(_SCREEN_POLL_SECONDS)
            else:
                return

    async def press_enter(self) -> None:
        await self._keys("enter", tmux_keys=("Enter",))

    async def _keys(self, *herdr_keys: str, tmux_keys: tuple[str, ...]) -> None:
        if self.kind == "herdr":
            await _run("hc", "keys", self.target, *herdr_keys)
        else:
            await self._tmux("send-keys", "-t", self.target, *tmux_keys)

    async def _tmux(self, *args: str) -> str:
        return await _run("tmux", "-S", self.socket, *args)
