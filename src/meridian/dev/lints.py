"""Structural rules about the source tree, checked before the tests run.

These rules read sources instead of exercising them: they parse or scan files
under ``src/`` and report where a rule about the tree is broken. They run as the
``lints`` step of the preflight gate (see `preflight.py`) and in
`scripts/preflight.sh extended`.
"""

from __future__ import annotations

import argparse
import ast
import os
import re
import sys
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from functools import cached_property
from pathlib import Path
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from cyclopts import App

from meridian.dev.versions import LOCATIONS, disagreements
from meridian.env_registry import is_registered_env_name
from meridian.lib.state.paths import LaunchPaths

# The `src/` directory holding the `meridian` package.
DEFAULT_SOURCE_ROOT = Path(__file__).resolve().parents[2]

_PACKAGE_PREFIX = "meridian/"
_HARNESS_PREFIX = "meridian/lib/harness/"
_BOOTSTRAP_TRIGGER_CALLS = frozenset(
    {"ensure_bootstrap", "get_launch_ports", "get_process_ports", "get_launch_registry"}
)

# Vendored dependency trees are not ours.
_SKIPPED_PARTS = frozenset({"node_modules", "dist"})
_SCRIPT_SUFFIXES = frozenset({".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx", ".mts", ".cts"})


@dataclass(frozen=True, order=True)
class Violation:
    """One broken rule, with the path relative to the scanned source root."""

    path: str
    line: int
    message: str


@dataclass(frozen=True)
class PythonSource:
    """A Python module under the scanned root, parsed when a rule needs it."""

    path: str
    text: str

    @cached_property
    def tree(self) -> ast.Module:
        return ast.parse(self.text, filename=self.path)

    @cached_property
    def string_constants(self) -> tuple[tuple[ast.Constant, str], ...]:
        """Every string constant and its value: what the value rules read, in one walk."""
        return tuple(
            (node, node.value)
            for node in ast.walk(self.tree)
            if isinstance(node, ast.Constant) and isinstance(node.value, str)
        )

    def mentions(self, *markers: str) -> bool:
        return any(marker in self.text for marker in markers)


@dataclass(frozen=True)
class ScriptSource:
    """A JS/TS source whose `MERIDIAN_*` literals are plain text."""

    path: str
    text: str


@dataclass(frozen=True)
class Sources:
    """Everything the rules read, loaded once per run."""

    python_modules: tuple[PythonSource, ...]
    scripts: tuple[ScriptSource, ...]
    repo_root: Path


Check = Callable[[Sources], list[Violation]]


def read_sources(source_root: Path) -> Sources:
    modules: list[PythonSource] = []
    scripts: list[ScriptSource] = []
    for path in sorted(source_root.rglob("*")):
        if not path.is_file():
            continue
        relative_path = path.relative_to(source_root)
        if _SKIPPED_PARTS.intersection(relative_path.parts):
            continue
        as_posix = relative_path.as_posix()
        if path.suffix == ".py":
            modules.append(PythonSource(as_posix, path.read_text(encoding="utf-8")))
        elif path.suffix in _SCRIPT_SUFFIXES:
            scripts.append(ScriptSource(as_posix, path.read_text(encoding="utf-8")))
    return Sources(tuple(modules), tuple(scripts), source_root.parent)


# Each exception names the narrow function that owns the legitimate raw write.
# Values are required documentation, rather than data used by the check.
RAW_WRITE_ALLOWLIST: dict[tuple[str, str, str], str] = {
    (
        "meridian/lib/telemetry/maintenance.py",
        "_update_marker",
        "write_text",
    ): "Best-effort cooldown marker: only its mtime matters; it is not authoritative state.",
}

# A text pre-filter is sound only for an identifier token (a name, attribute, or
# module-path segment), which the source must spell as-is. It cannot stand in for a
# string constant's value or a dotted name: implicit concatenation, escapes, spaces,
# and line continuations all change the text without changing the AST. Rules over
# values read the cached tree of every module; the markers below are identifiers.
# `dump` covers `json .dump(...)`; the visitor then requires `json.dump`.
_RAW_WRITE_MARKERS = ("write_text", "write_bytes", "dump")
_IDLE_IMPORT_MARKER = "idle"
_EXPORT_LIST_MARKER = "__all__"


@dataclass(frozen=True, order=True)
class RawWrite:
    path: str
    function: str
    call: str
    line: int


class _RawWriteVisitor(ast.NodeVisitor):
    def __init__(self, path: str) -> None:
        self.path = path
        self.function = "<module>"
        self.writes: list[RawWrite] = []

    def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
        self._visit_function(node)

    def visit_AsyncFunctionDef(self, node: ast.AsyncFunctionDef) -> None:
        self._visit_function(node)

    def visit_Call(self, node: ast.Call) -> None:
        call = _raw_write_name(node.func)
        if call is not None:
            self.writes.append(RawWrite(self.path, self.function, call, node.lineno))
        self.generic_visit(node)

    def _visit_function(self, node: ast.FunctionDef | ast.AsyncFunctionDef) -> None:
        previous = self.function
        self.function = node.name
        self.generic_visit(node)
        self.function = previous


def _raw_write_name(function: ast.expr) -> str | None:
    if not isinstance(function, ast.Attribute):
        return None
    if function.attr in {"write_text", "write_bytes"}:
        return function.attr
    if (
        function.attr == "dump"
        and isinstance(function.value, ast.Name)
        and function.value.id == "json"
    ):
        return "json.dump"
    return None


def _raw_writes(module: PythonSource) -> list[RawWrite]:
    visitor = _RawWriteVisitor(module.path)
    visitor.visit(module.tree)
    return visitor.writes


def raw_write_violations(sources: Sources) -> list[Violation]:
    """Reject file replacement that bypasses the atomic write contract."""

    writes = [
        write
        for module in sources.python_modules
        if module.path.startswith(_PACKAGE_PREFIX) and module.mentions(*_RAW_WRITE_MARKERS)
        for write in _raw_writes(module)
    ]
    return [
        Violation(
            write.path,
            write.line,
            f"raw {write.call}() bypasses the atomic write contract: route "
            "authoritative runtime state through its lib/state wrapper, other internal "
            "file replacement through meridian.lib.platform.atomic.atomic_write_text, and "
            "plugin-facing code through meridian.plugin_api.fs.atomic_write_text; add an "
            "allowlist entry only for a non-authoritative write, with a justification.",
        )
        for write in writes
        if (write.path, write.function, write.call) not in RAW_WRITE_ALLOWLIST
    ]


def stale_raw_write_allowlist(sources: Sources) -> list[Violation]:
    """Reject allowlist entries that no longer excuse a raw write."""

    modules = {module.path: module for module in sources.python_modules}
    found: set[tuple[str, str, str]] = set()
    for path in {path for path, _function, _call in RAW_WRITE_ALLOWLIST}:
        module = modules.get(path)
        if module is None:
            continue
        found.update((write.path, write.function, write.call) for write in _raw_writes(module))
    return [
        Violation(path, 0, f"stale raw-write allowlist entry {function}.{call}: delete it")
        for path, function, call in sorted(RAW_WRITE_ALLOWLIST.keys() - found)
    ]


_ENV_NAME = re.compile(r"_?MERIDIAN_[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)*")
_SCRIPT_ENV_STRING = re.compile(r"""["'](_?MERIDIAN_[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)*)["']""")
_SCRIPT_ENV_DOT_ACCESS = re.compile(
    r"""process\s*\.\s*env\s*\.\s*(_?MERIDIAN_[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)*)\b"""
)


def _is_all_assignment(node: ast.AST) -> bool:
    if not isinstance(node, (ast.Assign, ast.AnnAssign)):
        return False
    targets = node.targets if isinstance(node, ast.Assign) else [node.target]
    return any(isinstance(target, ast.Name) and target.id == "__all__" for target in targets)


def _python_env_literals(module: PythonSource) -> list[tuple[str, int]]:
    tree = module.tree
    # `__all__` re-exports a name the defining module already registers.
    exported: set[int] = (
        {
            id(child)
            for node in ast.walk(tree)
            if _is_all_assignment(node)
            for child in ast.walk(node)
            if isinstance(child, ast.Constant)
        }
        if module.mentions(_EXPORT_LIST_MARKER)
        else set()
    )
    return [
        (value, node.lineno)
        for node, value in module.string_constants
        if id(node) not in exported and _ENV_NAME.fullmatch(value)
    ]


def _script_env_literals(text: str) -> list[tuple[str, int]]:
    matches = [*_SCRIPT_ENV_STRING.finditer(text), *_SCRIPT_ENV_DOT_ACCESS.finditer(text)]
    return [(match.group(1), text.count("\n", 0, match.start()) + 1) for match in matches]


def unregistered_env_violations(sources: Sources) -> list[Violation]:
    """Reject `MERIDIAN_*` literals the env registry does not own."""

    literals = [
        (module.path, name, line)
        for module in sources.python_modules
        for name, line in _python_env_literals(module)
    ] + [
        (script.path, name, line)
        for script in sources.scripts
        for name, line in _script_env_literals(script.text)
    ]
    return [
        Violation(
            path,
            line,
            f"{name} is not registered in meridian.env_registry: register the name there "
            "before using it.",
        )
        for path, name, line in literals
        if not is_registered_env_name(name)
    ]


def _imports_idle_policy(node: ast.Import | ast.ImportFrom) -> bool:
    if isinstance(node, ast.Import):
        return any(
            alias.name == "meridian.lib.idle" or alias.name.startswith("meridian.lib.idle.")
            for alias in node.names
        )
    if node.module is None:
        return False
    return (
        node.module == "meridian.lib.idle"
        or node.module.startswith("meridian.lib.idle.")
        or (node.level == 2 and node.module == "idle")
        or (node.level == 2 and node.module.startswith("idle."))
        or (node.module == "meridian.lib" and any(alias.name == "idle" for alias in node.names))
    )


def harness_idle_import_violations(sources: Sources) -> list[Violation]:
    """Reject harness adapters that import idle policy."""

    violations: list[Violation] = []
    for module in sources.python_modules:
        if not module.path.startswith(_HARNESS_PREFIX):
            continue
        if not module.mentions(_IDLE_IMPORT_MARKER):
            continue
        for node in ast.walk(module.tree):
            if isinstance(node, (ast.Import, ast.ImportFrom)) and _imports_idle_policy(node):
                violations.append(
                    Violation(
                        module.path,
                        node.lineno,
                        "harness code may not import meridian.lib.idle: idle policy belongs "
                        "to the launcher that owns the harness process.",
                    )
                )
    return violations


def _imported_modules(module: PythonSource) -> list[tuple[int, list[str]]]:
    """Each import statement's line and the modules it names, at any scope.

    Relative imports are made absolute, and ``from a import b`` names both ``a`` and ``a.b``
    (``b`` may be a submodule).
    """

    package = module.path.removesuffix(".py").split("/")[:-1]
    imports: list[tuple[int, list[str]]] = []
    for node in ast.walk(module.tree):
        if isinstance(node, ast.Import):
            imports.append((node.lineno, [alias.name for alias in node.names]))
        elif isinstance(node, ast.ImportFrom):
            base = package[: len(package) - node.level + 1] if node.level else []
            name = ".".join([*base, *([node.module] if node.module else [])])
            imports.append((node.lineno, [name, *(f"{name}.{a.name}" for a in node.names)]))
    return imports


def _within(name: str, package: str) -> bool:
    return name == package or name.startswith(f"{package}.")


def _import_violations(
    sources: Sources, prefix: str, offends: Callable[[str], bool], message: str
) -> list[Violation]:
    violations: list[Violation] = []
    for module in sources.python_modules:
        if not module.path.startswith(prefix):
            continue
        for line, names in _imported_modules(module):
            offending = next((name for name in names if offends(name)), None)
            if offending is not None:
                violations.append(Violation(module.path, line, message.format(offending)))
    return violations


# ``core`` is the bottom layer: everything above may import it, so it imports nothing above.
_CORE_ALLOWED = ("meridian.lib.core", "meridian.lib.platform", "meridian.lib.utils")


def _core_may_not_import(name: str) -> bool:
    return (
        _within(name, "meridian")
        and name not in ("meridian", "meridian.lib")
        and not any(_within(name, allowed) for allowed in _CORE_ALLOWED)
    )


def core_layer_violations(sources: Sources) -> list[Violation]:
    """Reject imports in ``lib/core/`` of any Meridian package but core, platform and utils."""

    return _import_violations(
        sources,
        "meridian/lib/core/",
        _core_may_not_import,
        "lib/core may import only meridian.lib.core, .platform and .utils, not {}: move the "
        "code to the package whose job it is, or the type it needs down into core.",
    )


def state_spawn_import_violations(sources: Sources) -> list[Violation]:
    """Reject ``lib/state/`` importing ``lib/spawn/``, which is built on it, or ``lib/bootstrap/``,
    which builds the spawn service."""

    return _import_violations(
        sources,
        "meridian/lib/state/",
        lambda name: _within(name, "meridian.lib.spawn") or _within(name, "meridian.lib.bootstrap"),
        "lib/state may not import {}, even lazily: spawn lifecycle (and bootstrap, which builds "
        "it) builds on state. Move the caller into lib/spawn or take the behavior as an argument.",
    )


# Outside `lib/harness/`, a harness is reached through the adapter contract, the registry
# and `command_ports`: a module named for one harness, the adapters' shared defaults, or the legacy
# store layouts is the harness's own. Each exception names who retires it.
_HARNESS_PACKAGE = "meridian.lib.harness"
_HARNESS_NAMED_SEGMENT = re.compile(r"(?:^|_)(?:claude|codex|opencode|pi|cursor|agy)(?:_|$)")
_HARNESS_INTERNAL_SEGMENTS = frozenset({"adapter_base", "legacy_native_stores"})
HARNESS_IMPORT_ALLOWLIST: dict[tuple[str, str], str] = {
    ("meridian/lib/ops/session_repair_facts.py", "meridian.lib.harness.legacy_native_stores"): (
        "Explicit session repair owns this evidence; retire when candidate discovery moves "
        "behind the harness adapter."
    ),
    ("meridian/lib/ops/session_repair.py", "meridian.lib.harness.legacy_native_stores"): (
        "Explicit session repair owns candidate listing without --native; retire when "
        "candidate discovery moves behind the harness adapter."
    ),
}


def _harness_owned(name: str) -> bool:
    if not name.startswith(_HARNESS_PACKAGE + "."):
        return False
    return any(
        segment in _HARNESS_INTERNAL_SEGMENTS or _HARNESS_NAMED_SEGMENT.search(segment)
        for segment in name.removeprefix(_HARNESS_PACKAGE + ".").split(".")
    )


def _harness_owned_imports(sources: Sources) -> list[tuple[str, int, str]]:
    found: list[tuple[str, int, str]] = []
    for module in sources.python_modules:
        # `harness`, not the dotted package: a relative import never spells the package.
        if module.path.startswith(_HARNESS_PREFIX) or not module.mentions("harness"):
            continue
        for line, names in _imported_modules(module):
            # ``from a import b`` names ``a`` and ``a.b``; the shortest owned name is the module.
            owned = next((name for name in names if _harness_owned(name)), None)
            if owned is not None:
                found.append((module.path, line, owned))
    return found


def harness_specific_import_violations(sources: Sources) -> list[Violation]:
    """Reject importing a harness's own module from outside `lib/harness/`."""

    return [
        Violation(
            path,
            line,
            f"{name} is internal to lib/harness/: reach a harness through the adapter "
            "contract (harness/adapter.py) and the registry, or list the import in "
            "HARNESS_IMPORT_ALLOWLIST with who retires it.",
        )
        for path, line, name in _harness_owned_imports(sources)
        if (path, name) not in HARNESS_IMPORT_ALLOWLIST
    ]


def stale_harness_import_allowlist(sources: Sources) -> list[Violation]:
    """Reject allowlist entries that no longer excuse an import."""

    used = {(path, name) for path, _line, name in _harness_owned_imports(sources)}
    return [
        Violation(path, 0, f"stale harness-import allowlist entry {name}: delete it")
        for path, name in sorted(HARNESS_IMPORT_ALLOWLIST.keys() - used)
    ]


def _call_name(function: ast.expr) -> str | None:
    if isinstance(function, ast.Name):
        return function.id
    if isinstance(function, ast.Attribute):
        return function.attr
    return None


class _ImportTimeLookupVisitor(ast.NodeVisitor):
    """Calls that run when a module body runs: function bodies are skipped."""

    def __init__(self) -> None:
        self.lines: list[int] = []

    def _visit_def(self, node: ast.FunctionDef | ast.AsyncFunctionDef | ast.Lambda) -> None:
        # Decorators and defaults run at definition; the body does not.
        for expr in (
            *getattr(node, "decorator_list", ()),
            *node.args.defaults,
            *(d for d in node.args.kw_defaults if d is not None),
        ):
            self.visit(expr)

    visit_FunctionDef = _visit_def
    visit_AsyncFunctionDef = _visit_def
    visit_Lambda = _visit_def

    def visit_Call(self, node: ast.Call) -> None:
        if _call_name(node.func) in _BOOTSTRAP_TRIGGER_CALLS:
            self.lines.append(node.lineno)
        self.generic_visit(node)


def import_time_bootstrap_violations(sources: Sources) -> list[Violation]:
    """Reject module-level calls that trigger the harness bootstrap.

    A module body that runs one while another thread holds the bootstrap lock waits
    on that thread, and the bootstrap waits on the import lock this module holds:
    a hang no deadlock detector reports.
    """

    message = (
        "module-level call triggers the harness bootstrap; call it inside a function "
        "so importing this module cannot wait on the bootstrap lock."
    )
    violations: list[Violation] = []
    for module in sources.python_modules:
        if not module.mentions(*_BOOTSTRAP_TRIGGER_CALLS):
            continue
        visitor = _ImportTimeLookupVisitor()
        visitor.visit(module.tree)
        violations.extend(Violation(module.path, line, message) for line in visitor.lines)
    return violations


# Per-launch files are named, and launches constructed, only in `paths.py`: the
# spawn directory layout has one owner. A path built from a name held in a variable
# (`d / name`) is invisible to a literal check; the construction rule is what keeps a
# spawn directory from being wrapped as a launch. A file name `LaunchPaths` lacks is
# invisible too: add the property first.
_LAUNCH_PATHS_OWNERS = frozenset(
    {
        "meridian/lib/state/paths.py",
        "meridian/pi_runtime/extensions/shared/pi_state_paths.ts",
    }
)
_RESERVE_OWNER = "meridian/lib/state/spawn_store.py"
_PREVIEW_CALLERS = frozenset(
    {"meridian/lib/ops/spawn/prepare.py", "meridian/lib/launch/__init__.py"}
)
# This module reads `LaunchPaths` to learn the names and spells the retired identifier.
_LAUNCH_RULES_SELF = "meridian/dev/lints.py"
_PATHS_MODULE = "meridian.lib.state.paths"
_RETIRED_IDENTIFIER = "resolve_spawn_log_dir"
# `paths` is the last segment of `_PATHS_MODULE`, however the import is spelled.
_LAUNCH_STRUCTURE_MARKERS = ("LaunchPaths", "replace", "paths")
_SCRIPT_QUOTED = re.compile(r"""(["'`])([^"'`\n]*)\1""")


def per_launch_names() -> frozenset[str]:
    """Every file name `LaunchPaths` produces.

    The retired `history.jsonl` is not gated: Claude's own config dir has a file of the
    same name that `claude_sessions` reads.
    """
    probe = LaunchPaths.preview(Path("/probe"))
    return frozenset(
        value.name
        for attr in dir(LaunchPaths)
        if isinstance(getattr(LaunchPaths, attr), property)
        and isinstance(value := getattr(probe, attr), Path)
        and attr != "dir"
    )


def _is_per_launch_literal(value: str, names: frozenset[str]) -> bool:
    return (
        value in names
        or value.endswith(".signal")
        or any(value.endswith(f"/{name}") for name in names)
    )


def _is_launch_paths(node: ast.expr) -> bool:
    return (isinstance(node, ast.Name) and node.id == "LaunchPaths") or (
        isinstance(node, ast.Attribute) and node.attr == "LaunchPaths"
    )


def _is_launch_name(node: ast.expr) -> bool:
    return isinstance(node, ast.Name) and (
        node.id in {"launch", "launch_paths"} or node.id.endswith("_launch")
    )


def _launch_structure(module: PythonSource) -> list[tuple[int, str]]:
    """Constructions, aliases, copies, restricted calls, and private-name imports."""
    found: list[tuple[int, str]] = []
    for node in ast.walk(module.tree):
        if isinstance(node, ast.Call):
            target = node.func
            if _is_launch_paths(target):
                found.append(
                    (node.lineno, "LaunchPaths(...) is constructed in state/paths.py only")
                )
            is_replace = (isinstance(target, ast.Name) and target.id == "replace") or (
                isinstance(target, ast.Attribute) and target.attr == "replace"
            )
            if is_replace and node.args and _is_launch_name(node.args[0]):
                found.append((node.lineno, "a launch is copied; only its publisher assigns n"))
            if isinstance(target, ast.Attribute) and _is_launch_paths(target.value):
                if target.attr == "reserved" and module.path != _RESERVE_OWNER:
                    found.append(
                        (node.lineno, "LaunchPaths.reserved(...) is spawn_store's: it assigns n")
                    )
                if target.attr == "preview" and module.path not in _PREVIEW_CALLERS:
                    found.append(
                        (node.lineno, "LaunchPaths.preview() is for the dry-run entry points only")
                    )
        elif isinstance(node, ast.Assign) and _is_launch_paths(node.value):
            found.append(
                (node.lineno, "LaunchPaths is aliased; construct nothing outside state/paths.py")
            )
        elif isinstance(node, ast.ImportFrom) and node.module == _PATHS_MODULE:
            found.extend(
                (node.lineno, f"{alias.name} is private to paths.py; use LAUNCH_FILE_NAMES")
                for alias in node.names
                if alias.name.startswith("_")
            )
    return found


def _python_string_literals(module: PythonSource) -> list[tuple[int, str]]:
    return [(node.lineno, value) for node, value in module.string_constants]


def _script_string_literals(script: ScriptSource) -> list[tuple[int, str]]:
    return [
        (number, match.group(2))
        for number, line in enumerate(script.text.splitlines(), start=1)
        for match in _SCRIPT_QUOTED.finditer(line)
    ]


def launch_path_violations(sources: Sources) -> list[Violation]:
    """Reject per-launch file names and `LaunchPaths` construction outside their owner."""

    names = per_launch_names()
    found: list[Violation] = []

    def literal(path: str, line: int, value: str) -> Violation:
        return Violation(
            path, line, f"{value!r} is a per-launch file; reach it through LaunchPaths"
        )

    for module in sources.python_modules:
        if module.path in _LAUNCH_PATHS_OWNERS or module.path == _LAUNCH_RULES_SELF:
            continue
        if module.mentions(_RETIRED_IDENTIFIER):
            found.append(
                Violation(module.path, 0, f"{_RETIRED_IDENTIFIER} is gone; use LaunchPaths")
            )
        found.extend(
            literal(module.path, line, value)
            for line, value in _python_string_literals(module)
            if _is_per_launch_literal(value, names)
        )
        if module.mentions(*_LAUNCH_STRUCTURE_MARKERS):
            found.extend(
                Violation(module.path, line, message) for line, message in _launch_structure(module)
            )
    for script in sources.scripts:
        if script.path in _LAUNCH_PATHS_OWNERS or script.path.endswith((".test.ts", ".d.ts")):
            continue
        if _RETIRED_IDENTIFIER in script.text:
            found.append(
                Violation(script.path, 0, f"{_RETIRED_IDENTIFIER} is gone; use LaunchPaths")
            )
        found.extend(
            literal(script.path, line, value)
            for line, value in _script_string_literals(script)
            if _is_per_launch_literal(value, names)
        )
    return found


# Product code re-launches this package through `module_argv`, which adds `-P`.
# `meridian.dev` builds its own argv and is exempt (lib/platform/AGENTS.md).
_SYS_EXECUTABLE_OWNERS = frozenset(
    {
        "meridian/lib/platform/python_module.py",
        "meridian/lib/harness/claude.py",  # hands the interpreter to a stdlib hook script
        "meridian/lib/harness/projections/tool_extension_policy.py",  # runs the stdlib evaluator
        "meridian/lib/launch/cli_shim.py",  # compares PATH's `meridian` to this build's
    }
)
_DEV_PREFIX = "meridian/dev/"


def sys_executable_violations(sources: Sources) -> list[Violation]:
    """Reject `sys.executable` outside the modules that may name the interpreter."""

    return [
        Violation(
            module.path,
            node.lineno,
            "sys.executable outside its owners: build a re-launch argv with "
            "meridian.lib.platform.python_module.module_argv, or add the module to "
            "_SYS_EXECUTABLE_OWNERS with a reason.",
        )
        for module in sources.python_modules
        if module.path not in _SYS_EXECUTABLE_OWNERS
        and not module.path.startswith(_DEV_PREFIX)
        and module.mentions("executable")
        for node in ast.walk(module.tree)
        if isinstance(node, ast.Attribute)
        and node.attr == "executable"
        and isinstance(node.value, ast.Name)
        and node.value.id == "sys"
    ]


_CHAT_LOCK_OWNER = "meridian/lib/state/session_store.py"


def chat_lock_path_violations(sources: Sources) -> list[Violation]:
    """Reject a chat's lock path built outside the session store.

    A second taker makes its own attempt on the lock, and one that doesn't wait reports a
    chat as running while stale-lock repair holds its dead session's lock for a moment.
    """

    return [
        Violation(
            module.path,
            node.lineno,
            "a chat's lock file named outside the session store: take it with "
            "session_store.chat_lock.",
        )
        for module in sources.python_modules
        if module.path != _CHAT_LOCK_OWNER
        and not module.path.startswith(_DEV_PREFIX)
        and module.mentions("sessions_dir")
        for node, value in module.string_constants
        if value == ".lock"
    ]


# `ResolvedContext` recomputes context paths from config and state on every call; the
# variables are its output for child processes, so reading one elsewhere returns a stale
# launch copy. A name found in this tree outside these modules and functions ("*" is the
# whole module) is either a read of that copy or a new place that must be listed here.
_CONTEXT_ENV_NAME = re.compile(r"MERIDIAN_(?:CONTEXT|ACTIVE_WORK)_[A-Z0-9_]+")
CONTEXT_ENV_ALLOWLIST: dict[tuple[str, str], str] = {
    ("meridian/env_registry.py", "*"): "Declares the variables.",
    (
        "meridian/lib/context/resolved.py",
        "*",
    ): "The resolver: reads launch input, writes child env.",
    ("meridian/lib/launch/constants.py", "*"): "Names the variables a child env keeps or drops.",
    ("meridian/lib/launch/context.py", "*"): "Composes the child env.",
    ("meridian/lib/launch/spawn_guidance.py", "*"): "Names the variables in the agent prompt.",
    ("meridian/lib/notify/label.py", "build_session_label"): (
        "Launch-environment fallback when no state can be read."
    ),
    ("meridian/lib/launch/env.py", "_normalize_meridian_env"): "Shapes the child env.",
    ("meridian/lib/ops/context.py", "render_context_lines"): "Names the variable for display.",
    ("meridian/lib/ops/spawn/execute_init.py", "_params_payload"): (
        "Reads the child env the resolver just built, not os.environ."
    ),
}


class _ContextEnvVisitor(ast.NodeVisitor):
    def __init__(self) -> None:
        self.function = "<module>"
        self.hits: list[tuple[str, int]] = []

    def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
        self._visit_function(node)

    def visit_AsyncFunctionDef(self, node: ast.AsyncFunctionDef) -> None:
        self._visit_function(node)

    def visit_Call(self, node: ast.Call) -> None:
        if _call_name(node.func) == "context_env_key":
            self.hits.append((self.function, node.lineno))
        self.generic_visit(node)

    def visit_Constant(self, node: ast.Constant) -> None:
        if isinstance(node.value, str) and _CONTEXT_ENV_NAME.fullmatch(node.value):
            self.hits.append((self.function, node.lineno))

    def _visit_function(self, node: ast.FunctionDef | ast.AsyncFunctionDef) -> None:
        previous = self.function
        self.function = node.name
        self.generic_visit(node)
        self.function = previous


def _context_env_hits(module: PythonSource) -> list[tuple[str, int]]:
    visitor = _ContextEnvVisitor()
    visitor.visit(module.tree)
    return visitor.hits


def _context_env_allowed(path: str, function: str) -> bool:
    return (path, "*") in CONTEXT_ENV_ALLOWLIST or (path, function) in CONTEXT_ENV_ALLOWLIST


def context_env_read_violations(sources: Sources) -> list[Violation]:
    """Reject naming a context env variable outside `CONTEXT_ENV_ALLOWLIST`."""

    return [
        Violation(
            module.path,
            line,
            "context env vars are a launch-time copy: resolve through ResolvedContext "
            "or context_dir_sync, never read them here; list a module or function in "
            "CONTEXT_ENV_ALLOWLIST only if it writes or documents the variable.",
        )
        for module in sources.python_modules
        if not module.path.startswith(_DEV_PREFIX)
        for function, line in _context_env_hits(module)
        if not _context_env_allowed(module.path, function)
    ]


def stale_context_env_allowlist(sources: Sources) -> list[Violation]:
    """Reject allowlist entries that no longer excuse a context variable name."""

    used = {
        (module.path, function)
        for module in sources.python_modules
        for function, _line in _context_env_hits(module)
    } | {(module.path, "*") for module in sources.python_modules if _context_env_hits(module)}
    return [
        Violation(path, 0, f"stale context-env allowlist entry {function}: delete it")
        for path, function in sorted(CONTEXT_ENV_ALLOWLIST.keys() - used)
    ]


# The caller's spawn ID means something only together with its runtime root, so the
# process environment is read for it in one place that returns the pair.
_CALLER_ENV_OWNER = "meridian/lib/state/caller.py"
_CALLER_ENV_NAME = "MERIDIAN_SPAWN_ID"


def _caller_env_read_line(node: ast.AST) -> int | None:
    """The line of ``os.environ.get("MERIDIAN_SPAWN_ID")``, ``os.environ[...]`` or
    ``os.getenv(...)``, when ``node`` is one."""

    if isinstance(node, ast.Call) and node.args:
        first, function = node.args[0], node.func
        reads = isinstance(function, ast.Attribute) and (
            function.attr == "getenv"
            or (function.attr in {"get", "pop"} and _is_os_environ(function.value))
        )
        if reads and isinstance(first, ast.Constant) and first.value == _CALLER_ENV_NAME:
            return node.lineno
    if (
        isinstance(node, ast.Subscript)
        and _is_os_environ(node.value)
        and isinstance(node.slice, ast.Constant)
        and node.slice.value == _CALLER_ENV_NAME
    ):
        return node.lineno
    return None


def _is_os_environ(node: ast.expr) -> bool:
    return (
        isinstance(node, ast.Attribute)
        and node.attr == "environ"
        and isinstance(node.value, ast.Name)
        and node.value.id == "os"
    )


def caller_env_read_violations(sources: Sources) -> list[Violation]:
    """Reject reading the caller's spawn ID from ``os.environ`` outside ``lib/state/caller.py``."""

    return [
        Violation(
            module.path,
            line,
            "the caller's spawn ID is read through meridian.lib.state.caller "
            "(caller_identity, caller_in, caller_spawn_id): an ID without its runtime root "
            "names a different session in another project.",
        )
        for module in sources.python_modules
        if module.path != _CALLER_ENV_OWNER and module.mentions("environ", "getenv")
        for line in (_caller_env_read_line(node) for node in ast.walk(module.tree))
        if line is not None
    ]


def version_location_violations(sources: Sources) -> list[Violation]:
    """Reject a release version that differs between the places `versions.LOCATIONS` lists."""

    # A `--source-root` without the repo around it has no version files to compare.
    if not all((sources.repo_root / location.path).is_file() for location in LOCATIONS):
        return []
    # Paths sit outside `src/`; `..` keeps `_display` pointing at the file.
    return [
        Violation(f"../{path}", 0, message) for path, message in disagreements(sources.repo_root)
    ]


# A harness starts these paths before every agy tool call or statusline repaint.
# A module-level dependency like pydantic adds its import cost to each invocation.
_FAST_PATH_ROOTS = (
    "meridian/cli/entrypoint.py",
    "meridian/lib/mars_launch.py",
    "meridian/lib/statusline/render.py",
)


def _module_level_imports(tree: ast.Module) -> list[ast.Import | ast.ImportFrom]:
    """Imports that run when the module loads: not in a function, not under TYPE_CHECKING."""

    found: list[ast.Import | ast.ImportFrom] = []
    pending: list[ast.stmt] = list(tree.body)
    while pending:
        node = pending.pop()
        if isinstance(node, ast.Import | ast.ImportFrom):
            found.append(node)
        elif isinstance(node, ast.If):
            test = node.test
            name = test.id if isinstance(test, ast.Name) else getattr(test, "attr", None)
            if name != "TYPE_CHECKING":
                pending.extend(node.body)
            pending.extend(node.orelse)
        elif isinstance(node, ast.Try):
            pending.extend([*node.body, *node.orelse, *node.finalbody])
            for handler in node.handlers:
                pending.extend(handler.body)
        elif isinstance(node, ast.With):
            pending.extend(node.body)
    return found


def _module_path(dotted: str, paths: frozenset[str]) -> str | None:
    base = dotted.replace(".", "/")
    return next((p for p in (f"{base}.py", f"{base}/__init__.py") if p in paths), None)


def _package_dotted(path: str) -> str:
    parts = path.removesuffix(".py").split("/")
    return ".".join(parts[:-1] if parts[-1] == "__init__" else parts)


def fast_path_import_violations(sources: Sources) -> list[Violation]:
    """Reject a non-stdlib import reachable at load time from a per-event CLI fast path."""

    modules = {module.path: module for module in sources.python_modules}
    paths = frozenset(modules)
    roots = [root for root in _FAST_PATH_ROOTS if root in paths]
    stdlib = sys.stdlib_module_names
    violations: dict[tuple[str, str], Violation] = {}
    importer: dict[str, str | None] = dict.fromkeys(roots)
    pending = roots.copy()
    seen: set[str] = set()

    def reach(found: str, by: str) -> None:
        importer.setdefault(found, by)
        pending.append(found)

    def chain(path: str) -> str:
        links = [path]
        while (up := importer[links[-1]]) is not None:
            links.append(up)
        return " <- ".join(links)

    while pending:
        path = pending.pop()
        if path in seen:
            continue
        seen.add(path)
        dotted = _package_dotted(path)
        # Importing a module first imports every package above it.
        parents = dotted.split(".")
        for depth in range(1, len(parents)):
            parent = _module_path(".".join(parents[:depth]), paths)
            if parent is not None:
                reach(parent, path)
        package = dotted if path.endswith("__init__.py") else dotted.rpartition(".")[0]
        for node in _module_level_imports(modules[path].tree):
            if isinstance(node, ast.Import):
                targets = [alias.name for alias in node.names]
            elif node.level:
                anchor = package.rsplit(".", node.level - 1)[0] if node.level > 1 else package
                base = f"{anchor}.{node.module}" if node.module else anchor
                targets = [base, *(f"{base}.{alias.name}" for alias in node.names)]
            else:
                base = node.module or ""
                targets = [base, *(f"{base}.{alias.name}" for alias in node.names)]
            for target in targets:
                top = target.partition(".")[0]
                if top == "meridian":
                    found = _module_path(target, paths)
                    if found is not None:
                        reach(found, path)
                elif top not in stdlib and top != "__future__":
                    violations.setdefault(
                        (path, top),
                        Violation(
                            path,
                            node.lineno,
                            f"`{top}` loads on a per-event CLI fast path ({chain(path)}): "
                            "keep its imports stdlib-only.",
                        ),
                    )
    return list(violations.values())


def machine_label_violations(sources: Sources) -> list[Violation]:
    """Reader-facing machine names come from the caller-aware label."""

    description_args = {
        "meridian/cli/startup/catalog.py": {
            "_descriptor": (5, "summary"),
            "CommandDescriptor": (None, "summary"),
            **dict.fromkeys(
                (
                    "_read_rootless",
                    "_write_rootless",
                    "_read_project",
                    "_write_project",
                    "_author_project",
                    "_read_runtime",
                    "_write_runtime",
                ),
                (1, "summary"),
            ),
        },
        "meridian/env_registry.py": {
            "EnvVar": (3, "purpose"),
            **dict.fromkeys(
                (
                    "_public_config",
                    "_public_handle",
                    "_internal_handle",
                    "_hook_payload",
                ),
                (1, "purpose"),
            ),
        },
    }

    violations: list[Violation] = []
    for source in sources.python_modules:
        allowed: set[ast.AST] = set()
        for node in ast.walk(source.tree):
            if (
                source.path == "meridian/lib/machines/caller.py"
                and isinstance(node, ast.FunctionDef)
                and node.name == "machine_label"
            ):
                allowed.update(ast.walk(node))
            if isinstance(node, ast.Call) and isinstance(node.func, ast.Name):
                # These arguments are help text, not reader-facing output labels.
                description = description_args.get(source.path, {}).get(node.func.id)
                if description is not None:
                    index, keyword = description
                    if index is not None and len(node.args) > index:
                        allowed.update(ast.walk(node.args[index]))
                    for argument in node.keywords:
                        if argument.arg == keyword:
                            allowed.update(ast.walk(argument.value))
            if isinstance(node, (ast.Module, ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                for index, statement in enumerate(node.body):
                    if (
                        isinstance(statement, ast.Expr)
                        and isinstance(statement.value, ast.Constant)
                        and (
                            index == 0
                            or isinstance(node.body[index - 1], (ast.Assign, ast.AnnAssign))
                        )
                    ):
                        allowed.add(statement.value)
            if isinstance(node, ast.keyword) and node.arg == "help":
                allowed.update(ast.walk(node.value))
            if isinstance(node, (ast.Assign, ast.AnnAssign)):
                targets = node.targets if isinstance(node, ast.Assign) else [node.target]
                if any(
                    isinstance(target, ast.Name) and target.id.endswith("_HELP")
                    for target in targets
                ):
                    allowed.update(ast.walk(node))
        for node, value in source.string_constants:
            if re.search(r"this\s+machine", value, re.IGNORECASE) and node not in allowed:
                violations.append(
                    Violation(
                        source.path,
                        node.lineno,
                        "Use machine_label() instead of a literal local-machine label.",
                    )
                )
    return violations


def command_marker_violations(sources: Sources) -> list[Violation]:
    """Keep parameter markers textual and command policies complete in both directions."""
    if not any(module.path == "meridian/cli/dispatch.py" for module in sources.python_modules):
        return []
    from types import UnionType
    from typing import Annotated, Union, get_args, get_origin, get_type_hints

    from meridian.cli.app_tree import app
    from meridian.cli.dispatch import register_all_commands
    from meridian.cli.machine_forward import parameter_markers, unwrapped_command
    from meridian.cli.params import Carried
    from meridian.cli.startup.catalog import COMMAND_CATALOG

    register_all_commands()
    found: set[tuple[str, ...]] = set()
    violations: list[Violation] = []

    def textual(hint: object) -> bool:
        origin = get_origin(hint)
        if origin is Annotated:
            return textual(get_args(hint)[0])
        if origin is Union or origin is UnionType:
            return all(textual(arg) for arg in get_args(hint) if arg is not type(None))
        return hint is str or (origin is tuple and get_args(hint) == (str, Ellipsis))

    def walk(node: App, path: tuple[str, ...]) -> None:
        found.add(path)
        if node.default_command is not None:
            for name, hint in get_type_hints(
                unwrapped_command(node.default_command), include_extras=True
            ).items():
                if parameter_markers(hint) and not textual(hint):
                    violations.append(
                        Violation(
                            "meridian/cli/params.py",
                            0,
                            f"{' '.join(path) or '(root)'}: marker on non-text parameter {name}",
                        )
                    )
                for marker in parameter_markers(hint):
                    if isinstance(marker, Carried) and name != marker.parameter:
                        violations.append(
                            Violation(
                                "meridian/cli/params.py",
                                0,
                                f"{' '.join(path) or '(root)'}: Carried parameter {name} "
                                "does not match a carried-text reader",
                            )
                        )
        for name in node:
            if not name.startswith("-"):
                walk(node[name], (*path, name))

    walk(app, ())
    catalog = {
        descriptor.command_path
        for descriptor in COMMAND_CATALOG.all_descriptors()
        # Mars owns the passthrough subtree, so it has no Cyclopts handlers.
        if descriptor.command_path[:1] != ("mars",) or len(descriptor.command_path) == 1
    }
    for path in sorted(found - catalog):
        violations.append(
            Violation(
                "meridian/cli/startup/catalog.py",
                0,
                f"command has no catalog descriptor: {' '.join(path) or '(root)'}",
            )
        )
    for path in sorted(catalog - found):
        violations.append(
            Violation(
                "meridian/cli/startup/catalog.py",
                0,
                f"catalog descriptor has no command: {' '.join(path) or '(root)'}",
            )
        )
    return violations


_HEADING_LINE = re.compile(r"^#{1,6} +(.+?) *$")


def _doc_headings(path: Path) -> set[str]:
    """Heading texts of a Markdown page, as written, skipping fenced code."""

    headings: set[str] = set()
    fenced = False
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.lstrip().startswith(("```", "~~~")):
            fenced = not fenced
        elif not fenced and (match := _HEADING_LINE.match(line)):
            headings.add(match.group(1))
    return headings


def _doc_pointers(module: PythonSource) -> list[tuple[int, str, str | None]]:
    """Every (line, page, section) a module hands to `doc_ref` or lists in the `-h` page map."""

    pointers: list[tuple[int, str, str | None]] = []
    for node in ast.walk(module.tree):
        if isinstance(node, ast.Call) and _call_name(node.func) == "doc_ref":
            literals = [
                arg.value if isinstance(arg, ast.Constant) and isinstance(arg.value, str) else None
                for arg in node.args
            ]
            if literals and literals[0] is not None and len(literals) == len(node.args):
                section = literals[1] if len(literals) > 1 else None
                pointers.append((node.lineno, literals[0], section))
        elif isinstance(node, ast.Assign | ast.AnnAssign):
            targets = node.targets if isinstance(node, ast.Assign) else [node.target]
            names = {t.id for t in targets if isinstance(t, ast.Name)}
            if node.value is None or not names & {"COMMAND_PAGES", "TOPICS"}:
                continue
            value: dict[object, tuple[str, ...]] | tuple[tuple[str, ...], ...] = ast.literal_eval(
                node.value
            )
            rows = list(value.values()) if isinstance(value, dict) else [row[1:] for row in value]
            pointers.extend((node.lineno, row[0], row[1] if len(row) > 1 else None) for row in rows)
    return pointers


def doc_pointer_violations(sources: Sources) -> list[Violation]:
    """Each page and heading a help footer or warning names exists under `docs/`."""

    docs = sources.repo_root / "docs"
    if not docs.is_dir():
        return []
    violations: list[Violation] = []
    for module in sources.python_modules:
        if not module.mentions("doc_ref", "COMMAND_PAGES", "TOPICS"):
            continue
        for line, page, section in _doc_pointers(module):
            page_path = docs / page
            if not page_path.is_file():
                violations.append(Violation(module.path, line, f"docs/{page} does not exist"))
            elif section is not None and section not in _doc_headings(page_path):
                violations.append(
                    Violation(module.path, line, f'docs/{page} has no heading "{section}"')
                )
    return violations


# Text agents read: launch prompts and their errors, the MCP tool, and bundled skills.
_AGENT_TEXT_PREFIXES = ("meridian/lib/launch/", "meridian/lib/mcp/")
_AGENT_SKILLS_DIR = "meridian/mars/skills"
_MERIDIAN_CALL = re.compile(r"(?<![\w/.$-])meridian[ \t]+([^\n]*)")
_ALWAYS_SHOWN_OPTIONS = frozenset({"-h", "--help"})
_ROOT_VALUE_OPTIONS = frozenset(
    {"-C", "--directory", "--project", "--machine", "--format", "--config", "--mode"}
)


def _call_tokens(rest: str, *, opener: str) -> list[str]:
    """Tokenize one `meridian ...` call up to its enclosing delimiter, shell operator, or `#`."""

    tokens: list[str] = []
    current: list[str] = []
    arg_quote: str | None = None
    index = 0
    while index < len(rest):
        char = rest[index]
        if arg_quote is not None:
            if char == "\\" and index + 1 < len(rest):
                index += 2
                continue
            if char == arg_quote:
                arg_quote = None
                tokens.append("<quoted>")
            index += 1
            continue
        if opener in {"`", '"', "'"} and char == opener:
            break
        if char in "`|;&":
            break
        if char == "#" and not current:
            break
        if char in {'"', "'"} and not current:
            arg_quote = char
            index += 1
            continue
        if char.isspace():
            if current:
                tokens.append("".join(current))
                current.clear()
        else:
            current.append(char)
        index += 1
    if current:
        tokens.append("".join(current))
    return tokens


def _docstring_nodes(tree: ast.Module) -> set[int]:
    return {
        id(node.value)
        for node in ast.walk(tree)
        if isinstance(node, ast.Expr)
        and isinstance(node.value, ast.Constant)
        and isinstance(node.value.value, str)
    }


def _agent_texts(sources: Sources) -> list[tuple[str, int, str, str]]:
    """Every (path, line, where, paragraph) of agent-facing text, rendered help included."""

    from meridian.cli.command_groups import AGENT_ROOT_COMMANDS, render_group_help
    from meridian.cli.startup.help import render_root_help

    texts: list[tuple[str, int, str, str]] = [
        ("meridian/cli/startup/help.py", 0, " in `meridian -h`", render_root_help(agent_mode=True))
    ]
    texts.extend(
        (
            "meridian/cli/command_groups.py",
            0,
            f" in `meridian {name} -h`",
            render_group_help(name, agent_mode=True),
        )
        for name in AGENT_ROOT_COMMANDS
    )
    for module in sources.python_modules:
        if not module.path.startswith(_AGENT_TEXT_PREFIXES):
            continue
        docstrings = _docstring_nodes(module.tree)
        texts.extend(
            (module.path, node.lineno, "", value)
            for node, value in module.string_constants
            if id(node) not in docstrings and "meridian " in value
        )
    skills = sources.repo_root / "src" / _AGENT_SKILLS_DIR
    for path in sorted(skills.rglob("*.md")) if skills.is_dir() else ():
        relative = f"{_AGENT_SKILLS_DIR}/{path.relative_to(skills).as_posix()}"
        texts.append((relative, 1, "", path.read_text(encoding="utf-8")))
    paragraphs: list[tuple[str, int, str, str]] = []
    for path, line, where, text in texts:
        offset = 0
        for paragraph in re.split(r"\n[ \t]*\n", text):
            paragraphs.append((path, line + offset if line else 0, where, paragraph))
            offset += paragraph.count("\n") + 2
    return paragraphs


def agent_help_reference_violations(sources: Sources) -> list[Violation]:
    """Agent-facing text names only commands and options default agent ``-h`` shows.

    A paragraph that also names `--advanced` may name options `-h --advanced` reveals.
    """

    if not any(module.path == "meridian/cli/dispatch.py" for module in sources.python_modules):
        return []
    from functools import cache

    from meridian.cli.agent_help import agent_help_surface
    from meridian.cli.app_tree import app
    from meridian.cli.command_groups import supports_advanced_help
    from meridian.cli.dispatch import register_all_commands, registered_command_groups
    from meridian.cli.startup.help import AGENT_ROOT_COMMANDS, OPTIONS

    register_all_commands()
    root_options = frozenset(
        name.split(" ")[0]
        for option in OPTIONS
        if option.agent
        for name in option.flags.split(", ")
    )

    @cache
    def surface(path: tuple[str, ...], advanced: bool) -> tuple[frozenset[str], frozenset[str]]:
        if not path:
            return frozenset(AGENT_ROOT_COMMANDS), root_options
        return agent_help_surface(
            app, path, registered_groups=set(registered_command_groups), advanced=advanced
        )

    def hidden(tokens: list[str], *, advanced: bool) -> list[str]:
        node, path, words_done, skip_value = app, (), False, False
        flags: list[str] = []
        for raw in tokens:
            token = raw.rstrip(".,:)")
            if token == "--":
                break
            if skip_value:
                skip_value = False
                continue
            if token == "-":
                words_done = words_done or bool(path)
                continue
            if token.startswith("-"):
                flags.append(token.split("=")[0])
                if not path and token in _ROOT_VALUE_OPTIONS:
                    skip_value = True
                continue
            if words_done:
                continue
            if token not in node:
                if not path:
                    return []  # Prose after `meridian`, not a command call.
                words_done = True
                continue
            if token not in surface(path, False)[0]:
                return [f"`{' '.join(('meridian', *path, token))}`"]
            node, path = node[token], (*path, token)
            if path == ("mars",):
                return []  # Mars owns the rest of the line.
        # A bare `meridian` launches a primary for a person; agent help leaves that out.
        if not path:
            return []
        shown = _ALWAYS_SHOWN_OPTIONS | root_options | surface(path, advanced)[1]
        if len(path) == 1 and supports_advanced_help(path[0]):
            shown |= {"--advanced"}
        return [
            f"`{flag}` of `{' '.join(('meridian', *path))}`" for flag in flags if flag not in shown
        ]

    violations: set[Violation] = set()
    for path, line, where, paragraph in _agent_texts(sources):
        advanced = "--advanced" in paragraph
        for match in _MERIDIAN_CALL.finditer(paragraph):
            opener = paragraph[match.start() - 1] if match.start() > 0 else ""
            tokens = _call_tokens(match.group(1), opener=opener)
            violations.update(
                Violation(
                    path,
                    line + paragraph[: match.start()].count("\n") if line else 0,
                    f"agent text{where} names {problem}, which agent -h hides: show it in "
                    "agent help or stop naming it",
                )
                for problem in hidden(tokens, advanced=advanced)
            )
    return sorted(violations)


# tmux and herdr variables name a terminal only together: inside tmux, HC_TERMINAL_ID
# names the outer herdr terminal, not the pane. One module decides which applies.
_MUX_ENV_OWNER = "meridian/lib/platform/mux.py"
_MUX_ENV_NAMES = frozenset({"TMUX", "TMUX_PANE", "HC_TERMINAL_ID"})


def mux_env_violations(sources: Sources) -> list[Violation]:
    """Reject naming a tmux or herdr variable outside ``lib/platform/mux.py``."""

    return [
        Violation(
            module.path,
            node.lineno,
            f"{value} is read only by meridian.lib.platform.mux: call "
            "current_mux_terminal(env) for the terminal this process runs in.",
        )
        for module in sources.python_modules
        if module.path != _MUX_ENV_OWNER and not module.path.startswith(_DEV_PREFIX)
        for node, value in module.string_constants
        if value in _MUX_ENV_NAMES
    ]


CHECKS: tuple[Check, ...] = (
    machine_label_violations,
    command_marker_violations,
    raw_write_violations,
    stale_raw_write_allowlist,
    unregistered_env_violations,
    harness_idle_import_violations,
    harness_specific_import_violations,
    stale_harness_import_allowlist,
    core_layer_violations,
    state_spawn_import_violations,
    import_time_bootstrap_violations,
    launch_path_violations,
    sys_executable_violations,
    chat_lock_path_violations,
    context_env_read_violations,
    stale_context_env_allowlist,
    caller_env_read_violations,
    mux_env_violations,
    version_location_violations,
    fast_path_import_violations,
    doc_pointer_violations,
    agent_help_reference_violations,
)


def collect(source_root: Path) -> list[Violation]:
    """Return every violation in the tree, in a stable order."""

    sources = read_sources(source_root)
    return sorted(violation for check in CHECKS for violation in check(sources))


def _display(source_root: Path, violation: Violation) -> str:
    path = Path(os.path.relpath(source_root / violation.path, Path.cwd())).as_posix()
    return f"{path}:{violation.line}: {violation.message}"


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-root", type=Path, default=DEFAULT_SOURCE_ROOT)
    args = parser.parse_args(argv)
    violations = collect(args.source_root)
    for violation in violations:
        print(_display(args.source_root, violation), file=sys.stderr)
    if not violations:
        return 0
    print(f"lints: {len(violations)} violation(s)", file=sys.stderr)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
