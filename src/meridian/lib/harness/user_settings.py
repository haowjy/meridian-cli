"""Edit a harness's user settings file without reformatting it.

Each adapter names the files and entries it needs in ``user_settings``. A real launch
adds what's missing before the harness starts, keeping the person's own entries,
comments, line endings and byte-order mark. JSON with comments and trailing commas is
accepted. Bind warns about malformed files and conflicting entries, which stay unchanged.
"""

from __future__ import annotations

import hashlib
import json
import os
from collections.abc import Callable, Generator
from contextlib import contextmanager
from dataclasses import dataclass, field
from pathlib import Path

from meridian.lib.platform.atomic import AtomicReplaceDurabilityError, atomic_replace
from meridian.lib.platform.locking import lock_file
from meridian.lib.state.user_paths import get_user_home

type JsonValue = object
type KeyPath = tuple[str, ...]


@dataclass
class _Node:
    start: int
    end: int
    value: JsonValue
    children: list[_Child]
    kind: str  # "object", "array" or "scalar"


@dataclass
class _Child:
    key: str | None
    start: int
    node: _Node
    comma: int | None


class _ParseError(ValueError):
    pass


class _ConflictError(ValueError):
    pass


def _bad_constant(token: str) -> JsonValue:
    raise _ParseError(f"invalid JSON constant: {token}")


_DECODER = json.JSONDecoder(parse_constant=_bad_constant)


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
            value, end = _DECODER.raw_decode(self.text, start)
        except ValueError as error:
            raise _ParseError(f"invalid value at offset {start}") from error
        self.pos = end
        return _Node(start, end, value, [], "scalar")

    def _container(self, kind: str, close: str) -> _Node:
        start = self.pos
        self.pos += 1
        children: list[_Child] = []
        while True:
            self._skip()
            if self.text.startswith(close, self.pos):
                self.pos += 1
                break
            entry_start = self.pos
            key: str | None = None
            if kind == "object":
                if self.text[self.pos : self.pos + 1] != '"':
                    raise _ParseError(f"object key is not a string at offset {self.pos}")
                key_node = self._value()
                assert isinstance(key_node.value, str)
                key = key_node.value
                self._skip()
                if not self.text.startswith(":", self.pos):
                    raise _ParseError(f"expected ':' at offset {self.pos}")
                self.pos += 1
            child = self._value()
            self._skip()
            comma = self.pos if self.text.startswith(",", self.pos) else None
            if comma is not None:
                self.pos += 1
            elif not self.text.startswith(close, self.pos):
                raise _ParseError(f"expected ',' or {close!r} at offset {self.pos}")
            children.append(_Child(key, entry_start, child, comma))
        value: JsonValue = (
            {child.key: child.node.value for child in children}
            if kind == "object"
            else [child.node.value for child in children]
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

        if "\n" not in text[node.start : node.end]:
            return " "
        if node.children:
            last = node.children[-1]
            if "\n" in text[node.start : last.start]:
                return self.newline + _line_indent(text, last.start)
        return self.newline + _line_indent(text, node.start) + "  "

    def render(self, value: JsonValue, indent: str | None, unit: int) -> str:
        """``value`` on one line, or over lines under ``indent``, ``unit`` spaces a level."""

        if indent is None:
            return json.dumps(value, ensure_ascii=False, allow_nan=False)
        rendered = json.dumps(value, ensure_ascii=False, indent=unit, allow_nan=False)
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
    # The harness itself can't read comments or trailing commas in this file, so an entry added to a
    # file that has them would do nothing.
    strict_json: bool = False


def _insert(text: str, node: _Node, pieces: list[str], style: _Style) -> str:
    """Add ``pieces`` (rendered children) after the last child of a container."""

    separator = style.separator(text, node)
    at = node.end - 1
    while at > node.start + 1 and text[at - 1] in " \t\r\n":
        at -= 1
    insertion = ("," + separator).join(pieces)
    if node.children:
        last = node.children[-1]
        if last.comma is not None:
            insertion += ","
        else:
            at += 1
            text = text[: last.node.end] + "," + text[last.node.end :]
    insertion = separator + insertion if node.children or separator != " " else insertion
    return text[:at] + insertion + text[at:]


def _parse_object(text: str) -> _Node:
    try:
        root = _Parser(text).document()
    except RecursionError as error:
        raise _ParseError("settings are nested too deeply") from error
    if root.kind != "object":
        raise _ParseError("the top level is not an object")
    return root


def _child(node: _Node, key: str) -> _Node | None:
    return next((child.node for child in reversed(node.children) if child.key == key), None)


def _apply(
    text: str, wanted: ListEntries | ObjectEntry, style: _Style, *, replace: bool = False
) -> str:
    """Splice in the missing entry, or overwrite only the value if asked explicitly."""

    node = _parse_object(text)
    key_path = wanted.key_path
    for depth, key in enumerate(key_path):
        child = _child(node, key)
        if child is None:
            missing: JsonValue = (
                list(wanted.entries) if isinstance(wanted, ListEntries) else wanted.value
            )
            for outer in reversed(key_path[depth + 1 :]):
                missing = {outer: missing}
            rendered = _render_child(text, node, style, missing)
            return _insert(text, node, [f"{json.dumps(key)}: {rendered}"], style)
        final = depth == len(key_path) - 1
        if final and isinstance(wanted, ObjectEntry):
            if replace:
                rendered = _render_child(text, node, style, wanted.value)
                return text[: child.start] + rendered + text[child.end :]
            if wanted.conflict is not None and (problem := wanted.conflict(child.value)):
                raise _ConflictError(problem)
            return text
        expected = "array" if final else "object"
        if child.kind != expected:
            raise _ParseError(f"{'.'.join(key_path[: depth + 1])} is not an {expected}")
        node = child
    assert isinstance(wanted, ListEntries)
    seen = {wanted.identity(item.node.value) for item in node.children}
    absent = [entry for entry in wanted.entries if wanted.identity(entry) not in seen]
    if not absent:
        return text
    pieces = [json.dumps(entry, ensure_ascii=False) for entry in absent]
    return _insert(text, node, pieces, style)


def _render_child(text: str, parent: _Node, style: _Style, value: JsonValue) -> str:
    separator = style.separator(text, parent)
    indent = separator[len(style.newline) :] if separator != " " else None
    unit = len(indent or "") - len(_line_indent(text, parent.start))
    return style.render(value, indent, unit if unit > 0 else 2)


_BOM = "\ufeff"


def _read_text(path: Path) -> str | None:
    try:
        with path.open(encoding="utf-8", newline="") as handle:
            return handle.read()
    except FileNotFoundError:
        return None


def _split_document(text: str) -> tuple[str, str, _Style]:
    bom = _BOM if text.startswith(_BOM) else ""
    body = text.removeprefix(bom)
    return bom, body, _Style("\r\n" if "\r\n" in body else "\n")


def _write_text(target: Path, text: str) -> None:
    # Bytes, so no newline translation touches the file's own line endings.
    with atomic_replace(target, mode="wb") as handle:
        handle.write(text.encode("utf-8", errors="backslashreplace"))


def _planned(settings: UserSettings) -> tuple[Path, str | None, str]:
    """The file to write, its current text (``None`` when absent) and the text it needs.

    Raises ``OSError``, ``UnicodeDecodeError`` or ``_ParseError`` when it can't be planned.
    """

    target = settings.path.resolve()
    original = _read_text(target)
    updated = _updated_document(original, settings.entries)
    if settings.strict_json:
        try:
            json.loads(updated.removeprefix(_BOM))
        except ValueError as error:
            raise _ParseError(
                "it has comments or trailing commas, and its harness can read none of the file "
                "until you remove them"
            ) from error
    return target, original, updated


def _updated_document(
    original: str | None, entries: tuple[ListEntries | ObjectEntry, ...], *, replace: bool = False
) -> str:
    bom, body, style = _split_document(original or "")
    fresh = not body.strip()
    text = "{}" if fresh else body
    for wanted in entries:
        text = _apply(text, wanted, style, replace=replace)
    if fresh:
        text = json.dumps(json.loads(text), ensure_ascii=False, indent=2) + "\n"
    return bom + text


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


@contextmanager
def user_settings_transaction(path: Path) -> Generator[None]:
    """Serialize Meridian's writers of the same native settings file."""

    digest = hashlib.sha256(os.fsencode(path.resolve())).hexdigest()
    with lock_file(get_user_home() / "locks" / "user-settings" / f"{digest}.lock"):
        yield


def ensure_user_settings(files: tuple[UserSettings, ...]) -> tuple[str, ...]:
    """Add missing entries independently to each file and return any warnings."""

    warnings: list[str] = []
    for settings in files:
        try:
            with user_settings_transaction(settings.path):
                target, original, text = _planned(settings)
                if text != original:
                    _write_text(target, text)
        except AtomicReplaceDurabilityError:
            # The rename committed; only crash durability of the directory entry is weaker.
            pass
        except _SETTINGS_ERRORS as error:
            warnings.append(_warning(settings, error))
    return tuple(warnings)


def _entry_parent(path: Path, body: str, keys: KeyPath) -> _Node | None:
    if not body.strip():
        return None
    try:
        node = _parse_object(body)
    except _ParseError as error:
        raise _ParseError(f"{path}: {error}") from error
    for key in keys:
        child = _child(node, key)
        if child is None or child.kind != "object":
            return None
        node = child
    return node


def _require_key_path(key_path: KeyPath) -> None:
    if not key_path:
        raise ValueError("settings key path cannot be empty")


def read_object_entry(path: Path, key_path: KeyPath) -> tuple[bool, JsonValue]:
    """Read one effective key, distinguishing an absent key from a JSON null."""

    _require_key_path(key_path)
    original = _read_text(path)
    if original is None:
        return False, None
    parent = _entry_parent(path, original.removeprefix(_BOM), key_path[:-1])
    child = _child(parent, key_path[-1]) if parent is not None else None
    return (True, child.value) if child is not None else (False, None)


def set_object_entry(path: Path, key_path: KeyPath, value: JsonValue) -> None:
    """Set a key, creating missing parents and keeping unrelated settings text."""

    _require_key_path(key_path)
    target = path.resolve()
    original = _read_text(target)
    try:
        updated = _updated_document(original, (ObjectEntry(key_path, value),), replace=True)
    except _ParseError as error:
        raise _ParseError(f"{target}: {error}") from error
    if updated != original:
        _write_text(target, updated)


def _entry_span(text: str, child: _Child) -> tuple[int, int]:
    start, end = child.start, child.node.end
    if child.comma is not None and not text[end : child.comma].strip():
        end = child.comma + 1
    line_start = text.rfind("\n", 0, start) + 1
    line_end = text.find("\n", end)
    if line_end != -1 and not text[line_start:start].strip() and not text[end:line_end].strip():
        return line_start, line_end + 1
    return start, end


def remove_object_entry(path: Path, key_path: KeyPath) -> bool:
    """Remove a key and its separators, leaving other entries and comments alone."""

    _require_key_path(key_path)
    target = path.resolve()
    original = _read_text(target)
    if original is None:
        return False
    bom, body, _ = _split_document(original)
    parent = _entry_parent(target, body, key_path[:-1])
    if parent is None:
        return False
    spans: list[tuple[int, int]] = []
    last_kept: _Child | None = None
    for child in parent.children:
        if child.key != key_path[-1]:
            last_kept = child
            continue
        start, end = _entry_span(body, child)
        spans.append((start, end))
        if child.comma is not None and child.comma >= end:
            # Keep comments between the value and the comma.
            spans.append((child.comma, child.comma + 1))
    if not spans:
        return False
    if parent.children[-1].comma is None and last_kept is not None and last_kept.comma is not None:
        spans.append((last_kept.comma, last_kept.comma + 1))
    for start, end in sorted(spans, reverse=True):
        body = body[:start] + body[end:]
    _write_text(target, bom + body)
    return True


__all__ = [
    "ListEntries",
    "ObjectEntry",
    "UserSettings",
    "ensure_user_settings",
    "read_object_entry",
    "remove_object_entry",
    "set_object_entry",
    "user_settings_problem",
    "user_settings_transaction",
]
