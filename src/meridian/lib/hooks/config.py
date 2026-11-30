from __future__ import annotations

from collections import OrderedDict
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Literal, cast

from meridian.lib.config.errors import warn_config
from meridian.lib.config.layers import iter_config_layers
from meridian.lib.config.user_only import (
    read_user_only_section,
    user_config_path,
)
from meridian.lib.hooks.schema import hook_row_values, hooks_from_spec, normalize_hook_row
from meridian.lib.hooks.types import (
    NOTIFICATION_EVENTS,
    USER_HOOK_SOURCE,
    Hook,
    HookEventName,
)
from meridian.lib.utils.json_shapes import json_object

if TYPE_CHECKING:
    from meridian.lib.ops.runtime import RuntimeAuthoritySnapshot

# Meridian's own rows rank first, so any config layer overrides them.
DEFAULT_SOURCE = "default"
HOOK_SOURCE_PRECEDENCE: tuple[str, ...] = (DEFAULT_SOURCE, "user", "project", "local")

# One `notify` route per notification event; a config row of the same name and
# event (an unnamed `builtin = "notify"` row is named `notify`) replaces it.
_DEFAULT_HOOKS: tuple[Hook, ...] = tuple(
    Hook(name="notify", event=event, source=DEFAULT_SOURCE, builtin="notify")
    for event in NOTIFICATION_EVENTS
)


@dataclass(frozen=True)
class HooksConfig:
    """Resolved hook config after source layering and override semantics."""

    hooks: tuple[Hook, ...]


class HookConfigError(ValueError):
    """A syntactically readable config contains invalid hook rows."""


@dataclass(frozen=True)
class IgnoredHook:
    name: str
    event: str
    source: str
    reason: str


@dataclass(frozen=True)
class HookConfigLoad:
    """Executable rows, invalid-row errors and ignored project commands."""

    config: HooksConfig
    errors: tuple[str, ...] = ()
    ignored: tuple[IgnoredHook, ...] = ()

    def require_valid(self) -> HooksConfig:
        """Return the config or raise every invalid-row diagnostic."""

        if len(self.errors) == 1:
            raise HookConfigError(self.errors[0])
        if self.errors:
            details = "\n".join(f"- {error}" for error in self.errors)
            raise HookConfigError(f"Invalid hook rows:\n{details}")
        return self.config


def _hooks_from_payload(
    payload: dict[str, object],
    *,
    source: str,
    file: Path,
    canonical_user: bool,
    rows: Literal["commands", "builtins", "all"] = "all",
) -> HookConfigLoad:
    hooks: list[Hook] = []
    errors: list[str] = []
    ignored: list[IgnoredHook] = []

    raw_hooks = payload.get("hooks")
    if raw_hooks is None:
        return HookConfigLoad(config=HooksConfig(hooks=()))

    try:
        raw_rows = hook_row_values(raw_hooks, source=f"{source}.hooks")
    except ValueError as exc:
        return HookConfigLoad(config=HooksConfig(hooks=()), errors=(str(exc),))

    for index, raw_row in enumerate(raw_rows, start=1):
        row_source = f"{source}.hooks[{index}]"
        row = json_object(raw_row)
        is_command = row is not None and "command" in row
        if rows == "commands" and not is_command:
            continue
        if rows == "builtins" and row is not None and is_command:
            # Commands are read separately from the canonical file. File identity
            # here affects diagnostics only, never which commands can execute.
            if canonical_user:
                continue
            reason = (
                f"command hooks load only from user config; move this row to '{user_config_path()}'"
            )
            ignored.append(
                IgnoredHook(
                    name=str(row.get("name", row_source)),
                    event=str(row.get("event", "")),
                    source=source,
                    reason=reason,
                )
            )
            continue
        try:
            spec = normalize_hook_row(raw_row, source=row_source, file=file)
            if spec is None:
                continue
            hooks.extend(
                hooks_from_spec(
                    spec, source=source, row_source=row_source, canonical_user=canonical_user
                )
            )
        except ValueError as exc:
            errors.append(_named_row_error(raw_row, exc))
    return HookConfigLoad(
        config=HooksConfig(hooks=tuple(hooks)), errors=tuple(errors), ignored=tuple(ignored)
    )


def _named_row_error(raw_row: object, exc: ValueError) -> str:
    """Lead with the row's own `name`, when it has one, so users find it."""

    message = str(exc)
    if message.startswith("hook "):
        return message
    if isinstance(raw_row, Mapping):
        name = cast("Mapping[str, object]", raw_row).get("name")
        if isinstance(name, str) and name.strip():
            return f"hook {name.strip()!r}: {message}"
    return message


def _apply_name_overrides(hooks: tuple[Hook, ...]) -> tuple[Hook, ...]:
    """A later row with the same name and event replaces an earlier one."""

    effective: OrderedDict[tuple[str, HookEventName], Hook] = OrderedDict()
    for hook in hooks:
        key = (hook.name, hook.event)
        effective.pop(key, None)
        effective[key] = hook
    return tuple(effective.values())


def load_hooks_config_report(
    project_root: Path,
    *,
    user_config: Path | None = None,
    authority: RuntimeAuthoritySnapshot | None = None,
) -> HookConfigLoad:
    """Load valid rows with precedence and report every invalid row."""

    hooks: list[Hook] = list(_DEFAULT_HOOKS)
    errors: list[str] = []
    ignored: list[IgnoredHook] = []
    canonical_path = user_config_path()
    loaded = _hooks_from_payload(
        {"hooks": read_user_only_section("hooks")},
        source=USER_HOOK_SOURCE,
        file=canonical_path,
        canonical_user=True,
        rows="commands",
    )
    hooks.extend(loaded.config.hooks)
    errors.extend(loaded.errors)
    for layer in iter_config_layers(project_root, authority=authority, user_config=user_config):
        try:
            canonical_user = layer.path.samefile(canonical_path)
        except OSError:
            canonical_user = False
        loaded = _hooks_from_payload(
            layer.payload,
            source=layer.name,
            file=layer.path,
            canonical_user=canonical_user,
            rows="builtins",
        )
        hooks.extend(loaded.config.hooks)
        errors.extend(loaded.errors)
        ignored.extend(loaded.ignored)

    if ignored:
        rows = ", ".join(f"{hook.source}:{hook.name}" for hook in ignored)
        warn_config(
            f"Ignoring command hooks outside user config ({rows}): {ignored[0].reason}. "
            "Command hooks outside user config will become an error after one minor release."
        )
    return HookConfigLoad(
        config=HooksConfig(hooks=_apply_name_overrides(tuple(hooks))),
        errors=tuple(dict.fromkeys(errors)),
        ignored=tuple(ignored),
    )


def load_machine_hooks_config_report() -> HookConfigLoad:
    """Load the rows a machine event runs: the user config's, and no project file.

    A project file is never opened, so a repository can't replace the owner's row by
    name and a broken one can't stop the event.
    """

    path = user_config_path()
    raw_hooks = read_user_only_section("hooks")
    if raw_hooks is None:
        return HookConfigLoad(config=HooksConfig(hooks=()))
    loaded = _hooks_from_payload(
        {"hooks": raw_hooks}, source=USER_HOOK_SOURCE, file=path, canonical_user=True
    )
    return HookConfigLoad(
        config=HooksConfig(hooks=_apply_name_overrides(loaded.config.hooks)), errors=loaded.errors
    )


def load_hooks_config(
    project_root: Path,
    *,
    user_config: Path | None = None,
    authority: RuntimeAuthoritySnapshot | None = None,
) -> HooksConfig:
    """Load hook config with precedence: default < user < project < local."""

    report = load_hooks_config_report(
        project_root,
        user_config=user_config,
        authority=authority,
    )
    return report.require_valid()
