"""Interactive preview and editor for the user's statusline layout."""

from __future__ import annotations

import json
from collections.abc import Sequence
from dataclasses import dataclass, replace
from time import monotonic

from prompt_toolkit.application import Application, get_app
from prompt_toolkit.formatted_text import ANSI, StyleAndTextTuples, to_formatted_text
from prompt_toolkit.key_binding import KeyBindings, KeyPressEvent
from prompt_toolkit.layout import HSplit, Layout, Window
from prompt_toolkit.layout.controls import FormattedTextControl
from prompt_toolkit.layout.dimension import Dimension
from prompt_toolkit.styles import Style
from tomlkit.exceptions import TOMLKitError

from meridian.lib.platform import get_home_path
from meridian.lib.statusline.config_store import save_statusline_segments
from meridian.lib.statusline.fast_config import (
    DEFAULT_SEGMENTS,
    SEGMENT_SPECS,
    load_fast_statusline_config,
)
from meridian.lib.statusline.install import (
    HarnessStatuslineStatus,
    StatuslineChange,
    get_statusline_statuses,
    install_statuslines,
    uninstall_statuslines,
)
from meridian.lib.statusline.payload import parse_payload
from meridian.lib.statusline.render import SAMPLE_PAYLOADS, render_statusline

_STYLE = Style.from_dict(
    {
        "title": "bold",
        "heading": "bold",
        "selected": "reverse",
        "muted": "ansibrightblack",
        "unsaved": "ansiyellow",
        "installed": "ansigreen",
        "error": "ansired",
    }
)
_SEGMENTS = {key: (name, description) for key, name, description in SEGMENT_SPECS}
_PREVIEWS = {"claude": "Claude Code", "agy": "agy"}
_SAMPLES = {
    harness: parse_payload(harness, json.dumps(raw)) for harness, raw in SAMPLE_PAYLOADS.items()
}
_SAMPLES["claude"] = replace(_SAMPLES["claude"], branch="feat/statusline")


@dataclass
class _Editor:
    saved: tuple[str, ...]
    order: list[str]
    enabled: set[str]
    cursor: int = 0

    @classmethod
    def open(cls, segments: tuple[str, ...]) -> _Editor:
        order = list(dict.fromkeys((*segments, *_SEGMENTS)))
        return cls(segments, order, set(segments))

    @property
    def segments(self) -> tuple[str, ...]:
        return tuple(segment for segment in self.order if segment in self.enabled)

    @property
    def dirty(self) -> bool:
        return self.segments != self.saved

    def move(self, delta: int, *, reorder: bool = False) -> None:
        target = max(0, min(self.cursor + delta, len(self.order) - 1))
        if reorder:
            self.order[self.cursor], self.order[target] = (
                self.order[target],
                self.order[self.cursor],
            )
        self.cursor = target

    def toggle(self) -> None:
        self.enabled.symmetric_difference_update((self.order[self.cursor],))

    def reset(self) -> None:
        self.order = list(dict.fromkeys((*DEFAULT_SEGMENTS, *_SEGMENTS)))
        self.enabled = set(DEFAULT_SEGMENTS)
        self.cursor = 0


def _preview(harness: str, segments: Sequence[str], width: int) -> ANSI:
    data = _SAMPLES[harness]
    expires = data.cache_expires_at
    rendered = render_statusline(
        data,
        harness=harness,
        segments=segments,
        agent="tech-lead",
        meridian_id="c20928",
        work="auth-fix",
        now=expires - 12 * 60 if expires is not None else None,
        width=width,
    )
    return ANSI(rendered)


def _segment_rows(editor: _Editor) -> StyleAndTextTuples:
    rows: StyleAndTextTuples = []
    for index, key in enumerate(editor.order):
        name, description = _SEGMENTS[key]
        selected = index == editor.cursor
        if selected:
            rows.append(("[SetCursorPosition]", ""))
        mark = "x" if key in editor.enabled else " "
        style = "class:selected" if selected else "" if key in editor.enabled else "class:muted"
        rows.extend(
            ((style, f" {'>' if selected else ' '} [{mark}] {name:<13} {description}"), ("", "\n"))
        )
    return rows[:-1]


def _harness_rows(
    statuses: Sequence[HarnessStatuslineStatus], changes: dict[str, StatuslineChange]
) -> StyleAndTextTuples:
    rows: StyleAndTextTuples = []
    for status in statuses:
        if not status.supported:
            continue
        rows.append(("", f" {status.harness:<6} "))
        style = (
            "class:installed"
            if status.state == "installed"
            else "class:error"
            if status.state == "error"
            else ""
        )
        rows.append((style, status.state.replace("_", " ")))
        change = changes.get(status.harness)
        if change is not None:
            label = change.outcome.replace("_", " ") if change.outcome != status.state else ""
            detail = (
                change.detail if change.outcome in {"error", "skipped", "not_installed"} else ""
            )
            action = ": ".join(filter(None, (label, detail)))
            if action:
                style = "class:error" if change.outcome == "error" else "class:muted"
                rows.append((style, f"   {action}"))
        rows.append(("", "\n"))
    return rows[:-1]


def _heading(text: str) -> Window:
    return Window(FormattedTextControl(text), height=1, style="class:heading")


def run_customizer() -> None:
    """Open the full-screen statusline customizer."""
    editor = _Editor.open(load_fast_statusline_config().segments)
    statuses = get_statusline_statuses()
    changes: dict[str, StatuslineChange] = {}
    notice = ""
    notice_style = ""
    notice_expires = 0.0

    bindings = KeyBindings()
    for key, delta, reorder in (
        ("up", -1, False),
        ("k", -1, False),
        ("down", 1, False),
        ("j", 1, False),
        ("s-up", -1, True),
        ("K", -1, True),
        ("[", -1, True),
        ("s-down", 1, True),
        ("J", 1, True),
        ("]", 1, True),
    ):
        # Shift+arrow is not sent by every terminal; the letter and bracket bindings also work.
        def move(_event: KeyPressEvent, delta: int = delta, reorder: bool = reorder) -> None:
            editor.move(delta, reorder=reorder)

        bindings.add(key)(move)

    def toggle(_event: KeyPressEvent) -> None:
        editor.toggle()

    def reset(_event: KeyPressEvent) -> None:
        editor.reset()

    def save(_event: KeyPressEvent) -> None:
        nonlocal notice, notice_style, notice_expires
        try:
            path = save_statusline_segments(editor.segments)
        except (OSError, ValueError, TOMLKitError) as error:
            notice, notice_style, notice_expires = f"Cannot save: {error}", "class:error", 0
        else:
            editor.saved = editor.segments
            home = get_home_path()
            label = f"~/{path.relative_to(home)}" if path.is_relative_to(home) else str(path)
            notice, notice_style = f"Saved to {label}", "class:installed"
            notice_expires = monotonic() + 4

    def change(event: KeyPressEvent) -> None:
        nonlocal statuses, changes
        action = install_statuslines if event.data == "i" else uninstall_statuslines
        changes = {result.harness: result for result in action(None)}
        statuses = get_statusline_statuses()

    def quit_editor(event: KeyPressEvent) -> None:
        event.app.exit()

    bindings.add(" ")(toggle)
    bindings.add("enter")(toggle)
    bindings.add("r")(reset)
    bindings.add("s")(save)
    bindings.add("i")(change)
    bindings.add("u")(change)
    for key in ("q", "escape", "c-c"):
        bindings.add(key)(quit_editor)

    def title() -> StyleAndTextTuples:
        return [
            ("class:title", " Meridian statusline"),
            ("class:unsaved", "  * unsaved" if editor.dirty else ""),
        ]

    def preview() -> StyleAndTextTuples:
        width = get_app().output.get_size().columns
        rows: StyleAndTextTuples = []
        for harness, label in _PREVIEWS.items():
            rows.append(("class:muted", f" {label}\n"))
            rows.extend(to_formatted_text(_preview(harness, editor.segments, width)))
            rows.append(("", "\n"))
        return rows[:-1]

    def save_notice() -> StyleAndTextTuples:
        if notice and (not notice_expires or monotonic() < notice_expires):
            return [(notice_style, f" {notice}")]
        return []

    segments = FormattedTextControl(lambda: _segment_rows(editor), focusable=True)
    layout = Layout(
        HSplit(
            [
                Window(FormattedTextControl(title), height=1),
                _heading(" Live preview"),
                Window(FormattedTextControl(preview), height=4),
                _heading(" Segments"),
                Window(
                    FormattedTextControl(" ↑↓ Move   Space Toggle   J/K Reorder   r Reset"),
                    height=1,
                    style="class:muted",
                ),
                Window(
                    segments,
                    height=Dimension(min=1, preferred=len(_SEGMENTS), max=len(_SEGMENTS)),
                    always_hide_cursor=True,
                ),
                _heading(" Harnesses & actions"),
                Window(
                    FormattedTextControl(lambda: _harness_rows(statuses, changes)),
                    wrap_lines=True,
                    dont_extend_height=True,
                ),
                Window(
                    FormattedTextControl(" Codex and OpenCode: unsupported"),
                    height=1,
                    style="class:muted",
                ),
                Window(
                    FormattedTextControl(" s Save  i Install  u Uninstall  q Quit"),
                    height=1,
                    style="class:muted",
                ),
                Window(
                    FormattedTextControl(save_notice),
                    height=Dimension(preferred=1, max=1),
                ),
            ]
        ),
        focused_element=segments,
    )
    app: Application[None] = Application(
        layout=layout,
        key_bindings=bindings,
        full_screen=True,
        style=_STYLE,
        refresh_interval=1,
    )
    app.ttimeoutlen = 0.05
    app.run()
