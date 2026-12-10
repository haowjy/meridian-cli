"""Observable recovery output for ``no_route`` through ``plan_retry`` and ``recover_for_sender``."""

from __future__ import annotations

from pathlib import Path
from typing import TYPE_CHECKING, Literal

import pytest

from meridian.lib.core.refs import project_named_scope
from meridian.lib.core.types import SpawnId
from meridian.lib.message.recovery import plan_retry, recover_for_sender
from meridian.lib.message.result import Failed, Receiver, result_json
from meridian.lib.ops.locate import RunTarget
from meridian.lib.state.machine_ids import allocate
from meridian.lib.state.paths import UNSENT_MESSAGES_DIRNAME, resolve_project_runtime_root_for_write
from meridian.lib.state.spawn.model import SpawnRecord

if TYPE_CHECKING:
    from meridian.lib.core.domain import SpawnKind


def _setup_project(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    name: str = "proj",
    chdir: Path | None = None,
) -> tuple[Path, Path]:
    home = tmp_path / "mhome"
    proj = tmp_path / name
    proj.mkdir(parents=True, exist_ok=True)
    monkeypatch.setenv("MERIDIAN_HOME", str(home))
    for var in ("MERIDIAN_SPAWN_ID", "MERIDIAN_CHAT_ID", "MERIDIAN_PROJECT_DIR"):
        monkeypatch.delenv(var, raising=False)
    cwd = chdir if chdir is not None else proj
    cwd.mkdir(parents=True, exist_ok=True)
    monkeypatch.chdir(cwd)
    return proj, resolve_project_runtime_root_for_write(proj)


def _record(spawn_id: str, chat_id: str, *, kind: SpawnKind) -> SpawnRecord:
    return SpawnRecord(
        id=spawn_id,
        chat_id=chat_id,
        status="running",
        kind=kind,
    )


@pytest.mark.parametrize(
    ("kind", "address_chat", "expected_continue"),
    [
        ("child", False, "meridian spawn --continue"),
        ("primary", True, "meridian --continue"),
    ],
    ids=["background", "primary"],
)
def test_no_route_recovery_json_shape_for_background_and_primary(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    kind: Literal["child", "primary"],
    address_chat: bool,
    expected_continue: str,
) -> None:
    proj, root = _setup_project(tmp_path, monkeypatch)
    spawn_id = allocate("p", root)
    chat_id = allocate("c", root)
    ref = chat_id if address_chat else spawn_id
    target = RunTarget(
        SpawnId(spawn_id),
        root,
        proj,
        chat_id=chat_id if address_chat else None,
        occupant=address_chat,
    )
    planned = plan_retry(
        Failed(
            "no_route",
            "socket missing",
            Receiver(address=ref, spawn_id=spawn_id, chat_id=chat_id, machine="box"),
        ),
        target,
        _record(spawn_id, chat_id, kind=kind),
    )

    recovered = recover_for_sender(planned, "hello world", machine=None, prompt_path=None)
    payload = result_json(recovered)

    assert set(payload) == {"ok", "address", "machine", "spawn_id", "chat_id", "error"}
    assert payload["ok"] is False
    error = payload["error"]
    assert isinstance(error, dict)
    assert set(error) == {"kind", "text", "saved_path", "command", "alternative_command"}
    assert error["kind"] == "no_route"
    saved = Path(str(error["saved_path"]))
    assert saved.is_file()
    assert saved.read_text(encoding="utf-8") == "hello world"
    assert error["command"] == f"meridian message {ref} --prompt-file {saved}"
    assert error["alternative_command"] == f"{expected_continue} {ref} --prompt-file {saved}"


def test_no_route_recovery_unclaimed_id_includes_project_and_machine(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    other_cwd = tmp_path / "elsewhere"
    proj, root = _setup_project(tmp_path, monkeypatch, chdir=other_cwd)
    target = RunTarget(SpawnId("p5"), root, proj)
    with project_named_scope(True):
        planned = plan_retry(
            Failed("no_route", "socket missing", Receiver(address="p5", spawn_id="p5")),
            target,
            _record("p5", "c5", kind="child"),
        )

    local = result_json(recover_for_sender(planned, "hello", machine=None, prompt_path=None))
    local_err = local["error"]
    assert isinstance(local_err, dict)
    saved = str(local_err["saved_path"])
    assert local_err["command"] == f"meridian message p5 --prompt-file {saved} -C {proj}"
    assert (
        local_err["alternative_command"]
        == f"meridian spawn --continue p5 --prompt-file {saved} -C {proj}"
    )

    remote = result_json(recover_for_sender(planned, "hello", machine="mini", prompt_path=None))
    remote_err = remote["error"]
    assert isinstance(remote_err, dict)
    remote_saved = str(remote_err["saved_path"])
    assert (
        remote_err["command"]
        == f"meridian message p5 --prompt-file {remote_saved} --machine mini -C {proj}"
    )
    assert (
        remote_err["alternative_command"]
        == f"meridian spawn --continue p5 --prompt-file {remote_saved} --machine mini -C {proj}"
    )


def test_no_route_save_failure_omits_saved_path_and_uses_placeholders(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    proj, root = _setup_project(tmp_path, monkeypatch)
    spawn_id = allocate("p", root)
    chat_id = allocate("c", root)
    # Blocking file at the unsent-messages directory forces a real save failure.
    (root / UNSENT_MESSAGES_DIRNAME).write_text("not a directory", encoding="utf-8")

    planned = plan_retry(
        Failed("no_route", "socket missing", Receiver(address=spawn_id, spawn_id=spawn_id)),
        RunTarget(SpawnId(spawn_id), root, proj),
        _record(spawn_id, chat_id, kind="child"),
    )
    payload = result_json(recover_for_sender(planned, "hello", machine=None, prompt_path=None))
    error = payload["error"]
    assert isinstance(error, dict)
    assert "saved_path" not in error
    assert error["command"] == f"meridian message {spawn_id} '<message>'"
    assert (
        error["alternative_command"] == f"meridian spawn --continue {spawn_id} --prompt '<message>'"
    )
