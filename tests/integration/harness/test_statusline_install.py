import hashlib
import json
import os
from pathlib import Path

import pytest

from meridian.lib.harness.agy.state import process_dir
from meridian.lib.harness.statusline_identity import resolve_statusline_identity
from meridian.lib.harness.user_settings import read_object_entry
from meridian.lib.statusline.install import (
    get_statusline_statuses,
    install_statuslines,
    uninstall_statuslines,
)


@pytest.fixture
def dirs(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> tuple[Path, Path, Path]:
    home, claude, pi = (tmp_path / name for name in ("home", "claude", "pi"))
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("MERIDIAN_HOME", str(home / ".meridian"))
    monkeypatch.setenv("CLAUDE_CONFIG_DIR", str(claude))
    monkeypatch.setenv("PI_CODING_AGENT_DIR", str(pi))
    return home, claude, pi


@pytest.mark.parametrize("harness", ["claude", "agy"])
@pytest.mark.parametrize("custom", [False, True])
def test_statusline_install_restores_only_managed_entry(
    dirs: tuple[Path, Path, Path], harness: str, custom: bool, monkeypatch: pytest.MonkeyPatch
) -> None:
    home, claude, _ = dirs
    monkeypatch.setenv("PATH", str(home / "bin"))
    root = claude if harness == "claude" else home / ".gemini" / "antigravity-cli"
    root.mkdir(parents=True)
    path = root / "settings.json"
    previous = {"type": "command", "command": "my-own-script", "padding": 1}
    original = '{\n  // keep this comment\n  "other": true'
    if custom:
        original += f',\n  "statusLine": {json.dumps(previous)}'
    original += "\n}\n"
    path.write_text(original)

    assert [r.harness for r in install_statuslines() if r.outcome == "installed"] == [harness]
    installed = next(s for s in get_statusline_statuses() if s.harness == harness)
    assert installed.state == "installed"
    assert installed.has_backup
    assert read_object_entry(path, ("statusLine",)) == (
        True,
        {"type": "command", "command": f"meridian statusline render --harness {harness}"},
    )
    digest = hashlib.sha256(os.fsencode(path.resolve())).hexdigest()
    backup = home / ".meridian" / "statusline" / "backups" / f"{digest}.json"
    expected = {
        "v": 1,
        "settings_path": path.resolve().as_posix(),
        "had_entry": custom,
        "previous": previous if custom else None,
    }
    assert json.loads(backup.read_text()) == expected
    assert install_statuslines([harness])[0].outcome == "already_installed"
    assert json.loads(backup.read_text()) == expected

    (uninstalled,) = uninstall_statuslines([harness])
    assert uninstalled.outcome == ("restored" if custom else "removed")
    assert not backup.exists()
    assert read_object_entry(path, ("statusLine",)) == (custom, previous if custom else None)
    assert read_object_entry(path, ("other",)) == (True, True)
    assert "// keep this comment" in path.read_text()
    if not custom:
        assert path.read_text() == original


def test_statusline_install_explicit_pi_owns_only_its_extension(
    dirs: tuple[Path, Path, Path], monkeypatch: pytest.MonkeyPatch
) -> None:
    home, _, pi = dirs
    monkeypatch.setenv("PATH", str(home / "bin"))
    assert all(r.outcome == "skipped" for r in install_statuslines())
    target = pi / "extensions" / "meridian-statusline.ts"
    assert install_statuslines(["pi"])[0].outcome == "installed"
    assert target.read_text().startswith("// managed by meridian statusline\n")
    assert uninstall_statuslines(["pi"])[0].outcome == "removed"
    assert not target.exists()

    target.write_text("// my extension\n")
    assert install_statuslines(["pi"])[0].outcome == "skipped"
    assert uninstall_statuslines(["pi"])[0].outcome == "skipped"
    assert target.read_text() == "// my extension\n"
    assert {item.harness: item.state for item in get_statusline_statuses()} == {
        "claude": "not_installed",
        "agy": "not_installed",
        "pi": "custom",
        "opencode": "unsupported",
        "codex": "unsupported",
    }


def test_statusline_uninstall_without_backup_and_bad_backup(
    dirs: tuple[Path, Path, Path],
) -> None:
    home, claude, _ = dirs
    assert install_statuslines(["claude"])[0].outcome == "installed"
    path = claude / "settings.json"
    (backup,) = (home / ".meridian" / "statusline" / "backups").glob("*.json")
    data = json.loads(backup.read_text())
    data["settings_path"] = str(claude / "other.json")
    backup.write_text(json.dumps(data))
    (result,) = uninstall_statuslines(["claude"])
    assert result.outcome == "error"
    assert "Invalid statusline backup" in result.detail
    assert get_statusline_statuses()[0].state == "installed"
    backup.unlink()
    assert uninstall_statuslines(["claude"])[0].outcome == "removed"
    assert read_object_entry(path, ("statusLine",)) == (False, None)


def test_statusline_uses_live_agy_process_row(dirs: tuple[Path, Path, Path]) -> None:
    proc = process_dir(os.getpid())
    assert proc is not None
    rows = proc / "rows"
    rows.mkdir(parents=True)
    (rows / "a.json").write_text('{"chat_id": "c1", "spawn_id": "p1", "agent": "tech-lead"}')
    (rows / "b.json").write_text('{"spawn_id": "p2"}')
    os.utime(rows / "a.json", ns=(1, 1))
    os.utime(rows / "b.json", ns=(2, 2))
    pid = os.getpid()
    user_home = dirs[0] / ".meridian"
    assert resolve_statusline_identity("agy", ppid=pid, user_home=user_home, env={}) == ("p2", "")
    assert resolve_statusline_identity(
        "agy", conversation_id="a", ppid=pid, user_home=user_home, env={}
    ) == ("c1", "tech-lead")
    assert resolve_statusline_identity(
        "agy", ppid=pid, user_home=user_home, env={"ANTIGRAVITY_CONVERSATION_ID": "a"}
    ) == ("c1", "tech-lead")
    assert resolve_statusline_identity(
        "agy",
        conversation_id="a",
        ppid=pid,
        user_home=user_home,
        env={
            "MERIDIAN_CHAT_ID": "c2",
            "MERIDIAN_SPAWN_ID": "p3",
            "MERIDIAN_SESSION_AGENT": "reviewer",
        },
    ) == ("c1", "tech-lead")
    assert resolve_statusline_identity(
        "agy",
        ppid=1,
        user_home=user_home,
        env={"MERIDIAN_SPAWN_ID": "p3", "MERIDIAN_SESSION_AGENT": "reviewer"},
    ) == ("p3", "reviewer")
    # A Meridian-launched agy has no row before its first message; the env's chat is an
    # outer session's.
    assert resolve_statusline_identity(
        "agy",
        ppid=1,
        user_home=user_home,
        env={
            "MERIDIAN_CHAT_ID": "c2",
            "_MERIDIAN_AGY_PROJECT": "/repo",
            "_MERIDIAN_AGY_AGENT": "tech-lead",
        },
    ) == ("", "tech-lead")
    assert resolve_statusline_identity(
        "agy", ppid=pid, user_home=user_home, env={"_MERIDIAN_AGY_AGENT": "coder"}
    ) == ("p2", "coder")
    (rows / "a.json").write_text("[malformed")
    assert resolve_statusline_identity(
        "agy", conversation_id="a", ppid=pid, user_home=user_home, env={}
    ) == ("", "")


@pytest.mark.parametrize(
    ("previous", "replacement", "outcome"),
    [("orig", "newer", "skipped"), (None, "mine", "skipped"), ("orig", None, "not_installed")],
)
def test_statusline_uninstall_leaves_user_edits(
    dirs: tuple[Path, Path, Path], previous: str | None, replacement: str | None, outcome: str
) -> None:
    home, claude, _ = dirs
    claude.mkdir()
    path = claude / "settings.json"
    path.write_text(json.dumps({"statusLine": {"command": previous}} if previous else {}))
    assert install_statuslines(["claude"])[0].outcome == "installed"

    edited: dict[str, object] = {"other": True}
    if replacement is not None:
        edited["statusLine"] = {"command": replacement}
    original = json.dumps(edited, indent=4) + "\n"
    path.write_text(original)

    assert uninstall_statuslines(["claude"])[0].outcome == outcome
    assert path.read_text() == original
    assert not list((home / ".meridian" / "statusline" / "backups").glob("*.json"))


def test_statusline_backups_follow_claude_settings_path(
    dirs: tuple[Path, Path, Path], monkeypatch: pytest.MonkeyPatch
) -> None:
    _, claude, _ = dirs
    roots = (claude / "A", claude / "B")
    for root in roots:
        root.mkdir(parents=True)
        (root / "settings.json").write_text(
            json.dumps({"statusLine": {"command": f"{root.name}-orig"}})
        )
        monkeypatch.setenv("CLAUDE_CONFIG_DIR", str(root))
        assert install_statuslines(["claude"])[0].outcome == "installed"

    alias = claude / "alias-for-A"
    alias.mkdir()
    (alias / "settings.json").symlink_to(roots[0] / "settings.json")
    for root, config_dir in zip(roots, (alias, roots[1]), strict=True):
        monkeypatch.setenv("CLAUDE_CONFIG_DIR", str(config_dir))
        assert get_statusline_statuses()[0].has_backup
        assert uninstall_statuslines(["claude"])[0].outcome == "restored"
        assert read_object_entry(root / "settings.json", ("statusLine",)) == (
            True,
            {"command": f"{root.name}-orig"},
        )
