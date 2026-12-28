"""The profile the agy hook injects repeats what Mars writes into ``.agy/agents/<name>.md``.

Mars owns how skills appear there (``compiler/agents/lower.rs``): a flat list is all ``load``,
duplicates are dropped, a skill in both lists is loaded, and a loaded skill's text is in the file.
The hook rebuilds it in Python from the profile Mars resolves, so the pinned Mars's own agy
output is the oracle.
"""

from __future__ import annotations

import os
import subprocess
from pathlib import Path
from typing import TYPE_CHECKING

from meridian.lib.harness.agy.billing_fallback import billing_fallback
from meridian.lib.mars_launch import resolve_mars_executable

if TYPE_CHECKING:
    import pytest

_AGENTS = {
    "structured": "skills:\n  load: [a, b, a]\n  available: [b, c, c]\n",
    "flat": "skills: [c, a, c]\n",
}


def _package(root: Path) -> None:
    for skill in ("a", "b", "c"):
        skill_dir = root / "skills" / skill
        skill_dir.mkdir(parents=True)
        (skill_dir / "SKILL.md").write_text(
            f"---\nname: {skill}\ndescription: skill {skill}\n---\nbody\n", encoding="utf-8"
        )
    (root / "agents").mkdir()
    for name, skills in _AGENTS.items():
        (root / "agents" / f"{name}.md").write_text(
            f"---\nname: {name}\n{skills}---\n\n{name} body.\n\nSecond paragraph.\n",
            encoding="utf-8",
        )
    (root / "mars.toml").write_text(
        '[package]\nschema = 1\nname = "parity"\nversion = "0.1.0"\ndescription = "d"\n',
        encoding="utf-8",
    )


def test_profile_block_matches_mars_agy_agent_body(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    executable = resolve_mars_executable()
    assert executable is not None
    home = tmp_path / "home"
    monkeypatch.setenv("HOME", home.as_posix())
    monkeypatch.setenv("MERIDIAN_HOME", (home / ".meridian").as_posix())
    env = {key: value for key, value in os.environ.items() if not key.startswith("MERIDIAN_")}
    _package(tmp_path / "package")
    project = tmp_path / "project"
    project.mkdir()

    def mars(*args: str) -> None:
        done = subprocess.run(
            [executable, *args],
            cwd=project,
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        assert done.returncode == 0, done.stderr

    mars("init")
    with (project / "mars.toml").open("a", encoding="utf-8") as config:
        config.write('\n[settings]\ntargets = [".agy"]\n')
    mars("add", (tmp_path / "package").as_posix())

    for name in _AGENTS:
        written = (project / ".agy" / "agents" / f"{name}.md").read_text(encoding="utf-8")
        oracle = written.split("\n---\n", 1)[1].strip()
        fallback = billing_fallback(False)
        assert fallback is not None
        block = fallback.profile_block(project, name)
        assert block is not None
        # The heading and the "you are running as" line come first; the rest is the file's body.
        assert block.split("\n\n", 2)[2] == oracle
