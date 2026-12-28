from __future__ import annotations

import json
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, cast

from pydantic import BaseModel, ConfigDict

from meridian.lib.core.types import HarnessId, normalize_mars_target_name
from meridian.lib.core.util import FormatContext
from meridian.lib.machines.caller import command_for_reader

_KNOWN_LINK_NAMES = frozenset({*(harness.value for harness in HarnessId), "grok", "agents"})


def _is_path_like_target(value: str) -> bool:
    name = value.rstrip("/")
    if name.startswith(".") and "/" not in name and name not in {".", ".."}:
        return False  # `.claude/`, as a shell completes it
    return "/" in value or value in {".", ".."} or value.startswith("~")


def split_init_link_and_path(
    path: str | None,
    link: list[str] | None,
) -> tuple[str | None, list[str] | None]:
    """Give back the trailing positional path swallowed by greedy ``init --link``.

    Scripts pass ``meridian init --link .claude ./repo`` or ``--link .claude repo``.
    Because ``--link`` uses ``consume_multiple``, Cyclopts attaches that trailing path
    to ``link`` when no explicit ``path`` preceded it. When more than one value was
    collected and the last one is path-like or names an existing non-dotted directory
    that isn't a known harness/target name, treat it as ``path``.
    """
    if path is None and link is not None and len(link) > 1:
        last = link[-1]
        if _is_path_like_target(last) or (
            bool(last.strip())
            and not last.startswith(".")
            and last.lower() not in _KNOWN_LINK_NAMES
            and Path(last).is_dir()
        ):
            return last, link[:-1]
    return path, link


def validate_link_targets(targets: list[str]) -> None:
    """Reject empty or path-like ``--link`` values before any project write."""
    if not targets:
        raise ValueError(
            "--link requires at least one target name (for example claude or .claude)."
        )
    for target in targets:
        if not target.strip():
            raise ValueError("--link target cannot be empty.")
        if _is_path_like_target(target):
            raise ValueError(
                f"Invalid --link target {target!r}: expected a target name "
                "(for example claude or .claude), not a path."
            )


def _empty_content() -> dict[str, list[str]]:
    return {}


@dataclass(frozen=True)
class InitAddResult:
    """What ``mars add --json`` declared, and what the project then has installed."""

    declared_targets: list[str]
    declared_primary_agent: str | None
    content: dict[str, list[str]] = field(default_factory=_empty_content)
    diagnostics: list[str] = field(default_factory=lambda: [])


@dataclass(frozen=True)
class PrimaryAgentAction:
    action: str  # "none", "set", "already_set", "differs"
    agent: str | None = None
    current: str | None = None
    message: str | None = None


class InitResult(BaseModel):
    """Output from run_init_flow. Supports text and JSON output."""

    model_config = ConfigDict(frozen=True)

    ok: bool = True
    project_root: str
    config_created: bool
    packages_added: list[str]
    packages_requested: list[str]
    targets_linked: list[str]
    content: dict[str, list[str]]
    primary_agent: PrimaryAgentAction | None = None
    note: str | None = None
    diagnostics: list[str] = []
    next_step: str = "Run `meridian` to start."

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        lines = [f"Initialized {self.project_root}", ""]
        if self.note is not None:
            lines.extend((f"note: {self.note}", ""))
        if self.packages_requested:
            pkg_str = ", ".join(self.packages_requested)
            lines.append(f"  Packages:   {pkg_str} ({len(self.packages_requested)} packages)")
        if self.targets_linked:
            lines.append(f"  Targets:    {', '.join(self.targets_linked)}")
        if self.content:
            parts = [f"{len(items)} {kind}" for kind, items in self.content.items()]
            lines.append(f"  Content:    {', '.join(parts)}")
        if self.primary_agent and self.primary_agent.action == "set":
            lines.append(f"  Primary:    {self.primary_agent.agent} (set in meridian.toml)")
        elif self.primary_agent and self.primary_agent.action == "differs":
            lines.append(f"  Primary:    {self.primary_agent.message}")
        lines.append("")
        lines.append(f"{self.next_step}")
        return "\n".join(lines)


def _run_mars_json(
    project_root: Path,
    command: str,
    args: list[str],
    *,
    executable: str,
) -> tuple[dict[str, Any], list[str]]:
    """Run ``mars --json``; return its payload and its warning/error diagnostics as lines.

    On failure those lines go to stderr after Mars's own, then init exits with Mars's code.
    """

    from meridian.cli.mars_passthrough import (
        execute_mars_passthrough,
        parse_mars_passthrough,
    )

    full_args = ["--root", project_root.as_posix(), "--json", command, *args]
    request = parse_mars_passthrough(full_args, executable=executable, output_format="json")
    result = execute_mars_passthrough(request)
    payload: dict[str, Any] = json.loads(result.stdout_text) if result.stdout_text else {}
    lines = [
        f"{entry['level']}: {entry['message']}"
        for entry in payload.get("diagnostics", [])
        if entry.get("level") in {"warning", "error"}
    ]
    # A failed command prints its reason only as this object under --json.
    error: object = payload.get("error")
    if isinstance(error, dict) and isinstance(
        message := cast("dict[str, object]", error).get("message"), str
    ):
        lines.append(f"error: {message}")
    if result.returncode != 0:
        if result.stderr_text:
            sys.stderr.write(result.stderr_text)
        for line in lines:
            print(line, file=sys.stderr)
        raise SystemExit(result.returncode)
    return payload, lines


def _installed_content(project_root: Path, *, executable: str) -> dict[str, list[str]]:
    """What the project has installed, by kind, as ``mars list --json`` reports it."""

    payload, _ = _run_mars_json(project_root, "list", [], executable=executable)
    content: dict[str, list[str]] = {}
    for kind in ("agents", "skills", "bootstrap"):
        rows: object = payload.get(kind)
        if not isinstance(rows, list):
            continue
        names = sorted(
            {
                name
                for row in cast("list[object]", rows)
                if isinstance(row, dict)
                and isinstance(name := cast("dict[str, object]", row).get("name"), str)
            }
        )
        if names:
            content[kind] = names
    return content


def run_mars_add_json(
    project_root: Path,
    sources: list[str],
    *,
    executable: str,
) -> InitAddResult:

    parsed, diagnostics = _run_mars_json(project_root, "add", sources, executable=executable)
    content = _installed_content(project_root, executable=executable)
    declared_targets: list[str] = parsed.get("declared_targets", [])
    declared_primary_agent: str | None = parsed.get("declared_primary_agent")
    return InitAddResult(
        declared_targets=declared_targets,
        declared_primary_agent=declared_primary_agent,
        content=content,
        diagnostics=diagnostics,
    )


def maybe_set_primary_agent(
    project_root: Path,
    declared_primary_agent: str | None,
) -> PrimaryAgentAction:

    if not declared_primary_agent:
        return PrimaryAgentAction(action="none")

    config_path = project_root / "meridian.toml"
    if not config_path.is_file():
        return PrimaryAgentAction(action="none")

    content = config_path.read_text(encoding="utf-8")

    import tomlkit

    doc_map = cast("dict[str, Any]", tomlkit.parse(content))
    primary_table_raw: Any = doc_map.get("primary")
    primary_table: dict[str, Any] | None = (
        cast("dict[str, Any]", primary_table_raw) if isinstance(primary_table_raw, dict) else None
    )
    if primary_table is not None:
        current_agent_raw: Any = primary_table.get("agent")
        if isinstance(current_agent_raw, str) and current_agent_raw.strip():
            if current_agent_raw == declared_primary_agent:
                return PrimaryAgentAction(action="already_set", agent=declared_primary_agent)
            set_default = command_for_reader(
                f"meridian config set primary.agent {declared_primary_agent}", project=project_root
            )
            return PrimaryAgentAction(
                action="differs",
                agent=declared_primary_agent,
                current=current_agent_raw,
                message=(
                    f"Package recommends '{declared_primary_agent}' as primary agent. "
                    f"Current primary is '{current_agent_raw}'. "
                    f"Run `meridian -a {declared_primary_agent}` to try it, "
                    f"or `{set_default}` "
                    f"to change your default."
                ),
            )

    from meridian.lib.config.loader import OPTION_CATALOG
    from meridian.lib.config.preserving_edit import set_scalar_option
    from meridian.lib.platform.atomic import atomic_write_text

    option = OPTION_CATALOG.resolve_key("primary.agent")
    edit_result = set_scalar_option(content, option=option, value=declared_primary_agent)
    atomic_write_text(config_path, edit_result.text)
    return PrimaryAgentAction(action="set", agent=declared_primary_agent)


def maybe_scaffold_claude_native_agents(project_root: Path, targets: list[str]) -> bool:
    """Ensure ``[settings.native_agents]`` exists in ``mars.toml`` when ``.claude`` is linked.

    Leaves an existing ``[settings.native_agents]`` (or ``native-agents``) alone. Rewrites a
    legacy ``[settings.meridian.agent_copy]`` into ``[settings.native_agents]``, keeping its
    ``harnesses`` and dropping the emptied old table. Otherwise writes ``harnesses = ["claude"]``.
    Returns True only when ``mars.toml`` was updated.
    """
    import tomlkit

    normalized = {normalize_mars_target_name(target) for target in targets}
    if "claude" not in normalized:
        return False
    mars_toml = project_root / "mars.toml"
    if not mars_toml.is_file():
        return False

    # Round-trip edit so we preserve comments/formatting and never corrupt valid TOML.
    # A raw string append would break documents that already define an inline `settings = { ... }`.
    doc = cast("dict[str, Any]", tomlkit.parse(mars_toml.read_text(encoding="utf-8")))

    from tomlkit.items import InlineTable

    settings_raw: Any = doc.get("settings")
    settings: dict[str, Any]
    if isinstance(settings_raw, dict):
        settings = cast("dict[str, Any]", settings_raw)
        parent_inline = isinstance(settings_raw, InlineTable)
    else:
        settings = cast("dict[str, Any]", tomlkit.table())
        doc["settings"] = settings
        parent_inline = False

    if isinstance(settings.get("native_agents"), dict) or isinstance(
        settings.get("native-agents"), dict
    ):
        return False

    # A standard table cannot nest inside an inline table; match the parent's shape.
    native_agents: dict[str, Any] = cast(
        "dict[str, Any]", tomlkit.inline_table() if parent_inline else tomlkit.table()
    )

    meridian_raw: Any = settings.get("meridian")
    if isinstance(meridian_raw, dict) and isinstance(
        (legacy_copy := cast("dict[str, Any]", meridian_raw).get("agent_copy")), dict
    ):
        legacy_table = cast("dict[str, Any]", legacy_copy)
        if "harnesses" in legacy_table:
            native_agents["harnesses"] = legacy_table["harnesses"]
        else:
            native_agents["harnesses"] = []
        meridian_table = cast("dict[str, Any]", meridian_raw)
        del meridian_table["agent_copy"]
        if len(meridian_table) == 0:
            del settings["meridian"]
    else:
        native_agents["harnesses"] = ["claude"]

    settings["native_agents"] = native_agents

    from meridian.lib.platform.atomic import atomic_write_text

    content: str = tomlkit.dumps(doc)  # pyright: ignore[reportUnknownMemberType]  # tomlkit's dumps return is incompletely typed.
    atomic_write_text(mars_toml, content)
    return True


def run_init_flow(
    *,
    project_root: Path,
    add_sources: list[str],
    link_targets: list[str] | None = None,
    output_format: str = "text",
) -> InitResult | dict[str, Any]:

    from meridian.lib.mars_launch import MARS_NOT_FOUND, resolve_mars_executable
    from meridian.lib.ops.config import ConfigInitInput, config_init_sync

    if link_targets is not None:
        validate_link_targets(link_targets)

    executable = resolve_mars_executable()
    if executable is None:
        sys.stderr.write(f"error: {MARS_NOT_FOUND}\n")
        raise SystemExit(1)

    diagnostics: list[str] = []
    # Before meridian.toml, so a directory Mars refuses (home) is left as it was. A no-op
    # where the project already exists.
    _, init_diagnostics = _run_mars_json(project_root, "init", [], executable=executable)
    diagnostics.extend(init_diagnostics)

    config_result = config_init_sync(ConfigInitInput(project_root=project_root.as_posix()))

    add_result: InitAddResult | None = None
    if add_sources:
        add_result = run_mars_add_json(project_root, add_sources, executable=executable)
        diagnostics.extend(add_result.diagnostics)

    declared_targets = add_result.declared_targets if add_result else []
    targets: list[str] = link_targets if link_targets is not None else declared_targets

    targets_linked: list[str] = []
    for target in targets:
        payload, link_diagnostics = _run_mars_json(
            project_root, "link", [target], executable=executable
        )
        diagnostics.extend(link_diagnostics)
        linked = payload.get("target")
        name = linked if isinstance(linked, str) and linked else target
        if name not in targets_linked:
            targets_linked.append(name)

    maybe_scaffold_claude_native_agents(project_root, targets_linked)

    declared_primary_agent = add_result.declared_primary_agent if add_result else None
    primary_action = maybe_set_primary_agent(project_root, declared_primary_agent)
    # Every link is a whole sync, so each one repeats the project's standing warnings.
    diagnostics = list(dict.fromkeys(diagnostics))

    content: dict[str, list[str]] = add_result.content if add_result else {}

    result = InitResult(
        project_root=project_root.as_posix(),
        config_created=config_result.created,
        packages_added=add_sources,
        packages_requested=add_sources,
        targets_linked=targets_linked,
        content=content,
        primary_agent=primary_action,
        note=config_result.note,
        diagnostics=diagnostics,
    )

    if output_format == "json":
        return result.model_dump()
    for line in diagnostics:
        print(line, file=sys.stderr)
    return result
