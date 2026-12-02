"""Add Meridian's entries to a harness's user settings file, leaving every other byte alone.

Each adapter names the files and entries it needs in ``user_settings``. A real launch
adds what's missing before the harness starts, keeping the person's own entries,
comments, line endings and byte-order mark. JSON with comments and trailing commas is
accepted. Bind warns about malformed files and conflicting entries, which stay unchanged.
"""

from __future__ import annotations

import json
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path

from meridian.lib.platform.atomic import AtomicReplaceDurabilityError, atomic_replace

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


class _ConflictError(ValueError):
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


@dataclass(frozen=True)
class _Style:
    newline: str  # the file's line ending

    def separator(self, text: str, node: _Node) -> str:
        """What goes before a new child: a new line at the children's indent, or a space."""

        if not node.children:
            return " "
        last = node.children[-1][1]
        if "\n" not in text[node.start : last.start]:
            return " "
        return self.newline + _line_indent(text, last.start)

    def render(self, value: JsonValue, indent: str | None, unit: int) -> str:
        """``value`` on one line, or over lines under ``indent``, ``unit`` spaces a level."""

        if indent is None:
            return json.dumps(value, ensure_ascii=False)
        rendered = json.dumps(value, ensure_ascii=False, indent=unit)
        return rendered.replace("\n", self.newline + indent)


def _whole(entry: JsonValue) -> object:
    return json.dumps(entry, sort_keys=True)


@dataclass(frozen=True)
class ListEntries:
    """Entries that must be in the list at ``key_path``, created as needed."""

    key_path: tuple[str, ...]
    entries: tuple[JsonValue, ...]
    # An entry is present when a list item has the same identity. A narrower identity than
    # the whole entry lets the person's own rule for the same thing stand in for it.
    identity: Callable[[JsonValue], object] = field(default=_whole)


@dataclass(frozen=True)
class ObjectEntry:
    """A value for one object key, creating parent objects as needed."""

    key_path: KeyPath
    value: JsonValue
    # A harness can check the fields it relies on and let the user's other fields stand.
    conflict: Callable[[JsonValue], str | None] | None = None


@dataclass(frozen=True)
class UserSettings:
    """A harness's user settings file and the entries Meridian keeps in it."""

    path: Path
    entries: tuple[ListEntries | ObjectEntry, ...]
    description: str = "its command allows"
    problem_hint: str = (
        "Sessions you start without Meridian will ask before running Meridian's "
        "commands; this launch carries its own."
    )


def _insert(text: str, node: _Node, pieces: list[str], style: _Style) -> str:
    """Add ``pieces`` (rendered children) after the last child of a container."""

    separator = style.separator(text, node)
    if node.children:
        at = node.children[-1][1].end
        insertion = "".join(f",{separator}{piece}" for piece in pieces)
    else:
        at = node.start + 1
        insertion = ", ".join(pieces)
    return text[:at] + insertion + text[at:]


def _apply(text: str, wanted: ListEntries | ObjectEntry, style: _Style) -> str:
    """Splice in the missing entry or return the text unchanged."""

    node = _Parser(text).document()
    if node.kind != "object":
        raise _ParseError("the top level is not an object")
    key_path = wanted.key_path
    for depth, key in enumerate(key_path):
        child = next((child for name, child in reversed(node.children) if name == key), None)
        if child is None:
            missing: JsonValue = (
                list(wanted.entries) if isinstance(wanted, ListEntries) else wanted.value
            )
            for outer in reversed(key_path[depth + 1 :]):
                missing = {outer: missing}
            separator = style.separator(text, node)
            indent = separator[len(style.newline) :] if separator != " " else None
            unit = len(indent or "") - len(_line_indent(text, node.start))
            rendered = style.render(missing, indent, unit if unit > 0 else 2)
            return _insert(text, node, [f"{json.dumps(key)}: {rendered}"], style)
        final = depth == len(key_path) - 1
        if final and isinstance(wanted, ObjectEntry):
            if wanted.conflict is not None and (problem := wanted.conflict(child.value)):
                raise _ConflictError(problem)
            return text
        expected = "array" if final else "object"
        if child.kind != expected:
            raise _ParseError(f"{'.'.join(key_path[: depth + 1])} is not an {expected}")
        node = child
    assert isinstance(wanted, ListEntries)
    seen = {wanted.identity(item.value) for _, item in node.children}
    absent = [entry for entry in wanted.entries if wanted.identity(entry) not in seen]
    if not absent:
        return text
    pieces = [json.dumps(entry, ensure_ascii=False) for entry in absent]
    return _insert(text, node, pieces, style)


_BOM = "\ufeff"


def _planned(settings: UserSettings) -> tuple[Path, str | None, str]:
    """The file to write, its current text (``None`` when absent) and the text it needs.

    Raises ``OSError``, ``UnicodeDecodeError`` or ``_ParseError`` when it can't be planned.
    """

    target = settings.path.resolve()
    try:
        with target.open(encoding="utf-8", newline="") as handle:
            original: str | None = handle.read()
    except FileNotFoundError:
        original = None
    current = original or ""
    bom = _BOM if current.startswith(_BOM) else ""
    body = current.removeprefix(bom)
    fresh = not body.strip()
    style = _Style("\r\n" if "\r\n" in body else "\n")
    text = "{}" if fresh else body
    for wanted in settings.entries:
        text = _apply(text, wanted, style)
    if fresh:
        text = json.dumps(json.loads(text), ensure_ascii=False, indent=2) + "\n"
    return target, original, bom + text


def _warning(settings: UserSettings, error: Exception) -> str:
    if isinstance(error, _ConflictError):
        return f"{settings.path}: {error}. {settings.problem_hint}"
    reason = str(error) if isinstance(error, _ParseError) else f"{type(error).__name__}: {error}"
    return (
        f"Meridian can't add {settings.description} to {settings.path} ({reason}). "
        f"{settings.problem_hint}"
    )


_SETTINGS_ERRORS = (OSError, UnicodeDecodeError, _ParseError, _ConflictError)


def user_settings_problem(settings: UserSettings) -> str | None:
    """What to tell the user if a file cannot take Meridian's entries; never writes."""

    try:
        _planned(settings)
    except _SETTINGS_ERRORS as error:
        return _warning(settings, error)
    return None


def ensure_user_settings(files: tuple[UserSettings, ...]) -> tuple[str, ...]:
    """Add missing entries independently to each file and return any warnings."""

    warnings: list[str] = []
    for settings in files:
        try:
            target, original, text = _planned(settings)
            if text != original:
                target.parent.mkdir(parents=True, exist_ok=True)
                # Bytes, so no newline translation touches the file's own line endings.
                with atomic_replace(target, mode="wb") as handle:
                    handle.write(text.encode("utf-8"))
        except AtomicReplaceDurabilityError:
            # The rename committed; only crash durability of the directory entry is weaker.
            pass
        except _SETTINGS_ERRORS as error:
            warnings.append(_warning(settings, error))
    return tuple(warnings)


__all__ = [
    "ListEntries",
    "ObjectEntry",
    "UserSettings",
    "ensure_user_settings",
    "user_settings_problem",
]
