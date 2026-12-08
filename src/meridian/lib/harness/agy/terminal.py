"""Identify and type into an agy TUI in herdr or tmux; never submit to an unknown box."""

from __future__ import annotations

import asyncio
import json
import os
import re
from contextlib import suppress
from dataclasses import dataclass
from pathlib import Path
from typing import cast

import psutil

from meridian.lib.harness.agy.state import process_dir_alive
from meridian.lib.platform.mux import MuxTerminal, valid_id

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


def _screen_lines(screen: str) -> list[str]:
    return [line.rstrip() for line in screen.rstrip().splitlines()]


def _prompt_lines(lines: list[str]) -> tuple[tuple[str, ...], int] | None:
    """The lowest ruled input box, ignoring the background task panel and statusline."""
    end = len(lines)
    for start in range(end - 1, -1, -1):
        if set(lines[start]) != {"─"}:
            continue
        box = lines[start + 1 : end]
        if (
            end < len(lines)
            and box
            and (box[0] == ">" or box[0].startswith("> "))
            and all(not line or line.startswith("  ") for line in box[1:])
        ):
            return (box[0][2:], *(line[2:] for line in box[1:])), end
        end = start
    return None


def _draft(screen: str) -> Draft:
    prompt = _prompt_lines(_screen_lines(screen))
    if prompt is None:
        raise TerminalUnavailable("agy's input box could not be read")
    return _parse_draft(prompt[0])


def _parse_draft(box: tuple[str, ...]) -> Draft:
    if box == ("",):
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
    if (prompt := _prompt_lines(lines)) is not None:
        box, end = prompt
        # The active suggestion must be /compact as well as the exact text in the box.
        for index in range(end + 3, len(lines)):
            if lines[index].lstrip() == "↑/↓ Navigate · enter Select · tab Complete":
                if (
                    box == ("/compact",)
                    and lines[index - 1] == ""
                    and lines[index - 2].lstrip().startswith("> /compact  ")
                ):
                    return
                break
        if _introduces_text(Draft(("/compact",)), _parse_draft(box)):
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
        """Leave tmux scrollback. `hc read` already reads herdr's live screen, not a viewer."""

        if self.mux.kind == "tmux":
            mode = (
                await self._tmux("display-message", "-p", "-t", self.mux.id, "#{pane_mode}")
            ).strip()
            if mode == "copy-mode":
                await self._tmux("send-keys", "-t", self.mux.id, "-X", "cancel")
            elif mode:
                raise TerminalUnavailable("tmux is showing something other than the agy pane")

    async def _screen(self) -> str:
        if self.mux.kind == "herdr":
            return await _run("hc", "read", self.mux.id)
        mode, _, screen = (
            await self._tmux(
                "display-message",
                "-p",
                "-t",
                self.mux.id,
                "#{pane_in_mode}",
                ";",
                "capture-pane",
                "-p",
                "-t",
                self.mux.id,
            )
        ).partition("\n")
        if mode != "0":
            raise DraftChanged("tmux is no longer showing the live pane")
        return screen

    async def move_to_draft_end(self) -> None:
        # agy's Ctrl-End returns from its own scrollback and moves inside a clipped draft.
        await self._keys("ctrl+end", tmux_keys=("C-End",))

    async def probe_draft(self, before: Draft) -> tuple[Draft, Draft]:
        # Both terminal captures trim trailing spaces; a space would not prove focus.
        await self._keys(".", tmux_keys=(".",))
        after = await self.read_settled_draft(before=before)
        if after == before:
            raise TerminalUnavailable("the input box did not accept the focus probe")
        if after == Draft((".",)):
            # One keystroke can replace a hint, but cannot replace a draft.
            return Draft(), after
        if not before.lines or after not in (
            Draft((*before.lines[:-1], before.lines[-1] + ".")),
            Draft((*before.lines, ".")),
        ):
            raise DraftChanged("the input box changed during the focus probe")
        return before, after

    async def read_draft(self) -> Draft:
        screen = await self._screen()
        if _COMPACTING.search(screen):
            raise TerminalUnavailable("agy is still painting the compaction")
        return _draft(screen)

    async def read_settled_draft(self, *, before: Draft | None = None) -> Draft:
        # tmux returns after writing keys, not after agy has painted the result.
        for _ in range(_SCREEN_SETTLE_POLLS - 1):
            try:
                after = await self.read_draft()
            except DraftChanged:
                raise
            except TerminalUnavailable:
                pass
            else:
                if after != before:
                    return after
            await asyncio.sleep(_SCREEN_POLL_SECONDS)
        return await self.read_draft()

    async def clear_draft(self, progress: list[Draft]) -> None:
        current = progress[-1]
        # Ctrl-U removes one logical line, then its newline on a second press.
        # Captured rows include wrapping, so they overcount the needed presses.
        for _ in range(2 * (len(current.lines) + current.above + current.below) + 4):
            await self._keys("end", "ctrl+u", tmux_keys=("End", "C-u"))
            after = await self.read_settled_draft(before=current)
            if after == current:
                break
            if _introduces_text(current, after):
                raise DraftChanged("new text appeared while clearing the draft")
            progress.append(after)
            if not after:
                return
            current = after
        raise TerminalUnavailable("agy did not clear the draft")

    async def recover_draft(
        self,
        original: Draft,
        progress: list[Draft],
        *,
        remove_compact: bool,
        enter_attempted: bool,
    ) -> bool:
        box = await self.read_settled_draft()
        if not box and enter_attempted:
            # agy discards the Undo history on submission.
            if not original:
                return False
            await self._type_draft(original)
            return bool(await self.read_settled_draft(before=box))
        # Typing /compact into the cleared box creates no Undo entry.
        pending_compact = remove_compact and box == Draft(("/compact",))
        if box != progress[-1] and not pending_compact:
            if not progress[-1] or _introduces_text(progress[-1], box):
                raise DraftChanged("the input box changed before the draft could be restored")
            # The last Ctrl-U can land before its subprocess or screen read fails.
            progress = [*progress, box]
        # Undo the known clears, including a complete clear if Enter hasn't emptied the box.
        for expected in reversed(progress[:-1]):
            await self._keys("ctrl+shift+-", tmux_keys=("C-_",))
            after = await self.read_settled_draft(before=box)
            if after == box:
                raise TerminalUnavailable("agy did not undo the draft clear")
            if after != expected:
                raise DraftChanged("the input box changed while undoing the draft clear")
            box = after
        # Undo reaches the draft with the focus probe still in it.
        await self._keys("end", "backspace", tmux_keys=("End", "BSpace"))
        if await self.read_settled_draft(before=box) != original:
            raise DraftChanged("the input box changed while removing the focus probe")
        return bool(original)

    async def type_compact(self) -> None:
        if self.mux.kind == "herdr":
            await _run("hc", "keys", self.mux.id, *"/compact")
        else:
            await self._tmux("send-keys", "-t", self.mux.id, "-l", "--", "/compact")

    async def _type_draft(self, draft: Draft) -> None:
        # Captured control characters are not keystrokes. The capture cannot
        # distinguish a wrapped row from a deliberate line break.
        lines = ["".join(char for char in line if char.isprintable()) for line in draft.lines]
        if self.mux.kind == "herdr":
            keys = [key for line in lines for key in (*_herdr_keys(line), "ctrl+j")][:-1]
            if keys:
                # herdr paces named keys at 30 ms each; a fixed timeout cuts off long drafts.
                await _run("hc", "keys", self.mux.id, *keys, timeout=2 + 0.05 * len(keys))
        elif text := "\n".join(lines):
            # Bracketed paste keeps a leading question mark from opening agy's help.
            paste = b"\x1b[200~" + text.encode() + b"\x1b[201~"
            await self._tmux("send-keys", "-t", self.mux.id, "-H", *paste.hex(" ").split())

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
        if self.mux.kind == "herdr":
            await _run("hc", "keys", self.mux.id, *herdr_keys)
        else:
            await self._tmux("send-keys", "-t", self.mux.id, *tmux_keys)

    async def _tmux(self, *args: str) -> str:
        return await _run("tmux", "-S", self.mux.socket, *args)
