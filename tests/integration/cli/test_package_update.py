"""Boundary tests for launch-time Mars package prep (`primary.auto_update`)."""

from __future__ import annotations

import fcntl
import hashlib
import json
import os
import sys
import time
from collections.abc import Generator
from contextlib import contextmanager
from dataclasses import dataclass, field
from pathlib import Path
from typing import Literal

import pytest

from meridian import __version__
from meridian.cli import package_update
from meridian.cli.invocation import GlobalOptions, invocation_scope
from meridian.cli.output import OutputConfig
from meridian.lib.catalog.mars_cli import host_sync_reason, provided_dir
from meridian.lib.ops.mars import mars_root_report, try_mars_agent_inventory
from meridian.lib.ops.runtime import plan_runtime_authority_for_write
from meridian.lib.state.idle_store import IdleSchedule, IdleState, IdleStore
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn.repository import record_to_stored_state
from meridian.lib.state.user_paths import ensure_project_lifetime_lock
from tests.conftest import posix_only

_STUB_MARS_SCRIPT = """#!/usr/bin/env python3
import json
import os
import sys
from pathlib import Path

cfg = json.loads(Path(os.environ["STUB_MARS_CFG"]).read_text(encoding="utf-8"))
log_path = Path(os.environ["STUB_MARS_LOG"])
args = sys.argv[1:]

if args == ["--version"]:
    print("mars 0.57.0")
    raise SystemExit(0)

# Strip leading --root <dir> if present.
rest = list(args)
root_dir = cfg["project"]
if len(rest) >= 2 and rest[0] == "--root":
    root_dir = rest[1]
    rest = rest[2:]

has_json = "--json" in rest
has_diff = "--diff" in rest
if "list" in rest:
    payload = {
        "root": {"kind": "project", "path": root_dir},
        "agents": [],
        "items": [],
    }
    print(json.dumps(payload))
    raise SystemExit(0)

sub = next((tok for tok in rest if tok in ("sync", "upgrade", "outdated")), "")
with log_path.open("a", encoding="utf-8") as fh:
    fh.write(json.dumps({"sub": sub, "diff": has_diff, "json": has_json}) + "\\n")

key = f"{sub}_diff" if has_diff else sub
spec = cfg.get(key, {})
rc = int(spec.get("rc", 0))
if rc != 0:
    msg = spec.get("error", f"{sub} failed")
    if has_json:
        if "raw_report" in spec:
            print(json.dumps(spec["raw_report"]))
        else:
            print(json.dumps({"error": {"message": msg}}))
    else:
        print(f"error: {msg}", file=sys.stderr)
    raise SystemExit(rc)

if sub == "sync" and not has_diff and spec.get("write_machine_lock", False):
    lock_file = Path(root_dir) / ".mars" / "machine.lock"
    lock_file.parent.mkdir(parents=True, exist_ok=True)
    lock_file.write_text(
        '[dependencies._provided-meridian]\\n'
        f'version = "{os.environ.get("MERIDIAN_VERSION", "")}"\\n'
        f'path = "{cfg["provided_dir"]}"\\n',
        encoding="utf-8",
    )

if has_json:
    report = spec.get("report", {"has_changes": False})
    print(json.dumps(report))
else:
    text = spec.get("output", f"stub {sub} ok")
    if text:
        print(text)
raise SystemExit(0)
"""


@dataclass
class _StubHarness:
    project: Path
    runtime_root: Path
    cfg_path: Path
    log_path: Path
    monkeypatch: pytest.MonkeyPatch
    refresh_spawns: list[tuple[Path, Path]] = field(default_factory=list)
    _held_fds: list[int] = field(default_factory=list)

    def write_outdated_cache(
        self,
        updates: list[dict[str, str]],
        *,
        age_seconds: float = 0.0,
        lock_sha: str | None = None,
    ) -> Path:
        sha = (
            lock_sha
            if lock_sha is not None
            else hashlib.sha256((self.project / "mars.lock").read_bytes()).hexdigest()
        )
        path = self.runtime_root / "mars-outdated-cache.json"
        path.write_text(
            json.dumps(
                {
                    "checked_at": time.time() - age_seconds,
                    "lock_sha256": sha,
                    "updates": updates,
                }
            ),
            encoding="utf-8",
        )
        return path

    def set_mode(self, mode: Literal["off", "sync", "upgrade"]) -> None:
        (self.project / "meridian.toml").write_text(
            f'[project]\nid = "test-package-update"\n[primary]\nauto_update = "{mode}"\n',
            encoding="utf-8",
        )

    def set_machine_lock(self, *, stale: bool) -> None:
        lock_file = self.project / ".mars" / "machine.lock"
        lock_file.parent.mkdir(parents=True, exist_ok=True)
        version = "0.45.0" if stale else __version__
        lock_file.write_text(
            "[dependencies._provided-meridian]\n"
            f'version = "{version}"\n'
            f'path = "{provided_dir().as_posix()}"\n',
            encoding="utf-8",
        )

    def set_mars_behavior(self, **entries: object) -> None:
        payload: dict[str, object] = {
            "project": self.project.as_posix(),
            "provided_dir": provided_dir().as_posix(),
            **entries,
        }
        self.cfg_path.write_text(json.dumps(payload), encoding="utf-8")

    def read_calls(self) -> list[dict[str, object]]:
        if not self.log_path.is_file():
            return []
        lines = [ln for ln in self.log_path.read_text(encoding="utf-8").splitlines() if ln.strip()]
        return [json.loads(ln) for ln in lines]

    def clear_calls(self) -> None:
        if self.log_path.exists():
            self.log_path.unlink()

    def add_open_session(
        self,
        spawn_id: str,
        chat_id: str,
        harness: str,
        *,
        warm: bool | None = True,
        corrupt_idle: bool = False,
    ) -> None:
        spawns_dir = self.runtime_root / "spawns"
        spawn_dir = spawns_dir / spawn_id
        spawn_dir.mkdir(parents=True, exist_ok=True)
        harness_session = f"hs-{spawn_id}"
        stored = record_to_stored_state(
            SpawnRecord(
                id=spawn_id,
                chat_id=chat_id,
                current_chat_id=chat_id,
                status="running",
                harness=harness,
                harness_session_id=harness_session,
            )
        )
        (spawn_dir / "state.json").write_text(stored.model_dump_json() + "\n", encoding="utf-8")
        lock_fd = os.open(
            spawn_dir / "launch.lock",
            os.O_RDWR | os.O_CREAT | os.O_CLOEXEC,
            0o600,
        )
        fcntl.flock(lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        self._held_fds.append(lock_fd)
        lifetime_fd = os.open(
            ensure_project_lifetime_lock(self.runtime_root),
            os.O_RDONLY | os.O_CLOEXEC,
        )
        fcntl.flock(lifetime_fd, fcntl.LOCK_SH | fcntl.LOCK_NB)
        self._held_fds.append(lifetime_fd)

        now_ms = int(time.time() * 1000)
        store = IdleStore()
        if corrupt_idle:
            path = store.path_for(harness, harness_session)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"\xff\xfe{not-json")
        elif warm is not None:
            idle_since = now_ms - 60_000 if warm else now_ms - 4 * 3600 * 1000
            ttl_seconds = 3600 if warm else 300
            state = IdleState(
                harness=harness,
                session=harness_session,
                stretch=1,
                stretch_open=True,
                anchor=1,
                idle_since_ms=idle_since,
                ttl_seconds=ttl_seconds,
                schedule=IdleSchedule(),
                updated_at_ms=now_ms,
            )
            store.mutate(harness, harness_session, lambda _cur: (state, None))

    def run_prep(
        self,
        *,
        answer: str | None = None,
        timeout: bool = False,
        terminal: bool = True,
        placed_by_agent: bool = False,
    ) -> tuple[package_update.LaunchPackagePrep, str]:
        stderr_path = self.project.parent / "stderr.log"
        r_fd: int | None = None
        w_fd: int | None = None
        stdin_file = None
        with (
            self.monkeypatch.context() as mp,
            stderr_path.open("w+", encoding="utf-8") as stderr_file,
        ):
            mp.setattr(package_update, "is_terminal", lambda: terminal)
            mp.setattr(package_update, "placed_by_session", lambda _opts: placed_by_agent)
            mp.setattr(sys, "stderr", stderr_file)
            try:
                if timeout:
                    mp.setattr(package_update.select, "select", lambda *_a, **_kw: ([], [], []))
                elif answer is not None:
                    r_fd, w_fd = os.pipe()
                    os.write(w_fd, answer.encode("utf-8"))
                    os.close(w_fd)
                    w_fd = None
                    stdin_file = os.fdopen(r_fd, "r", encoding="utf-8")
                    r_fd = None
                    mp.setattr(sys, "stdin", stdin_file)
                with invocation_scope(GlobalOptions(output=OutputConfig(format="text"))):
                    prep = package_update.prepare_launch_packages(self.project)
            finally:
                if stdin_file is not None:
                    stdin_file.close()
                if w_fd is not None:
                    os.close(w_fd)
                if r_fd is not None:
                    os.close(r_fd)
            stderr_file.flush()
            stderr_file.seek(0)
            stderr_text = stderr_file.read()
        return prep, stderr_text

    def close(self) -> None:
        for fd in self._held_fds:
            os.close(fd)
        self._held_fds.clear()


@contextmanager
def _stub_env(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Generator[_StubHarness]:
    project = tmp_path / "project"
    project.mkdir(parents=True)
    (project / "meridian.toml").write_text(
        '[project]\nid = "test-package-update"\n[primary]\nauto_update = "sync"\n',
        encoding="utf-8",
    )
    (project / "mars.toml").write_text("[settings]\n", encoding="utf-8")
    (project / "mars.lock").write_text("version = 1\n", encoding="utf-8")

    meridian_home = tmp_path / "meridian-home"
    meridian_home.mkdir()
    monkeypatch.setenv("MERIDIAN_HOME", meridian_home.as_posix())
    monkeypatch.setenv("HOME", (tmp_path / "home").as_posix())
    monkeypatch.delenv("MERIDIAN_PROJECT_DIR", raising=False)
    monkeypatch.delenv("MERIDIAN_PROJECT_ID", raising=False)
    monkeypatch.delenv("MERIDIAN_STATE_ROOT", raising=False)
    monkeypatch.delenv("MERIDIAN_CHAT_ID", raising=False)
    monkeypatch.delenv("MERIDIAN_SPAWN_ID", raising=False)
    (tmp_path / "home").mkdir()

    stub_bin = tmp_path / "bin" / "mars"
    stub_bin.parent.mkdir(parents=True)
    stub_bin.write_text(_STUB_MARS_SCRIPT, encoding="utf-8")
    stub_bin.chmod(0o755)

    cfg_path = tmp_path / "stub-mars-cfg.json"
    log_path = tmp_path / "stub-mars-log.jsonl"
    monkeypatch.setenv("STUB_MARS_CFG", cfg_path.as_posix())
    monkeypatch.setenv("STUB_MARS_LOG", log_path.as_posix())

    import meridian.lib.mars_launch as mars_launch

    orig_installed = mars_launch.installed_executable
    monkeypatch.setattr(
        mars_launch,
        "installed_executable",
        lambda name: stub_bin.as_posix() if name == "mars" else orig_installed(name),
    )
    runtime_root = plan_runtime_authority_for_write(project).runtime_root
    assert runtime_root is not None
    runtime_root.mkdir(parents=True, exist_ok=True)

    refresh_spawns: list[tuple[Path, Path]] = []
    # Never spawn detached background refresh workers during unit/integration tests.
    monkeypatch.setattr(
        package_update,
        "_spawn_outdated_refresh",
        lambda root, cache_path: refresh_spawns.append((root, cache_path)),
    )

    harness = _StubHarness(
        project=project,
        runtime_root=runtime_root,
        cfg_path=cfg_path,
        log_path=log_path,
        monkeypatch=monkeypatch,
        refresh_spawns=refresh_spawns,
    )
    harness.set_mode("sync")
    harness.set_machine_lock(stale=False)
    harness.set_mars_behavior()
    try:
        yield harness
    finally:
        harness.close()


_PINNED_REPORT = {"has_changes": True, "updated": 1}
_CACHED_OFFER_V2 = [{"name": "pkg-a", "locked": "0.1.0", "updateable": "0.2.0"}]
_CACHED_OFFER_V3 = [{"name": "pkg-a", "locked": "0.1.0", "updateable": "0.3.0"}]


@pytest.mark.integration
@posix_only
@pytest.mark.parametrize("session_state", ["none", "cold", "warm"])
@pytest.mark.parametrize("host_sync_due", [False, True])
def test_off_mode_matrix(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    session_state: Literal["none", "cold", "warm"],
    host_sync_due: bool,
) -> None:
    with _stub_env(tmp_path, monkeypatch) as env:
        env.set_mode("off")
        env.set_machine_lock(stale=host_sync_due)
        env.set_mars_behavior(sync={"write_machine_lock": True})
        if session_state == "cold":
            env.add_open_session("p1", "c1", "agy", warm=False)
        elif session_state == "warm":
            env.add_open_session("p1", "c1", "agy", warm=True)

        prep, stderr = env.run_prep()
        assert prep.host_sync_handled is True
        calls = env.read_calls()
        if not host_sync_due:
            assert calls == []
            assert stderr == ""
        else:
            assert calls == [{"sub": "sync", "diff": False, "json": False}]
            assert "syncing Mars packages" in stderr
            assert "Install before launching?" not in stderr
            if session_state == "warm":
                assert "Antigravity c1" in stderr
                assert "re-sends its whole conversation once" in stderr
            else:
                assert "Antigravity c1" not in stderr


@pytest.mark.integration
@posix_only
@pytest.mark.parametrize("session_state", ["none", "cold", "warm_agy", "warm_claude"])
@pytest.mark.parametrize("host_sync_due", [False, True])
def test_sync_mode_matrix(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    session_state: Literal["none", "cold", "warm_agy", "warm_claude"],
    host_sync_due: bool,
) -> None:
    with _stub_env(tmp_path, monkeypatch) as env:
        env.set_mode("sync")
        env.set_machine_lock(stale=host_sync_due)
        env.set_mars_behavior(
            sync_diff={"report": _PINNED_REPORT},
            sync={"report": _PINNED_REPORT, "write_machine_lock": True},
        )
        if session_state == "cold":
            env.add_open_session("p1", "c1", "agy", warm=False)
        elif session_state == "warm_agy":
            env.add_open_session("p1", "c1", "agy", warm=True)
        elif session_state == "warm_claude":
            env.add_open_session("p1", "c1", "claude", warm=True)

        prep, stderr = env.run_prep(answer="n\n")
        assert prep.host_sync_handled is True
        calls = env.read_calls()

        if host_sync_due:
            # Mandatory host sync runs once without asking, never overruled by a prompt.
            assert calls == [{"sub": "sync", "diff": False, "json": False}]
            assert "Install before launching?" not in stderr
            if session_state == "warm_agy":
                assert "Antigravity c1" in stderr
            else:
                assert "re-sends its whole conversation once" not in stderr
            return

        if session_state in ("none", "cold"):
            # B2: Single direct `mars sync --json` call, zero `--diff` preview.
            assert calls == [{"sub": "sync", "diff": False, "json": True}]
            assert "Synced Mars packages" in stderr
            assert "Install before launching?" not in stderr
        else:
            # Warm open session (any app): preview then prompt; `n` makes no write.
            assert calls == [{"sub": "sync", "diff": True, "json": True}]
            assert "Install before launching? [Y/n]" in stderr
            if session_state == "warm_agy":
                assert "Antigravity c1" in stderr
                assert "re-sends its whole conversation once" in stderr
            else:
                assert "Claude Code c1 — keeps its cache" in stderr


@pytest.mark.integration
@posix_only
@pytest.mark.parametrize("session_state", ["none", "cold", "warm"])
@pytest.mark.parametrize("host_sync_due", [False, True])
def test_upgrade_mode_matrix(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    session_state: Literal["none", "cold", "warm"],
    host_sync_due: bool,
) -> None:
    with _stub_env(tmp_path, monkeypatch) as env:
        env.set_mode("upgrade")
        env.set_machine_lock(stale=host_sync_due)
        env.write_outdated_cache(_CACHED_OFFER_V2)
        env.set_mars_behavior(
            sync={"write_machine_lock": True},
            sync_diff={"report": {"has_changes": False}},
            upgrade={},
        )
        if session_state == "cold":
            env.add_open_session("p1", "c1", "agy", warm=False)
        elif session_state == "warm":
            env.add_open_session("p1", "c1", "agy", warm=True)

        prep, stderr = env.run_prep(answer="y\n")
        assert prep.host_sync_handled is True
        calls = env.read_calls()

        # Upgrade mode never runs live `mars upgrade --diff` before asking.
        assert env.refresh_spawns == []
        if host_sync_due:
            # Mandatory host sync runs first without asking, then prompts from fresh cache.
            assert calls == [
                {"sub": "sync", "diff": False, "json": False},
                {"sub": "upgrade", "diff": False, "json": False},
            ]
            assert "syncing Mars packages" in stderr
            assert "n = sync without upgrading" not in stderr
        else:
            assert calls == [
                {"sub": "sync", "diff": True, "json": True},
                {"sub": "upgrade", "diff": False, "json": False},
            ]
        assert "Upgrade before launching? [Y/n]" in stderr
        assert "pkg-a 0.1.0 → 0.2.0" in stderr


@pytest.mark.integration
@posix_only
@pytest.mark.parametrize("cache_state", ["missing", "stale", "lock_mismatch"])
@pytest.mark.parametrize("session_state", ["none", "warm"])
def test_upgrade_mode_missing_or_stale_cache_refreshes_without_asking(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    cache_state: Literal["missing", "stale", "lock_mismatch"],
    session_state: Literal["none", "warm"],
) -> None:
    with _stub_env(tmp_path, monkeypatch) as env:
        env.set_mode("upgrade")
        if cache_state == "stale":
            env.write_outdated_cache(_CACHED_OFFER_V2, age_seconds=7200.0)
        elif cache_state == "lock_mismatch":
            env.write_outdated_cache(_CACHED_OFFER_V2, lock_sha="0" * 64)
        if session_state == "warm":
            env.add_open_session("p1", "c1", "agy", warm=True)
        env.set_mars_behavior(
            sync_diff={"report": _PINNED_REPORT},
            sync={"report": _PINNED_REPORT},
        )

        prep, stderr = env.run_prep(answer="n\n")
        assert prep.host_sync_handled is True
        assert len(env.refresh_spawns) == 1
        assert "Upgrade before launching?" not in stderr
        assert all(call["sub"] != "upgrade" for call in env.read_calls())

        # Pinned changes still follow the warm-session rule.
        if session_state == "none":
            assert env.read_calls() == [{"sub": "sync", "diff": False, "json": True}]
            assert "Synced Mars packages" in stderr
            assert "Install before launching?" not in stderr
        else:
            assert env.read_calls() == [{"sub": "sync", "diff": True, "json": True}]
            assert "Install before launching? [Y/n]" in stderr


@pytest.mark.integration
@posix_only
def test_offline_host_sync_fails_once_without_inventory_double_sync(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    with _stub_env(tmp_path, monkeypatch) as env:
        env.set_mode("upgrade")
        env.set_machine_lock(stale=True)
        env.set_mars_behavior(sync={"rc": 3, "error": "network unreachable"})

        prep, stderr = env.run_prep()
        assert prep.host_sync_handled is True
        # Only one sync attempt; upgrade check skipped because mandatory sync failed.
        assert env.read_calls() == [{"sub": "sync", "diff": False, "json": False}]
        assert "mars sync did not finish" in stderr

        # Launch pipeline uses `sync_if_stale=not prep.host_sync_handled` -> zero second syncs.
        inv = try_mars_agent_inventory(env.project, sync_if_stale=not prep.host_sync_handled)
        assert inv is not None
        assert env.read_calls() == [{"sub": "sync", "diff": False, "json": False}]


@pytest.mark.integration
@posix_only
@pytest.mark.parametrize(
    ("terminal", "placed_by_agent"),
    [(False, False), (True, True)],
    ids=["non-terminal", "agent-placed"],
)
def test_non_interactive_launches_defer_host_sync_to_inventory(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    terminal: bool,
    placed_by_agent: bool,
) -> None:
    with _stub_env(tmp_path, monkeypatch) as env:
        env.set_mode("sync")
        env.set_machine_lock(stale=True)
        env.set_mars_behavior(sync={"report": {"has_changes": False}, "write_machine_lock": True})

        prep, stderr = env.run_prep(terminal=terminal, placed_by_agent=placed_by_agent)
        assert prep.host_sync_handled is False
        assert stderr == ""
        assert env.read_calls() == []

        # Inventory-time host sync still runs once when prep declined ownership.
        root = mars_root_report(env.project).root
        assert root is not None
        assert host_sync_reason(root, builtin_agents="all") is not None
        inv = try_mars_agent_inventory(env.project, sync_if_stale=not prep.host_sync_handled)
        assert inv is not None
        assert env.read_calls() == [{"sub": "sync", "diff": False, "json": True}]


@pytest.mark.integration
@posix_only
def test_declined_upgrade_suppressed_for_24h_until_newer_or_lock_change(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    with _stub_env(tmp_path, monkeypatch) as env:
        env.set_mode("upgrade")
        env.write_outdated_cache(_CACHED_OFFER_V2)
        env.set_mars_behavior(
            sync_diff={"report": _PINNED_REPORT},
            sync={},
        )

        # Answering `s` syncs pinned only and remembers the declined offer.
        _prep, stderr = env.run_prep(answer="s\n")
        assert "[Y/s/n]" in stderr
        assert env.read_calls()[-1] == {"sub": "sync", "diff": False, "json": False}

        # Next launch suppresses the same 0.2.0 offer (no upgrade prompt) and syncs directly.
        env.clear_calls()
        env.set_mars_behavior(sync={"report": {"has_changes": False}})
        _prep, stderr = env.run_prep()
        assert "Upgrade before launching?" not in stderr
        assert env.read_calls() == [{"sub": "sync", "diff": False, "json": True}]

        # A newer version (0.3.0) asks immediately.
        env.clear_calls()
        env.write_outdated_cache(_CACHED_OFFER_V3)
        env.set_mars_behavior(sync_diff={"report": {"has_changes": False}})
        _prep, stderr = env.run_prep(timeout=True)
        assert "pkg-a 0.1.0 → 0.3.0" in stderr
        assert "No answer, so nothing was changed" in stderr

        # Changing mars.lock clears the declined record even for 0.3.0 once cache matches new lock.
        (env.project / "mars.lock").write_text("version = 1\n# changed\n", encoding="utf-8")
        cache_path = env.write_outdated_cache(_CACHED_OFFER_V3)
        _prep, stderr = env.run_prep(answer="n\n")
        assert "Upgrade before launching?" in stderr

        # Saying yes when `mars upgrade` succeeds without changing mars.lock clears stale cache.
        (env.runtime_root / "mars-declined-upgrade.json").unlink()
        env.set_mars_behavior(sync_diff={"report": {"has_changes": False}}, upgrade={})
        _prep, stderr = env.run_prep(answer="y\n")
        assert "Upgrade before launching?" in stderr
        assert not cache_path.exists()


@pytest.mark.integration
@posix_only
def test_corrupt_idle_is_treated_as_warm_and_cached_outdated_shows_line(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    with _stub_env(tmp_path, monkeypatch) as env:
        env.set_mode("sync")
        env.add_open_session("p1", "c1", "claude", corrupt_idle=True)
        lock_sha = hashlib.sha256((env.project / "mars.lock").read_bytes()).hexdigest()
        (env.runtime_root / "mars-outdated-cache.json").write_text(
            json.dumps(
                {
                    "checked_at": time.time(),
                    "lock_sha256": lock_sha,
                    "updates": [{"name": "pkg-a", "locked": "0.1.0", "updateable": "0.2.0"}],
                }
            ),
            encoding="utf-8",
        )
        # Corrupt declined-upgrade JSON with non-UTF-8 bytes does not crash reads.
        (env.runtime_root / "mars-declined-upgrade.json").write_bytes(b"\xff\xfe\x00")
        env.set_mars_behavior(sync_diff={"report": _PINNED_REPORT})

        _prep, stderr = env.run_prep(answer="n\n")
        assert "Install before launching? [Y/n]" in stderr
        assert "Newer version available: pkg-a 0.1.0 → 0.2.0." in stderr
        assert "Claude Code c1" in stderr


@pytest.mark.integration
@posix_only
def test_direct_sync_reports_error_diagnostics_and_stays_silent_on_noop(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    with _stub_env(tmp_path, monkeypatch) as env:
        env.set_mode("sync")
        env.set_mars_behavior(sync={"report": {"has_changes": False}})
        prep, stderr = env.run_prep()
        assert prep.host_sync_handled is True
        assert env.read_calls() == [{"sub": "sync", "diff": False, "json": True}]
        assert stderr == ""

        env.clear_calls()
        env.set_mars_behavior(
            sync={
                "rc": 3,
                "raw_report": {
                    "ok": False,
                    "diagnostics": [
                        {"level": "warning", "message": "ignored warning"},
                        {"level": "error", "message": "target `.claude`: Permission denied"},
                    ],
                },
            }
        )
        prep, stderr = env.run_prep()
        assert prep.host_sync_handled is True
        assert "target `.claude`: Permission denied" in stderr
        assert "exit code 3" not in stderr


@pytest.mark.integration
@posix_only
@pytest.mark.parametrize("session_state", ["none", "warm"])
def test_upgrade_mode_filters_pinned_moves_from_cached_offers(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    session_state: Literal["none", "warm"],
) -> None:
    pinned_move = {
        "has_changes": True,
        "updated": 1,
        "dependencies_moved": [{"name": "pkg-a", "from": "0.1.0", "to": "0.2.0"}],
    }
    with _stub_env(tmp_path, monkeypatch) as env:
        env.set_mode("upgrade")
        env.write_outdated_cache(_CACHED_OFFER_V2)
        if session_state == "warm":
            env.add_open_session("p1", "c1", "agy", warm=True)
        env.set_mars_behavior(sync_diff={"report": pinned_move}, sync={"report": pinned_move})

        prep, stderr = env.run_prep(answer="n\n")
        assert prep.host_sync_handled is True
        assert "Upgrade before launching?" not in stderr
        assert "Mars package updates" not in stderr
        if session_state == "none":
            assert env.read_calls() == [
                {"sub": "sync", "diff": True, "json": True},
                {"sub": "sync", "diff": False, "json": True},
            ]
            assert "Synced Mars packages" in stderr
            assert "pkg-a 0.1.0 → 0.2.0" in stderr
        else:
            assert env.read_calls() == [{"sub": "sync", "diff": True, "json": True}]
            assert "Install before launching? [Y/n]" in stderr
            assert "pkg-a 0.1.0 → 0.2.0" in stderr

        # When another package is still genuinely optional, only it stays in the upgrade list.
        env.clear_calls()
        env.write_outdated_cache(
            [
                {"name": "pkg-a", "locked": "0.1.0", "updateable": "0.2.0"},
                {"name": "pkg-b", "locked": "1.0.0", "updateable": "1.1.0"},
            ]
        )
        _prep, stderr = env.run_prep(answer="n\n")
        assert "Upgrade before launching? [Y/s/n]" in stderr
        assert "pkg-a 0.1.0 → 0.2.0" in stderr
        updates_section = stderr.split("Mars package updates", 1)[1]
        assert "pkg-b 1.0.0 → 1.1.0" in updates_section
        assert "pkg-a" not in updates_section


@pytest.mark.integration
@posix_only
def test_upgrade_mode_reports_sync_diff_failure_instead_of_prompting(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    with _stub_env(tmp_path, monkeypatch) as env:
        env.set_mode("upgrade")
        env.write_outdated_cache(_CACHED_OFFER_V2)
        env.set_mars_behavior(sync_diff={"rc": 2, "error": "invalid mars.toml"})

        prep, stderr = env.run_prep(answer="y\n")
        assert prep.host_sync_handled is True
        assert env.read_calls() == [{"sub": "sync", "diff": True, "json": True}]
        assert "mars sync did not finish (invalid mars.toml). The launch goes on." in stderr
        assert "Upgrade before launching?" not in stderr
