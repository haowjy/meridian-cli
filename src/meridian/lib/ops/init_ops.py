from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any, cast

from pydantic import BaseModel, ConfigDict

from meridian.lib.config.loader import load_config_with_sources
from meridian.lib.core.types import HarnessId
from meridian.lib.core.util import FormatContext
from meridian.lib.ops.default_agent import DefaultAgent, default_agent, package_label
from meridian.lib.ops.mars import PackageAgent, mars_package_agent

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
    that isn't a known harness/target name, treat it as ``path``. A value with a comma is
    always names.
    """
    if path is None and link is not None and len(link) > 1 and "," not in link[-1]:
        last = link[-1]
        if _is_path_like_target(last) or (
            bool(last.strip())
            and not last.startswith(".")
            and last.lower() not in _KNOWN_LINK_NAMES
            and Path(last).is_dir()
        ):
            return last, link[:-1]
    return path, link


class InitPrimaryAgent(DefaultAgent):
    """What plain ``meridian`` starts here, and the packages' choice when a setting beats it."""

    overridden: PackageAgent | None = None

    def describe(self) -> str:
        line = super().describe()
        if self.overridden is None:
            return line
        package = package_label(self.overridden.source)
        if self.overridden.agent == self.agent:
            return f"{line}; also the default of {package}"
        return f"{line}; it beats {self.overridden.agent}, the default of {package}"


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
    primary_agent: InitPrimaryAgent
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
        lines.append(f"  Primary:    {self.primary_agent.describe()}")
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


def _primary_agent(project_root: Path) -> InitPrimaryAgent:
    default = default_agent(load_config_with_sources(project_root), project_root)
    overridden = None
    if default.source not in ("package", "builtin"):
        answer = mars_package_agent(project_root)
        overridden = answer if isinstance(answer, PackageAgent) else None
    return InitPrimaryAgent(**default.model_dump(), overridden=overridden)


def _scaffold_claude_native_agents(project_root: Path) -> None:
    """Ensure ``[settings.native_agents]`` exists in ``mars.toml``, for a linked ``.claude``.

    Leaves an existing ``[settings.native_agents]`` (or ``native-agents``) alone. Rewrites a
    legacy ``[settings.meridian.agent_copy]`` into ``[settings.native_agents]``, keeping its
    ``harnesses`` and dropping the emptied old table. Otherwise writes ``harnesses = ["claude"]``.
    """
    import tomlkit

    mars_toml = project_root / "mars.toml"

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
        return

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

    # Mars warns on every sync while the table has no stated floor.
    settings.setdefault("min_mars_version", "0.50.0")
    settings["native_agents"] = native_agents

    from meridian.lib.platform.atomic import atomic_write_text

    content: str = tomlkit.dumps(doc)  # pyright: ignore[reportUnknownMemberType]  # tomlkit's dumps return is incompletely typed.
    atomic_write_text(mars_toml, content)


def run_init_flow(
    *,
    project_root: Path,
    add_sources: list[str],
    link_targets: list[str],
    output_format: str = "text",
) -> InitResult | dict[str, Any]:

    from meridian.lib.mars_launch import MARS_NOT_FOUND, resolve_mars_executable
    from meridian.lib.ops.config import ConfigInitInput, config_init_sync

    executable = resolve_mars_executable()
    if executable is None:
        sys.stderr.write(f"error: {MARS_NOT_FOUND}\n")
        raise SystemExit(1)

    # First, so a directory (home) or a link name Mars refuses leaves nothing behind.
    init_payload, diagnostics = _run_mars_json(
        project_root,
        "init",
        [f"--link={target}" for target in link_targets],
        executable=executable,
    )
    targets_linked: list[str] = init_payload["links"]

    config_result = config_init_sync(ConfigInitInput(project_root=project_root.as_posix()))
    if ".claude" in targets_linked:
        _scaffold_claude_native_agents(project_root)

    # The sync that writes those native agents, and Meridian's own bundle, which `mars init`
    # can't take.
    _, sync_diagnostics = _run_mars_json(
        project_root, "add" if add_sources else "sync", add_sources, executable=executable
    )
    diagnostics.extend(sync_diagnostics)
    content = _installed_content(project_root, executable=executable) if add_sources else {}

    # Both syncs report the project's standing warnings.
    diagnostics = list(dict.fromkeys(diagnostics))

    result = InitResult(
        project_root=project_root.as_posix(),
        config_created=config_result.created,
        packages_added=add_sources,
        packages_requested=add_sources,
        targets_linked=targets_linked,
        content=content,
        primary_agent=_primary_agent(project_root),
        note=config_result.note,
        diagnostics=diagnostics,
    )

    if output_format == "json":
        return result.model_dump(mode="json")
    for line in diagnostics:
        print(line, file=sys.stderr)
    return result
