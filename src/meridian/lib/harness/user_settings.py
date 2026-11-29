"""Add Meridian's entries to a harness's user settings file, leaving every other byte alone.

A harness whose user settings can allow Meridian's commands (Claude, OpenCode) gets them
there on every launch, so sessions Meridian didn't start can run them too. Entries are only
ever added: a launch appends what is missing to the lists it names and never removes or
reorders anything, so the person's own entries, comments and formatting survive. A file
that doesn't parse (JSON with comments and trailing commas is accepted) is left as it is and
the launch says why.
"""

from __future__ import annotations

import json
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path

import structlog

from meridian.lib.launch.launch_types import UserGrantsResolution
from meridian.lib.platform.atomic import AtomicReplaceDurabilityError, atomic_write_text

logger = structlog.get_logger(__name__)

type JsonValue = object
type KeyPath = tuple[str, ...]


@dataclass
class _Node:
    start: int
    end: int
    value: JsonValue
    # Objects: (key, value node) in file order. Arrays: (None, item node).
    children: list[tuple[str | None, _Node]]
    kind: str  # "object", "array" or "scalar"


class _ParseError(ValueError):
    pass


class _Parser:
    """A JSONC reader that keeps every value's span, so edits can splice the text."""

    def __init__(self, text: str) -> None:
        self.text = text
        self.pos = 0

    def _skip(self) -> None:
        text = self.text
        while self.pos < len(text):
            char = text[self.pos]
            if char in " \t\r\n":
                self.pos += 1
            elif text.startswith("//", self.pos):
                newline = text.find("\n", self.pos)
                self.pos = len(text) if newline < 0 else newline + 1
            elif text.startswith("/*", self.pos):
                close = text.find("*/", self.pos + 2)
                if close < 0:
                    raise _ParseError("unterminated comment")
                self.pos = close + 2
            else:
                return

    def document(self) -> _Node:
        self._skip()
        node = self._value()
        self._skip()
        if self.pos != len(self.text):
            raise _ParseError(f"unexpected text at offset {self.pos}")
        return node

    def _value(self) -> _Node:
        self._skip()
        if self.pos >= len(self.text):
            raise _ParseError("unexpected end of file")
        char = self.text[self.pos]
        if char == "{":
            return self._container("object", "}")
        if char == "[":
            return self._container("array", "]")
        start = self.pos
        try:
            value, end = json.JSONDecoder().raw_decode(self.text, start)
        except json.JSONDecodeError as error:
            raise _ParseError(f"invalid value at offset {start}") from error
        self.pos = end
        return _Node(start, end, value, [], "scalar")

    def _container(self, kind: str, close: str) -> _Node:
        start = self.pos
        self.pos += 1
        children: list[tuple[str | None, _Node]] = []
        while True:
            self._skip()
            if self.text.startswith(close, self.pos):
                self.pos += 1
                break
            key: str | None = None
            if kind == "object":
                key_node = self._value()
                if not isinstance(key_node.value, str):
                    raise _ParseError(f"object key is not a string at offset {key_node.start}")
                key = key_node.value
                self._skip()
                if not self.text.startswith(":", self.pos):
                    raise _ParseError(f"expected ':' at offset {self.pos}")
                self.pos += 1
            children.append((key, self._value()))
            self._skip()
            if self.text.startswith(",", self.pos):
                self.pos += 1
            elif not self.text.startswith(close, self.pos):
                raise _ParseError(f"expected ',' or {close!r} at offset {self.pos}")
        value: JsonValue = (
            {key: child.value for key, child in children}
            if kind == "object"
            else [child.value for _, child in children]
        )
        return _Node(start, self.pos, value, children, kind)


def _line_indent(text: str, offset: int) -> str:
    line_start = text.rfind("\n", 0, offset) + 1
    line = text[line_start:offset]
    return line[: len(line) - len(line.lstrip(" \t"))]


def _separator(text: str, node: _Node) -> str:
    """What goes before a new child of ``node``: a new line at its children's indent, or a space."""

    if not node.children:
        return " "
    last = node.children[-1][1]
    if "\n" not in text[node.start : last.start]:
        return " "
    return "\n" + _line_indent(text, last.start)


def _render(value: JsonValue, indent: str | None, unit: int) -> str:
    """``value`` on one line, or spread over lines under ``indent``, ``unit`` spaces a level."""

    if indent is None:
        return json.dumps(value, ensure_ascii=False)
    return json.dumps(value, ensure_ascii=False, indent=unit).replace("\n", "\n" + indent)


def _insert(text: str, node: _Node, pieces: list[str]) -> str:
    """Add ``pieces`` (rendered children) after the last child of a container."""

    separator = _separator(text, node)
    if node.children:
        at = node.children[-1][1].end
        insertion = "".join(f",{separator}{piece}" for piece in pieces)
    else:
        at = node.start + 1
        insertion = ", ".join(pieces)
    return text[:at] + insertion + text[at:]


def _apply(text: str, key_path: KeyPath, wanted: tuple[JsonValue, ...]) -> str | None:
    """One splice toward ``wanted`` being in the list at ``key_path``; ``None`` when it is."""

    node = _Parser(text).document()
    if node.kind != "object":
        raise _ParseError("the top level is not an object")
    for depth, key in enumerate(key_path):
        child = next((child for name, child in reversed(node.children) if name == key), None)
        if child is None:
            missing: JsonValue = list(wanted)
            for outer in reversed(key_path[depth + 1 :]):
                missing = {outer: missing}
            separator = _separator(text, node)
            indent = separator[1:] if separator.startswith("\n") else None
            unit = len(indent or "") - len(_line_indent(text, node.start))
            piece = f"{json.dumps(key)}: {_render(missing, indent, unit if unit > 0 else 2)}"
            return _insert(text, node, [piece])
        expected = "array" if depth == len(key_path) - 1 else "object"
        if child.kind != expected:
            raise _ParseError(f"{'.'.join(key_path[: depth + 1])} is not an {expected}")
        node = child
    present = node.value
    assert isinstance(present, list)
    absent = [entry for entry in wanted if entry not in present]
    if not absent:
        return None
    return _insert(text, node, [json.dumps(entry, ensure_ascii=False) for entry in absent])


def _merged(text: str, additions: Mapping[KeyPath, tuple[JsonValue, ...]]) -> str:
    for key_path, wanted in additions.items():
        while (spliced := _apply(text, key_path, wanted)) is not None:
            text = spliced
    return text


def ensure_user_settings(
    path: Path, additions: Mapping[KeyPath, tuple[JsonValue, ...]]
) -> UserGrantsResolution:
    """Add each missing entry of ``additions`` to the list at its key path in ``path``.

    A symlinked file is edited at its target, so a dotfiles checkout keeps its link.
    """

    try:
        target = path.resolve()
        try:
            original = target.read_text(encoding="utf-8")
        except FileNotFoundError:
            original = None
        text = _merged(original if original is not None else "{}", additions)
        if original is None:
            text = json.dumps(json.loads(text), ensure_ascii=False, indent=2) + "\n"
        if text != original:
            target.parent.mkdir(parents=True, exist_ok=True)
            atomic_write_text(target, text)
    except AtomicReplaceDurabilityError:
        # The rename committed; only crash durability of the directory entry is weaker.
        pass
    except (OSError, UnicodeDecodeError, _ParseError) as error:
        reason = (
            str(error) if isinstance(error, _ParseError) else f"{type(error).__name__}: {error}"
        )
        logger.warning(
            "Meridian left a harness settings file unchanged; sessions there will ask before "
            "running Meridian's commands",
            path=path.as_posix(),
            reason=reason,
        )
        return UserGrantsResolution(path=path.as_posix(), error=reason)
    return UserGrantsResolution(path=path.as_posix())


__all__ = ["ensure_user_settings"]
