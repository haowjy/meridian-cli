"""Find checks a test change may have removed, without editing either suite."""

import argparse
import ast
import json
import os
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
from collections import Counter
from collections.abc import Sequence
from concurrent.futures import ThreadPoolExecutor
from contextlib import suppress
from dataclasses import dataclass, field
from fnmatch import fnmatch
from io import BytesIO
from pathlib import Path
from typing import TypedDict, cast

from coverage import CoverageData
from coverage.parser import PythonParser

from meridian.dev.coverage_breaks import Break, Point, plan_break
from meridian.lib.platform.atomic import atomic_replace

SOURCE = Path("src/meridian")
FAILURE_PREFIX = "coverage-diff failures: "


class AuditError(Exception):
    pass


def git(root: Path, *args: str) -> bytes:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    result = subprocess.run(["git", *args], cwd=root, env=env, capture_output=True, check=False)
    if result.returncode:
        raise AuditError(result.stderr.decode(errors="replace").strip())
    return result.stdout


def snapshot(root: Path, scratch: Path, base_ref: str) -> tuple[Path, Path]:
    commit = git(root, "rev-parse", "--verify", "--end-of-options", f"{base_ref}^{{commit}}")
    working, base = scratch / "working", scratch / "base"
    working.mkdir()
    for name in set(
        git(root, "ls-files", "-z", "--cached", "--others", "--exclude-standard").split(b"\0")
    ):
        if not name:
            continue
        relative = Path(os.fsdecode(name))
        path = root / relative
        if not path.exists() and not path.is_symlink():
            continue  # Uncommitted deletion.
        if path.is_symlink() or not path.is_file() or not path.resolve().is_relative_to(root):
            raise AuditError(f"cannot snapshot symlink or non-file: {relative}")
        dest = working / relative
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(path, dest)
    dist = SOURCE / "pi_runtime/dist"
    if (root / dist).is_dir():
        shutil.copytree(root / dist, working / dist, dirs_exist_ok=True)
    shutil.copytree(working, base)
    if (base / "tests").exists():
        shutil.rmtree(base / "tests")
    archive = git(root, "archive", commit.decode().strip(), "tests")
    with tarfile.open(fileobj=BytesIO(archive)) as files:
        if any(not (file.isfile() or file.isdir()) for file in files.getmembers()):
            raise AuditError("base tests contain a symlink or non-file")
        files.extractall(base, filter="data")
    return base, working


@dataclass
class Run:
    code: int
    output: str
    failures: list[str] = field(default_factory=lambda: [])


class Interrupted(Exception):
    """The audit is stopping; a probe in flight has no verdict."""


@dataclass(frozen=True)
class Runner:
    scratch: Path
    timeout: int
    stopping: threading.Event = field(default_factory=threading.Event)

    @staticmethod
    def runtime(root: Path) -> Path:
        # Bare-directory tests must not sit below the snapshot's project config.
        return root.with_name(root.name + "-runtime")

    def run(self, root: Path, args: Sequence[str], *, config: Path | None = None) -> Run:
        home = self.runtime(root)
        home.mkdir(exist_ok=True)
        tmp = home / "tmp"
        tmp.mkdir(exist_ok=True)
        # Inherit tools on PATH, not harness credentials, project overrides, git config or
        # pytest options (including --live). This is for trusted local tests, not a sandbox.
        path = [part for part in os.get_exec_path() if Path(part).is_absolute()]
        env = {
            "PATH": os.pathsep.join([str(Path(sys.executable).parent), *path]),
            "HOME": str(home),
            "TMPDIR": str(tmp),
            "XDG_RUNTIME_DIR": str(home),
            "MERIDIAN_HOME": str(home / "meridian"),
            "MARS_HOME": str(home / "mars"),
            "GIT_CONFIG_NOSYSTEM": "1",
            "PYTHONPATH": os.pathsep.join(map(str, (root / "src", self.scratch))),
            "PYTHONDONTWRITEBYTECODE": "1",
            "PYTHONNOUSERSITE": "1",
            "COVERAGE_FILE": str(home / ".coverage"),
        }
        if config is not None:
            env["COVERAGE_DIFF_CONFIG"] = str(config)
        if self.stopping.is_set():
            raise Interrupted
        # A detached child can keep a pipe open after pytest exits or times out.
        with tempfile.TemporaryFile(dir=home) as log:
            process = subprocess.Popen(
                [sys.executable, "-B", "-m", *args],
                cwd=root,
                env=env,
                stdout=log,
                stderr=subprocess.STDOUT,
                start_new_session=True,
            )
            try:
                exited = self._wait(process)
            finally:
                # Kill the owned group before reaping its leader and releasing its id:
                # pytest can exit while a test's child is still running.
                with suppress(ProcessLookupError):
                    os.killpg(process.pid, signal.SIGKILL)
                process.wait()
            if self.stopping.is_set():
                raise Interrupted
            if not exited:
                return Run(-1, f"timed out after {self.timeout}s")
            log.seek(0)
            output = log.read().decode(errors="replace")
        failures: list[str] = []
        for line in output.splitlines():
            if line.startswith(FAILURE_PREFIX):
                failures = cast("list[str]", json.loads(line.removeprefix(FAILURE_PREFIX)))
        return Run(process.returncode, output, failures)

    def _wait(self, process: subprocess.Popen[bytes]) -> bool:
        """Wait without reaping; False on timeout or when the audit stops."""
        deadline = time.monotonic() + self.timeout
        while time.monotonic() < deadline and not self.stopping.is_set():
            exited = os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT)
            if exited is not None and exited.si_pid != 0:
                return True
            time.sleep(0.05)
        return False

    def pytest(self, root: Path, *args: str, config: Path | None = None) -> Run:
        return self.run(
            root,
            [
                "pytest",
                "-q",
                "--tb=short",
                "-p",
                "_coverage_diff_pytest",
                "-p",
                "no:cacheprovider",
                "--basetemp",
                str(self.runtime(root) / "pytest"),
                *args,
            ],
            config=config,
        )


@dataclass(frozen=True)
class FileCoverage:
    lines: set[int]
    branches: set[tuple[int, int]]
    # Keyed by statement line, like `lines`: coverage stores contexts by the raw line
    # that ran, which for a multi-line statement is not its first line.
    contexts: dict[int, set[str]]
    parser: PythonParser | None = None

    @classmethod
    def read(cls, data: CoverageData, name: str, record: "_FileReport") -> "FileCoverage":
        parser = PythonParser(filename=name)
        parser.parse_source()
        contexts: dict[int, set[str]] = {}
        for line, names in data.contexts_by_lineno(name).items():
            contexts.setdefault(parser.first_line(line), set()).update(names)
        return cls(
            set(record["executed_lines"]),
            {(a, b) for a, b in record["executed_branches"]},
            contexts,
            parser,
        )


def tests(contexts: set[str]) -> list[str]:
    return sorted(
        context for context in contexts if context.startswith("tests/") and "::" in context
    )


def unattributed(contexts: set[str]) -> str:
    if not contexts:
        return "no matching test context"
    if "" not in contexts:
        return "collection only"
    return "subprocess or collection" if "collection" in contexts else "subprocess only"


@dataclass(frozen=True)
class SuiteCoverage:
    root: Path
    files: dict[Path, FileCoverage]
    data: CoverageData

    def arc_contexts(self, path: Path, point: Point) -> set[str]:
        assert point.target is not None
        contexts: set[str] = set()
        name = str(self.root / path)
        file = self.files[path]
        assert file.parser is not None
        try:
            for context in file.contexts.get(point.line, ()):
                self.data.set_query_context(context)
                arcs = file.parser.translate_arcs(self.data.arcs(name) or ())
                if (point.line, point.target) in arcs:
                    contexts.add(context)
        finally:
            self.data.set_query_contexts(None)
        return contexts


class _FileReport(TypedDict):
    executed_lines: list[int]
    executed_branches: list[tuple[int, int]]


class _CoverageReport(TypedDict):
    files: dict[str, _FileReport]


def base_scope(base: Path, working: Path) -> list[str]:
    """The base test paths whose coverage the working suite might not repeat.

    A base test module that is byte-identical in the working tree runs the same tests
    against the same source, so its coverage is in both suites and cannot be a gap.
    Any other changed file under tests/ (a conftest, helper or fixture) can change how
    unchanged modules run, so the whole base suite is measured, unless the working
    tree removed its whole directory.
    """

    def contents(root: Path) -> dict[Path, bytes]:
        tests = root / "tests"
        return {
            path.relative_to(root): path.read_bytes() for path in tests.rglob("*") if path.is_file()
        }

    old, new = contents(base), contents(working)
    changed = sorted(path for path in old.keys() | new.keys() if old.get(path) != new.get(path))
    modules = [path for path in changed if fnmatch(path.name, "test_*.py")]
    # A helper in a directory the working tree removed can't reach an unchanged module:
    # one that imported it would fail the working suite.
    shared = [
        path
        for path in changed
        if path not in modules
        and path.suffix != ".md"
        and ".context" not in path.parts
        and (working / path.parent).is_dir()
    ]
    if shared:
        print(f"  base: whole suite, because {shared[0]} changed", flush=True)
        return ["tests/"]
    deleted = [path for path in modules if path not in new]
    print(
        f"  base: {len(modules) - len(deleted)} changed and {len(deleted)} deleted test modules;"
        " unchanged modules cover the same lines in both suites",
        flush=True,
    )
    return [str(path) for path in modules if path in old]


def measure(runner: Runner, seed: Path, jobs: int, paths: list[str]) -> SuiteCoverage:
    started = time.monotonic()
    root = runner.scratch / f"{seed.name}-measure"
    shutil.copytree(seed, root)
    config = root / ".audit-coveragerc"
    with atomic_replace(config, durable=False) as handle:
        handle.write(
            f"[run]\nbranch = true\ncore = ctrace\ninclude = {root / SOURCE}/*\n"
            "patch = subprocess\n"
        )
    run = runner.pytest(root, "-n", str(jobs), *paths, config=config)
    if run.code:
        raise AuditError(f"{seed.name} suite did not pass before mutation:\n{run.output[-12000:]}")
    summary = run.output.strip().splitlines()[-1]
    run = runner.run(root, ["coverage", "combine", f"--rcfile={config}"])
    if run.code:
        raise AuditError(run.output)
    run = runner.run(root, ["coverage", "json", f"--rcfile={config}", "-o", ".audit-coverage.json"])
    if run.code:
        raise AuditError(run.output)
    report = cast("_CoverageReport", json.loads((root / ".audit-coverage.json").read_text()))
    data = CoverageData(basename=str(runner.runtime(root) / ".coverage"))
    data.read()
    print(f"  {seed.name}: {summary} ({time.monotonic() - started:.0f}s)", flush=True)
    return SuiteCoverage(
        root,
        {
            Path(name): FileCoverage.read(data, str(root / name), record)
            for name, record in report["files"].items()
        },
        data,
    )


@dataclass
class Probe:
    path: Path
    edit: Break
    points: list[Point] = field(default_factory=lambda: [])
    contexts: set[str] = field(default_factory=lambda: set())

    def __str__(self) -> str:
        points = ", ".join(map(str, self.points))
        return f"{self.path}:{points} ({self.edit.description})"


def body_lines(tree: ast.Module) -> set[int]:
    return {
        node.lineno
        for function in ast.walk(tree)
        if isinstance(function, (ast.FunctionDef, ast.AsyncFunctionDef))
        for statement in function.body
        for node in ast.walk(statement)
        if isinstance(node, ast.stmt)
    }


def differences(
    root: Path, base: SuiteCoverage, working: SuiteCoverage
) -> tuple[list[Probe], Counter[str]]:
    probes: list[Probe] = []
    unprobed: Counter[str] = Counter()
    for path, old in sorted(base.files.items()):
        new = working.files.get(path, FileCoverage(set(), set(), {}))
        lines, branches = sorted(old.lines - new.lines), sorted(old.branches - new.branches)
        source = (root / path).read_bytes()
        tree = ast.parse(source)
        # A base test ran these function-body lines in-process; the working suite runs
        # them only in a CLI subprocess, whose assertions coverage cannot tie to a test.
        # Module and class bodies run at import, which depends on collection order.
        moved = sorted(
            line
            for line in old.lines & new.lines & body_lines(tree)
            if tests(old.contexts.get(line, set()))
            and "" in new.contexts.get(line, set())
            and not tests(new.contexts[line])
        )
        if not lines and not branches and not moved:
            continue
        parts = {
            "lines": ", ".join(map(str, lines)),
            "branches": ", ".join(f"{line}->{target}" for line, target in branches),
            "working runs only in a subprocess": ", ".join(map(str, moved)),
        }
        print(f"{path}: " + "; ".join(f"{name} {text}" for name, text in parts.items() if text))
        statements = [node for node in ast.walk(tree) if isinstance(node, ast.stmt)]
        edits: dict[Break, Probe] = {}
        for point in [*map(Point, sorted([*lines, *moved])), *(Point(*arc) for arc in branches)]:
            contexts = (
                old.contexts.get(point.line, set())
                if point.target is None
                else base.arc_contexts(path, point)
            )
            reached = tests(contexts)
            if not reached:
                reason = unattributed(contexts)
            elif (edit := plan_break(statements, point)) and edit.apply(source) != source:
                probe = edits.setdefault(edit, Probe(path, edit))
                probe.points.append(point)
                probe.contexts.update(contexts)
                continue
            else:
                reason = "no supported break"
            unprobed[reason] += 1
            detail = f"; reached by {reached[0]}" if reached else ""
            print(f"  unprobed: {path}:{point} ({reason}){detail}")
        probes.extend(edits.values())
    return probes, unprobed


def trial(runner: Runner, tree: Path, tests: list[str], change: tuple[Path, bytes] | None) -> Run:
    with tempfile.TemporaryDirectory(prefix="m-", dir=runner.scratch) as tmp:
        root = Path(tmp) / "tree"
        shutil.copytree(tree, root)
        if change is not None:
            path, content = change
            with atomic_replace(root / path, mode="wb", durable=False) as handle:
                handle.write(content)
        return runner.pytest(root, "-n", "0", "-x", *tests)


@dataclass
class Prober:
    runner: Runner
    base: Path
    working: Path
    _clean: dict[tuple[Path, str], bool] = field(default_factory=lambda: {})
    _lock: threading.Lock = field(default_factory=threading.Lock)

    def passes_clean(self, tree: Path, test: str) -> bool:
        with self._lock:
            known = self._clean.get((tree, test))
        if known is None:
            known = trial(self.runner, tree, [test], None).code == 0
            with self._lock:
                self._clean[(tree, test)] = known
        return known

    def caught(self, tree: Path, path: Path, content: bytes, tests: list[str]) -> str | None:
        if not tests:
            return None
        result = trial(self.runner, tree, tests, (path, content))
        if result.code == 0:
            return None
        # Exit 1 is a test failure. Anything else (a collection error from a module the
        # break made unimportable, a timeout, an internal error) is not evidence of a check.
        if result.code == 1 and result.failures:
            failure = result.failures[0]
            if self.passes_clean(tree, failure):
                return failure
            raise AuditError(f"{failure} also fails without the break")
        raise AuditError(f"{tree.name} probe did not complete: {result.output[-700:]}")

    def check(self, probe: Probe, new: FileCoverage) -> tuple[str, str]:
        path, edit = probe.path, probe.edit
        content = edit.apply((self.base / path).read_bytes())
        lines = sorted({point.line for point in probe.points} | {edit.node.lineno})
        try:
            compile(content, str(path), "exec")
        except SyntaxError:
            return "unprobed", "mechanical edit does not compile"
        try:
            failure = self.caught(self.base, path, content, tests(probe.contexts))
            if failure is None:
                return "never caught", "base selection passed"
            contexts = set[str]().union(*(new.contexts.get(line, set()) for line in lines))
            working_failure = self.caught(self.working, path, content, tests(contexts))
            if working_failure:
                return "kept", f"base caught by {failure}; working caught by {working_failure}"
            if "" in contexts:
                return "inconclusive", (
                    f"base caught by {failure}; working subprocess coverage has no test ID"
                )
            return "lost", failure
        except AuditError as exc:
            return "inconclusive", str(exc)


def audit(root: Path, scratch: Path, base_ref: str, jobs: int, timeout: int) -> int:
    base, working = snapshot(root, scratch, base_ref)
    plugin = "_coverage_diff_pytest.py"
    shutil.copy2(Path(__file__).with_name(plugin), scratch / plugin)
    runner = Runner(scratch, timeout)
    print("Measuring both test suites against the same working source...", flush=True)
    paths = base_scope(base, working)
    if not paths:
        print("No base test module changed or was deleted: nothing to compare.")
        return 0
    old = measure(runner, base, jobs, paths)
    new = measure(runner, working, jobs, ["tests/"])
    probes, unprobed = differences(base, old, new)
    print(f"Trying {len(probes)} breaks with up to {jobs} workers...", flush=True)
    prober = Prober(runner, base, working)
    counts: Counter[str] = Counter()
    lost: dict[str, list[Probe]] = {}

    def check(probe: Probe) -> tuple[str, str]:
        return prober.check(probe, new.files.get(probe.path, FileCoverage(set(), set(), {})))

    pool = ThreadPoolExecutor(max_workers=jobs)
    try:
        for probe, (status, detail) in zip(probes, pool.map(check, probes), strict=True):
            if status == "lost":
                lost.setdefault(detail, []).append(probe)
                detail = f"base caught by {detail}"
            elif status == "unprobed":
                unprobed[detail] += 1
            print(f"{status}: {probe}; {detail}", flush=True)
            counts[status] += 1
    except BaseException:
        # Stop running probes now; a queued probe must not start after an interrupt.
        runner.stopping.set()
        raise
    finally:
        pool.shutdown(cancel_futures=True)
    report(counts, unprobed, lost)
    return 1 if lost else 2 if counts["inconclusive"] else 0


def report(counts: Counter[str], unprobed: Counter[str], lost: dict[str, list[Probe]]) -> None:
    if lost:
        print("\nLost checks, by the base test that catches them (restore or replace it):")
        for test, probes in sorted(lost.items()):
            print(f"  {test}")
            for probe in probes:
                print(f"    {probe}")
    print(
        "\nBreaks: "
        + ", ".join(
            f"{counts[status]} {status}"
            for status in ("lost", "kept", "never caught", "inconclusive")
        )
    )
    if unprobed:
        reasons = ", ".join(f"{count} {reason}" for reason, count in unprobed.most_common())
        print(f"Unprobed coverage points (listed above, not checked): {reasons}")
    print(
        "Not checked: lines and branches both suites still run, so a weaker assertion there"
        " passes; code that only a subprocess runs; processes that exit without saving"
        " coverage. See -h."
    )


def positive(value: str) -> int:
    number = int(value)
    if number < 1:
        raise argparse.ArgumentTypeError("must be positive")
    return number


def _interrupt(signum: int, frame: object) -> None:
    raise KeyboardInterrupt


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="""Run from the checkout before opening a PR that deletes, merges or moves tests:
  uv run --extra dev python -m meridian.dev.coverage_diff [BASE]
Both suites run against the working source in temporary copies; only tests/
comes from BASE. Uncommitted changes are included.
Only base test modules that differ from the working tree are measured, unless a
conftest, helper or fixture changed in a tests/ directory the working tree keeps;
the working suite always runs whole.

Output: each file's base-only lines and branch arcs (line->target; a negative
target exits a scope), then one mechanical break per gap, tried separately:
  lost          a base test fails on the break and passes without it, and no
                working test catches it; restore or replace that base test
  kept          a working test catches the break too
  never caught  the base tests that reach the gap pass with the break
  inconclusive  a probe timed out, failed to collect, or a working subprocess
                (which has no test ID) reaches the line
  unprobed      the gap is reached only at collection or in a subprocess, or
                no mechanical break fits the statement; check these by hand
The end lists lost checks by the base test that catches them.
Exit 1 if any break is lost, else 2 if any is inconclusive or a suite fails
before mutation, else 0. Unprobed gaps do not change the exit code.

Not checked: a weaker assertion on lines and branches both suites still run;
code that only a subprocess runs, which coverage cannot tie to a test; and a
process that exits without saving coverage, whose lines never show as covered.
Coverage that depends on timing differs between runs, so a gap can show in one
run and not the next.
Only run trusted tests: scratch paths and environment are isolated, but the
tests run as your user.""",
    )
    parser.add_argument(
        "base", nargs="?", default="origin/main", help="base ref (default: origin/main)"
    )
    parser.add_argument(
        "--jobs",
        type=positive,
        default=min(8, os.cpu_count() or 1),
        help="maximum parallel pytest workers or breaks",
    )
    parser.add_argument(
        "--timeout",
        type=positive,
        default=600,
        help="seconds allowed per subprocess (default: 600)",
    )
    args = parser.parse_args(argv)
    started = time.monotonic()
    # Turn a terminating signal into the same cleanup as Ctrl-C: kill the test
    # process groups and remove the scratch copies.
    for signum in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(signum, _interrupt)
    try:
        root = Path(
            os.fsdecode(git(Path.cwd(), "rev-parse", "--show-toplevel").rstrip(b"\n"))
        ).resolve()
        # Keep paths short for Unix sockets created by the test suite.
        with tempfile.TemporaryDirectory(prefix="mcd-", dir="/tmp") as scratch:
            return audit(
                root, Path(scratch).resolve(), str(args.base), int(args.jobs), int(args.timeout)
            )
    except (AuditError, OSError) as exc:
        print(f"coverage diff: {exc}", file=sys.stderr)
        return 2
    except KeyboardInterrupt:
        print("coverage diff: interrupted; scratch copies removed", file=sys.stderr)
        return 130
    finally:
        print(f"Elapsed: {time.monotonic() - started:.1f}s")


if __name__ == "__main__":
    raise SystemExit(main())
