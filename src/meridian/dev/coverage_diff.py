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
from io import BytesIO
from pathlib import Path
from typing import TypedDict, cast

from coverage import CoverageData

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
    contexts: dict[int, list[str]]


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
        try:
            for context in self.files[path].contexts.get(point.line, ()):
                self.data.set_query_context(context)
                if (point.line, point.target) in (self.data.arcs(name) or ()):
                    contexts.add(context)
        finally:
            self.data.set_query_contexts(None)
        return contexts


class _FileReport(TypedDict):
    executed_lines: list[int]
    executed_branches: list[tuple[int, int]]


class _CoverageReport(TypedDict):
    files: dict[str, _FileReport]


def measure(runner: Runner, seed: Path, jobs: int) -> SuiteCoverage:
    root = runner.scratch / f"{seed.name}-measure"
    shutil.copytree(seed, root)
    config = root / ".audit-coveragerc"
    with atomic_replace(config, durable=False) as handle:
        handle.write(
            f"[run]\nbranch = true\ncore = ctrace\ninclude = {root / SOURCE}/*\n"
            "patch = subprocess\n"
        )
    run = runner.pytest(root, "-n", str(jobs), "tests/", config=config)
    if run.code:
        raise AuditError(f"{seed.name} suite did not pass before mutation:\n{run.output[-12000:]}")
    print(f"  {seed.name}: {run.output.strip().splitlines()[-1]}", flush=True)
    run = runner.run(root, ["coverage", "combine", f"--rcfile={config}"])
    if run.code:
        raise AuditError(run.output)
    run = runner.run(root, ["coverage", "json", f"--rcfile={config}", "-o", ".audit-coverage.json"])
    if run.code:
        raise AuditError(run.output)
    report = cast("_CoverageReport", json.loads((root / ".audit-coverage.json").read_text()))
    data = CoverageData(basename=str(runner.runtime(root) / ".coverage"))
    data.read()
    return SuiteCoverage(
        root,
        {
            Path(name): FileCoverage(
                set(record["executed_lines"]),
                {(a, b) for a, b in record["executed_branches"]},
                data.contexts_by_lineno(str(root / name)),
            )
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


def differences(root: Path, base: SuiteCoverage, working: SuiteCoverage) -> tuple[list[Probe], int]:
    probes: list[Probe] = []
    unprobed = 0
    for path, old in sorted(base.files.items()):
        new = working.files.get(path, FileCoverage(set(), set(), {}))
        lines, branches = sorted(old.lines - new.lines), sorted(old.branches - new.branches)
        if not lines and not branches:
            continue
        print(f"{path}: lines {lines}; branches {branches}")
        source = (root / path).read_bytes()
        statements = [node for node in ast.walk(ast.parse(source)) if isinstance(node, ast.stmt)]
        edits: dict[Break, Probe] = {}
        for point in [*(Point(line) for line in lines), *(Point(a, b) for a, b in branches)]:
            contexts = (
                set(old.contexts.get(point.line, ()))
                if point.target is None
                else base.arc_contexts(path, point)
            )
            if not tests(contexts):
                print(f"  {point}: {unattributed(contexts)}; not probed")
            elif (edit := plan_break(statements, point)) and edit.apply(source) != source:
                probe = edits.setdefault(edit, Probe(path, edit))
                probe.points.append(point)
                probe.contexts.update(contexts)
                continue
            else:
                print(f"  {point}: no supported mechanical break")
            unprobed += 1
        probes.extend(edits.values())
    return probes, unprobed


def trial(runner: Runner, tree: Path, path: Path, content: bytes | None, tests: list[str]) -> Run:
    with tempfile.TemporaryDirectory(prefix="m-", dir=runner.scratch) as tmp:
        root = Path(tmp) / "tree"
        shutil.copytree(tree, root)
        if content is not None:
            with atomic_replace(root / path, mode="wb", durable=False) as handle:
                handle.write(content)
        return runner.pytest(root, "-n", "0", "-x", *tests)


def caught(runner: Runner, tree: Path, path: Path, content: bytes, tests: list[str]) -> str | None:
    if not tests:
        return None
    result = trial(runner, tree, path, content, tests)
    if result.code == 0:
        return None
    if result.code == 1 and result.failures:
        clean = trial(runner, tree, path, None, tests)
        if clean.code == 0:
            return result.failures[0]
        raise AuditError(
            f"{tree.name} selection also fails without the break: {clean.output[-700:]}"
        )
    raise AuditError(f"{tree.name} probe did not complete: {result.output[-700:]}")


def check_break(
    runner: Runner,
    base: Path,
    working: Path,
    probe: Probe,
    new: FileCoverage,
) -> tuple[str, str]:
    path, edit = probe.path, probe.edit
    source = (base / path).read_bytes()
    content = edit.apply(source)
    lines = sorted({point.line for point in probe.points} | {edit.node.lineno})
    try:
        compile(content, str(path), "exec")
    except SyntaxError:
        return "unprobed", "mechanical edit does not compile"
    try:
        failure = caught(runner, base, path, content, tests(probe.contexts))
        if failure is None:
            return "never caught", "base selection passed"
        contexts = {context for line in lines for context in new.contexts.get(line, ())}
        working_failure = caught(runner, working, path, content, tests(contexts))
        if working_failure:
            return "kept", f"base caught by {failure}; working caught by {working_failure}"
        if "" in contexts:
            return "inconclusive", (
                f"base caught by {failure}; working subprocess coverage has no test ID"
            )
        return "lost", f"base caught by {failure}"
    except AuditError as exc:
        return "inconclusive", str(exc)


def audit(root: Path, scratch: Path, base_ref: str, jobs: int, timeout: int) -> int:
    base, working = snapshot(root, scratch, base_ref)
    plugin = "_coverage_diff_pytest.py"
    shutil.copy2(Path(__file__).with_name(plugin), scratch / plugin)
    runner = Runner(scratch, timeout)
    print(
        "Measuring the base and working test suites against the same working source...", flush=True
    )
    old, new = measure(runner, base, jobs), measure(runner, working, jobs)
    probes, unprobed = differences(base, old, new)
    print(f"Trying {len(probes)} breaks with up to {jobs} workers...", flush=True)
    counts: Counter[str] = Counter(unprobed=unprobed)

    def check(probe: Probe) -> tuple[str, str]:
        return check_break(
            runner,
            base,
            working,
            probe,
            new.files.get(probe.path, FileCoverage(set(), set(), {})),
        )

    pool = ThreadPoolExecutor(max_workers=jobs)
    try:
        for probe, (status, detail) in zip(probes, pool.map(check, probes), strict=True):
            points = ", ".join(map(str, probe.points))
            print(
                f"{status}: {probe.path}:{points} ({probe.edit.description}); {detail}", flush=True
            )
            counts[status] += 1
    except BaseException:
        # Stop running probes now; a queued probe must not start after an interrupt.
        runner.stopping.set()
        raise
    finally:
        pool.shutdown(cancel_futures=True)
    print(
        "Breaks: "
        + ", ".join(
            f"{counts[status]} {status}"
            for status in ("lost", "kept", "never caught", "inconclusive", "unprobed")
        )
    )
    return 1 if counts["lost"] else 2 if counts["inconclusive"] else 0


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
        epilog="""Run from the checkout: uv run --no-sync python -B -m meridian.dev.coverage_diff
Install the dev extra first. Both suites use the working source in temporary copies;
only tests/ comes from BASE. Uncommitted test and source changes are included.

The report lists base-only executed lines and branch arcs (line->target;
negative targets exit a scope). Each supported break is tried separately.
'Lost' names a base test that fails on the break but passes without it.
'Kept' means a working test also caught it; 'never caught' means the base
selection passed; the working selection then would not change that result.
A lost break exits 1, otherwise an inconclusive probe or failed clean suite
exits 2, otherwise 0. An unprobed gap does not change the exit code.

This is not proof of identical assertions. It only probes measured coverage
gaps and cannot detect weaker assertions on lines and branches still covered.
Collection and Python subprocess coverage may have no test ID, so those
gaps are listed but not called lost. Process exits that bypass coverage
saving, other runtimes, and unsupported edits cannot be assessed. Only
run this on trusted tests: scratch paths and environment are isolated, but
the tests still run as your user.""",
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
