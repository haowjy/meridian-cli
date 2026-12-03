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
_MORE_ABOVE = re.compile(r"↑ (\d+) more lines")
_MORE_BELOW = re.compile(r"↓ (\d+) more lines")
_COMPACTING = re.compile(r"^[⠀-⣿] +Compacting conversation… \(.*esc to cancel\)$", re.M)


@dataclass(frozen=True)
class Draft:
    lines: tuple[str, ...] = ()
    above: int = 0
    below: int = 0

    def __bool__(self) -> bool:
        return bool(self.lines or self.above or self.below)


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


def _draft(screen: str) -> Draft:
    lines = _screen_lines(screen)
    footer = lines.pop().lstrip() if lines else ""
    shortcuts = footer.startswith("? for shortcuts")
    if not shortcuts and " · " not in footer:
        raise TerminalUnavailable("agy's input box is not visible at the bottom of the terminal")
    box = _prompt_lines(lines)
    if box is None:
        raise TerminalUnavailable("agy's input box could not be read")
    if box == ("",) or (shortcuts and len(box) == 1 and box[0].startswith("Auto mode: ")):
        return Draft()
    above = _MORE_ABOVE.fullmatch(box[0])
    below = _MORE_BELOW.fullmatch(box[-1])
    return Draft(
        box[bool(above) : len(box) - bool(below)],
        int(above[1]) if above else 0,
        int(below[1]) if below else 0,
    )


def _introduces_text(before: Draft, after: Draft) -> bool:
    # Ignore rows the box had to scroll to reveal: the previous capture couldn't see them.
    start = max(0, before.above - after.above)
    end = len(after.lines) - max(0, before.below - after.below)
    remaining = iter("".join(before.lines))
    return not all(char in remaining for char in "".join(after.lines[start:end]))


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
        try:
            draft = _draft(screen)
        except TerminalUnavailable:
            pass
        else:
            if _introduces_text(Draft(("/compact",)), draft):
                raise DraftChanged("the input box changed before pressing Enter")
        raise TerminalUnavailable("agy did not show its /compact menu after typing")
    box = _prompt_lines(lines[:-4])
    if box == ("/compact",):
        return
    if box is not None and _introduces_text(Draft(("/compact",)), Draft(box)):
        raise DraftChanged("the input box changed before pressing Enter")
    raise TerminalUnavailable("agy did not show exactly /compact before Enter")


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

    async def read_draft(self) -> Draft:
        screen = await self._screen()
        if _COMPACTING.search(screen):
            raise TerminalUnavailable("agy is still painting the compaction")
        return _draft(screen)

    async def read_after_compaction(self) -> Draft:
        # agy can write the checkpoint before the input box accepts a paste.
        for _ in range(_SCREEN_SETTLE_POLLS - 1):
            try:
                return await self.read_draft()
            except DraftChanged:
                raise
            except TerminalUnavailable:
                await asyncio.sleep(_SCREEN_POLL_SECONDS)
        return await self.read_draft()

    async def clear_draft(self, draft: Draft) -> None:
        # Ctrl-U removes one logical line, then its newline on a second press. Allow
        # for hidden rows, but stop rather than keep typing into a box that won't clear.
        current = draft
        for _ in range(2 * (len(draft.lines) + min(draft.above + draft.below, 32)) + 4):
            if not current.above and len(current.lines) > 1 and not current.lines[0]:
                # Ctrl-U can't clear anything before the cursor on an empty first line.
                await self._keys("down", "end", "ctrl+u", tmux_keys=("Down", "End", "C-u"))
            else:
                await self._keys("end", "ctrl+u", tmux_keys=("End", "C-u"))
            # tmux returns after writing keys, not after agy has painted the result.
            for _ in range(_SCREEN_SETTLE_POLLS):
                try:
                    after = await self.read_draft()
                except DraftChanged:
                    raise
                except TerminalUnavailable:
                    await asyncio.sleep(_SCREEN_POLL_SECONDS)
                    continue
                if not after:
                    return
                if _introduces_text(current, after):
                    raise DraftChanged("new text appeared while clearing the draft")
                if after != current:
                    current = after
                    break
                await asyncio.sleep(_SCREEN_POLL_SECONDS)
            else:
                break
        raise TerminalUnavailable("agy did not clear the draft")

    async def type_compact(self) -> None:
        if self.kind == "herdr":
            await _run("hc", "keys", self.target, *"/compact")
        else:
            await self._tmux("send-keys", "-t", self.target, "-l", "--", "/compact")

    async def restore_draft(self, draft: Draft) -> None:
        # A capture does not distinguish wrapped rows from deliberate line breaks.
        # Never replay a captured control character as a keystroke.
        text = "".join(char for char in " ".join(draft.lines) if char.isprintable())
        if self.kind == "herdr":
            if keys := _herdr_keys(text):
                await _run("hc", "keys", self.target, *keys)
        elif text:
            # Bracketed paste keeps a leading question mark from opening agy's help.
            paste = b"\x1b[200~" + text.encode() + b"\x1b[201~"
            await self._tmux("send-keys", "-t", self.target, "-H", *paste.hex(" ").split())

    async def compacting(self) -> bool:
        screen = await self._screen()
        if _COMPACTING.search(screen) is not None:
            return True
        _draft(screen)  # A clipped or hidden box cannot show whether agy stopped.
        return False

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
