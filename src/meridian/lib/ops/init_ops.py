from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any, Literal, Self, cast

from pydantic import BaseModel, ConfigDict

from meridian.lib.config.loader import load_config_with_sources
from meridian.lib.core.util import FormatContext
from meridian.lib.machines.caller import command_for_reader
from meridian.lib.ops.default_agent import DefaultAgent, default_agent, package_label
from meridian.lib.ops.mars import PackageAgent, mars_package_agent


class InitDefaultAgent(DefaultAgent):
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


class InitPrimaryAgent(BaseModel):
    """Deprecated in 0.45, read ``default_agent``: what 0.44's ``init`` did with the agent the
    added packages named, when it still copied that into ``meridian.toml``."""

    model_config = ConfigDict(frozen=True)

    # ``set``: `meridian` starts it because the packages say so (nothing is written now).
    # ``already_set``: a setting names it too. ``differs``: `meridian` starts ``current``.
    action: Literal["none", "set", "already_set", "differs"] = "none"
    agent: str | None = None
    current: str | None = None
    message: str | None = None

    @classmethod
    def of(cls, declared: str | None, default: DefaultAgent, project_root: Path) -> Self:
        if declared is None:
            return cls()
        if default.agent == declared:
            return cls(
                action="set" if default.source == "package" else "already_set", agent=declared
            )
        current = default.agent or ""  # a string, as 0.44 always gave here
        set_default = command_for_reader(
            f"meridian config set primary.agent {declared}", project=project_root
        )
        return cls(
            action="differs",
            agent=declared,
            current=current,
            message=(
                f"Package recommends '{declared}' as primary agent. "
                f"Current primary is {repr(current) if current else 'none'}. "
                f"Run `meridian -a {declared}` to try it, or `{set_default}` "
                "to change your default."
            ),
        )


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
    default_agent: InitDefaultAgent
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
        lines.append(f"  Primary:    {self.default_agent.describe()}")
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


def _init_default_agent(project_root: Path) -> InitDefaultAgent:
    default = default_agent(load_config_with_sources(project_root), project_root)
    overridden = None
    if default.source not in ("package", "builtin"):
        answer = mars_package_agent(project_root)
        overridden = answer if isinstance(answer, PackageAgent) else None
    return InitDefaultAgent(**default.model_dump(), overridden=overridden)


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

    if add_sources:
        # A project's first package also links the harness folders already there.
        add_payload, add_diagnostics = _run_mars_json(
            project_root, "add", add_sources, executable=executable
        )
        diagnostics.extend(add_diagnostics)
        targets_linked = list(dict.fromkeys([*targets_linked, *add_payload["links"]]))
    if ".claude" in targets_linked:
        _scaffold_claude_native_agents(project_root)

    # Writes those native agents, and Meridian's own bundle, which `mars init` can't take.
    sync_payload, sync_diagnostics = _run_mars_json(project_root, "sync", [], executable=executable)
    diagnostics.extend(sync_diagnostics)
    content = _installed_content(project_root, executable=executable) if add_sources else {}

    # Each sync reports the project's standing warnings.
    diagnostics = list(dict.fromkeys(diagnostics))

    default = _init_default_agent(project_root)
    result = InitResult(
        project_root=project_root.as_posix(),
        config_created=config_result.created,
        packages_added=add_sources,
        packages_requested=add_sources,
        targets_linked=targets_linked,
        content=content,
        default_agent=default,
        primary_agent=InitPrimaryAgent.of(
            sync_payload.get("declared_primary_agent"), default, project_root
        ),
        note=config_result.note,
        diagnostics=diagnostics,
    )

    if output_format == "json":
        return result.model_dump(mode="json")
    for line in diagnostics:
        print(line, file=sys.stderr)
    return result
