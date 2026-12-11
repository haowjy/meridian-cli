"""#625: continue must sweep guardian-lost orphans before starting a harness."""

from __future__ import annotations

import json
import os
import shlex
import signal
import subprocess
import sys
from collections.abc import Iterator
from contextlib import ExitStack, suppress
from pathlib import Path
from typing import Any

import psutil
import pytest

from meridian.lib.streaming.control_socket import fallback_socket_directory
from tests.conftest import posix_only
from tests.support.machine_ids import plant_id_claims
from tests.support.process_observation import alive, named_pipe, read_ready, wait_exit

pytestmark = posix_only
DRIVER = Path(__file__).parents[2] / "support" / "launch_lock_driver.py"


class Runtime:
    def __init__(self, root: Path) -> None:
        self.root = root
        self.repo = root / "repo"
        self.repo.mkdir()
        (self.repo / "mars.toml").write_text('[settings]\ntargets = [".claude"]\n')
        binary = root / "claude"
        binary.write_text(
            f"#!/bin/sh\nexec {shlex.quote(sys.executable)} "
            f'{shlex.quote(str(DRIVER))} harness "$@"\n'
        )
        binary.chmod(0o755)
        package = Path(__file__).parents[3]
        plant_id_claims(root / "home")
        self.env = {
            "HOME": str(root / "user"),
            "USER": os.environ.get("USER", "test"),
            "PATH": str(root) + os.pathsep + os.environ["PATH"],
            "PYTHONPATH": f"{package}:{package / 'src'}",
            "FAKE_SOCKET_ROOT": str(fallback_socket_directory().parent),
            "FAKE_ROOT": str(root),
            "CLAUDE_CONFIG_DIR": str(root / "native"),
            "MERIDIAN_HOME": str(root / "home"),
            "_MERIDIAN_RUNTIME_DIR": str(root / "runtime"),
        }
        self.processes: list[subprocess.Popen[bytes]] = []
        self.logs: list[Any] = []
        self.groups: set[int] = set()
        self._channels = ExitStack()
        pipes = root / "pipes"
        pipes.mkdir()
        names = [
            "first-swept",
            "second-swept",
            "p1.worker-gate.pid",
            "p1.worker-release",
            *(
                f"{key}.{event}"
                for key in ("p1", "p1.2", "p2")
                for event in ("pid", "worker", "exit", "detached")
            ),
        ]
        self.pipes = {
            name: self._channels.enter_context(named_pipe(pipes / name)) for name in names
        }
        self.observed: dict[str, int] = {}

    def cli(self, *args: str) -> subprocess.Popen[bytes]:
        log = (self.root / f"cli-{len(self.processes)}.log").open("wb")
        self.logs.append(log)
        process = subprocess.Popen(
            [sys.executable, str(DRIVER), *args],
            cwd=self.repo,
            env=self.env,
            stdout=log,
            stderr=log,
            start_new_session=True,
        )
        self.processes.append(process)
        self.groups.add(process.pid)
        return process

    def pid(self, name: str) -> int:
        if name not in self.observed:
            data = read_ready(self.pipes[name], 128)
            self.observed[name] = int(data)
        return self.observed[name]

    def release(self, name: str) -> None:
        os.write(self.pipes[name], b"x")

    def row(self, spawn: str = "p1") -> dict[str, Any]:
        return json.loads((self.root / "runtime" / "spawns" / spawn / "state.json").read_text())

    def started(self, spawn: str = "p1") -> tuple[int, int]:
        return self.pid(f"{spawn}.pid"), self.pid(f"{spawn}.worker")

    def orphan(self, *, backend: bool = False) -> tuple[int, int]:
        if backend:
            self.env["FAKE_SHAPE"] = "backend"
        parent = self.cli("spawn", "-m", "haiku", "-p", "hold", "--bg")
        assert parent.wait(timeout=30) == 0
        return self.orphan_spawn("p1", backend=backend)

    def orphan_spawn(self, spawn: str, *, backend: bool = False) -> tuple[int, int]:
        harness, worker = self.started(spawn)
        scope = json.loads(
            (self.root / f"runtime/spawns/{spawn}/launches/1/process_scopes.json").read_text()
        )["scopes"][0]
        pgid = scope["pgid"]
        guardians = []
        for proc in psutil.process_iter(["pid", "cmdline"]):
            with suppress(ProcessLookupError, psutil.NoSuchProcess):
                if os.getpgid(proc.pid) == pgid and "meridian-launch-gate" in " ".join(
                    proc.info["cmdline"] or []
                ):
                    guardians.append(proc.pid)
        assert guardians, "must kill the guardian first: otherwise PR 1 already cleans the group"
        for pid in guardians:
            os.kill(pid, signal.SIGKILL)
        runner = self.row(spawn)["runner_pid"]
        os.kill(runner, signal.SIGKILL)
        wait_exit(runner)
        if backend:
            os.kill(harness, signal.SIGKILL)
            wait_exit(harness)
        assert alive(worker), "fixture must retain a guardian-lost orphan"
        return harness, worker

    def cleanup(self) -> None:
        self.groups.update(int(path.read_text()) for path in self.root.glob("*.pid"))
        for state in (self.root / "runtime/spawns").glob("*/state.json"):
            pid = json.loads(state.read_text()).get("runner_pid")
            if pid:
                self.groups.add(pid)
        for pgid in self.groups:
            with suppress(ProcessLookupError):
                os.killpg(pgid, signal.SIGKILL)
        for path in self.root.glob("*.detached"):
            with suppress(ProcessLookupError):
                os.kill(int(path.read_text()), signal.SIGKILL)
        for state in (self.root / "runtime/spawns").glob("*/state.json"):
            pid = json.loads(state.read_text()).get("runner_pid")
            if pid:
                with suppress(ProcessLookupError):
                    os.kill(pid, signal.SIGKILL)
        for process in self.processes:
            if process.poll() is None:
                process.kill()
            process.wait(timeout=5)
        for log in self.logs:
            log.close()
        self._channels.close()


@pytest.fixture
def runtime(tmp_path: Path) -> Iterator[Runtime]:
    case = Runtime(tmp_path)
    try:
        yield case
    finally:
        case.cleanup()


def continue_args(
    primary: bool,
    *,
    dry_run: bool = False,
    background: bool = False,
) -> list[str]:
    args = ["--continue", "p1", "-m", "haiku", "-p", "finish"]
    if not primary:
        args = ["spawn", *args, "--bg" if background else "--no-background"]
    if dry_run:
        args.append("--dry-run")
    return args


def continue_orphan(runtime: Runtime, *, backend: bool, primary: bool, dry_run: bool) -> None:
    _, worker = runtime.orphan(backend=backend)
    projection = runtime.root / "runtime/spawns/p1/launches/1/process_scopes.json"
    before = projection.read_bytes()
    process = runtime.cli(*continue_args(primary, dry_run=dry_run))
    if dry_run:
        assert process.wait(timeout=30) == 0
        assert alive(worker), "dry run killed the orphan"
        assert projection.read_bytes() == before, "dry run released scopes"
        assert not (runtime.root / "runtime/spawns/p1/launches/2").exists()
        return
    try:
        runtime.pid("p1.2.pid")
    except AssertionError as exc:
        log = runtime.root / f"cli-{runtime.processes.index(process)}.log"
        raise AssertionError(
            f"continue never started its harness; exit={process.poll()}\n"
            + log.read_text(errors="replace")[-4000:]
        ) from exc
    orphan_gone_before_start = not alive(worker)
    runtime.release("p1.2.exit")
    code = process.wait(timeout=30)
    assert (orphan_gone_before_start, code) == (True, 0), (
        "old group gone before new harness start, continue exit code",
        orphan_gone_before_start,
        code,
    )
    assert not (runtime.root / "p1.2.writer-busy").exists()
    # The continue kept the ID: launch 1 was ended as crashed, launch 2 is the same spawn's.
    archived = json.loads((runtime.root / "runtime/spawns/p1/launches/1/launch.json").read_text())
    assert (archived["status"], archived["terminal"]["error"]) == ("failed", "crashed")
    assert runtime.row("p1")["launch"] == {"n": 2}
    assert not (runtime.root / "runtime/spawns/p2").exists()


@pytest.mark.parametrize(
    ("primary", "dry_run", "backend"),
    [
        pytest.param(False, False, False, id="spawn-execute-stdio"),
        pytest.param(True, False, True, id="primary-execute-backend"),
        pytest.param(False, True, False, id="spawn-dry-run-stdio"),
        pytest.param(True, True, True, id="primary-dry-run-backend"),
    ],
)
def test_continue_after_runner_sigkill_sweeps_orphan(
    runtime: Runtime,
    primary: bool,
    dry_run: bool,
    backend: bool,
) -> None:
    continue_orphan(runtime, backend=backend, primary=primary, dry_run=dry_run)


@pytest.fixture(scope="module")
def live_source(tmp_path_factory: pytest.TempPathFactory) -> Iterator[Runtime]:
    case = Runtime(tmp_path_factory.mktemp("live-source"))
    try:
        parent = case.cli("spawn", "-m", "haiku", "-p", "hold", "--bg")
        assert parent.wait(timeout=30) == 0
        case.started()
        yield case
    finally:
        case.cleanup()


@pytest.mark.parametrize("primary", [False, True], ids=["spawn", "primary"])
@pytest.mark.parametrize("dry_run", [False, True], ids=["execute", "dry-run"])
def test_continue_refuses_live_source(live_source: Runtime, primary: bool, dry_run: bool) -> None:
    harness, worker = live_source.started()
    process = live_source.cli(*continue_args(primary, dry_run=dry_run))
    assert process.wait(timeout=30) != 0
    assert alive(harness) and alive(worker)
    assert not (live_source.root / "runtime/spawns/p1/launches/2").exists(), (
        "refusal wrote a launch"
    )
    assert not (live_source.root / "p1.2.pid").exists()
    log = live_source.root / f"cli-{live_source.processes.index(process)}.log"
    assert "still running" in log.read_text()


def test_second_continue_before_first_worker_starts_is_refused(runtime: Runtime) -> None:
    runtime.orphan()
    runtime.env["FAKE_HOLD_WORKER"] = "1"
    first = runtime.cli(*continue_args(False, background=True))
    runtime.pid("p1.worker-gate.pid")
    assert first.wait(timeout=30) == 0
    # The lock moved to launch 2's worker, which has not started its session or recorded itself.
    second = runtime.cli(*continue_args(False, background=True))
    assert second.wait(timeout=30) != 0
    log = (runtime.root / f"cli-{runtime.processes.index(second)}.log").read_text()
    assert "being continued or repaired" in log
    runtime.release("p1.worker-release")
    runtime.started("p1.2")
    assert runtime.row("p1")["launch"] == {"n": 2}
    assert not (runtime.root / "runtime/spawns/p1/launches/3").exists()


def test_primary_continue_after_source_archive(runtime: Runtime) -> None:
    parent = runtime.cli("spawn", "-m", "haiku", "-p", "hold", "--bg")
    assert parent.wait(timeout=30) == 0
    runtime.started()
    runtime.release("p1.exit")
    wait = runtime.cli("spawn", "wait", "p1")
    assert wait.wait(timeout=30) == 0

    archive = runtime.cli(
        "session", "archive", "c1", "--destination", str(runtime.root / "archive"), "--apply"
    )
    assert archive.wait(timeout=30) == 0
    assert not (runtime.root / "runtime/spawns/p1").exists()

    dry_run = runtime.cli("--continue", "c1", "--dry-run")
    assert dry_run.wait(timeout=30) == 0
    assert b" --resume " in (runtime.root / "cli-3.log").read_bytes()

    continued = runtime.cli("--continue", "c1")
    runtime.started("p2")
    runtime.release("p2.exit")
    assert continued.wait(timeout=30) == 0


def test_continue_releases_reused_root_without_signalling(runtime: Runtime) -> None:
    runtime.orphan()
    sleeper = subprocess.Popen(
        [sys.executable, "-c", "import sys; sys.stdin.buffer.read()"],
        stdin=subprocess.PIPE,
        start_new_session=True,
    )
    runtime.processes.append(sleeper)
    runtime.groups.add(sleeper.pid)
    projection = runtime.root / "runtime/spawns/p1/launches/1/process_scopes.json"
    data = json.loads(projection.read_text())
    scope = data["scopes"][0]
    scope["root_pid"] = scope["pgid"] = sleeper.pid
    scope["root_created_at_epoch"] = psutil.Process(sleeper.pid).create_time() - 60
    projection.write_text(json.dumps(data))
    process = runtime.cli(*continue_args(False))
    runtime.started("p1.2")
    runtime.release("p1.2.exit")
    assert process.wait(timeout=30) == 0
    assert alive(sleeper.pid), "reused PID was signalled"
    assert json.loads(projection.read_text())["released"]


def test_detached_session_descendant_survives_sweep(runtime: Runtime) -> None:
    runtime.env["FAKE_DETACHED"] = "1"
    _, worker = runtime.orphan()
    detached = runtime.pid("p1.detached")
    process = runtime.cli(
        "spawn", "--continue", "p1", "-m", "haiku", "-p", "finish", "--no-background"
    )
    runtime.started("p1.2")
    assert not alive(worker)
    assert alive(detached), "setsid tool is explicitly outside containment"
    runtime.release("p1.2.exit")
    assert process.wait(timeout=30) == 0


def test_concurrent_continue_of_dead_source(runtime: Runtime) -> None:
    runtime.orphan()
    # Both follow-ups race for the dead source's lock: one reopens it, the other is refused.
    runtime.env["FAKE_RACE"] = "first"
    first = runtime.cli("spawn", "--continue", "p1", "-m", "haiku", "-p", "hold", "--bg")
    runtime.env["FAKE_RACE"] = "second"
    second = runtime.cli("spawn", "--continue", "p1", "-m", "haiku", "-p", "hold", "--bg")
    codes = sorted(process.wait(timeout=30) for process in (first, second))
    assert codes[0] == 0 and codes[1] != 0
    runtime.started("p1.2")
    assert runtime.row("p1")["launch"] == {"n": 2}
    assert not (runtime.root / "runtime/spawns/p1/launches/3").exists()
