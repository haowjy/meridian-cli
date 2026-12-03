"""Managed Pi launches use assigned native keys, never newest-file discovery."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from meridian.lib.harness.registry import HarnessRegistry
from meridian.lib.launch.process.runner import run_harness_process
from meridian.lib.launch.request import (
    SessionRequest,
)
from meridian.lib.state import session_store
from tests.support.launch import install_pi_shim, pi_launch_context


def assert_prebound(root: Path, chat_id: str) -> tuple[str, Path]:
    argv = (root.parent / "argv").read_text().splitlines()
    native_id = argv[argv.index("--session-id") + 1]
    store = Path(argv[argv.index("--session-dir") + 1])
    record = session_store.chat_record(root / ".meridian", chat_id)
    assert record is not None
    assert record.harness_session_id == native_id
    assert record.native_store == str(store)
    at_exec = [
        json.loads(line) for line in (root.parent / "binding-at-exec").read_text().splitlines()
    ]
    assert any(
        event.get("harness_session_id") == native_id and event.get("native_store") == str(store)
        for event in at_exec
    )
    return native_id, store


@pytest.mark.parametrize(
    ("fork", "behavior"),
    [(False, "ok"), (False, "mismatch"), (True, "ok"), (True, "wrong-parent")],
)
def test_resume_and_fork_use_verified_absolute_source(
    pi_runtime: Path,
    fork: bool,
    behavior: str,
) -> None:
    root = pi_runtime
    install_pi_shim(root)
    first_context = pi_launch_context(root)
    first = run_harness_process(
        first_context,
        HarnessRegistry.with_defaults(),
        prepared=first_context.prepared,
    )
    assert first.chat_id is not None
    native_id, store = assert_prebound(root, first.chat_id)
    before = session_store.chat_record(root / ".meridian", first.chat_id)
    source = store / f"1_{native_id}.jsonl"
    install_pi_shim(root, behavior=behavior)
    resumed_context = pi_launch_context(
        root,
        session=SessionRequest(
            requested_harness_session_id=native_id,
            continue_chat_id=first.chat_id,
            source_native_store=str(store),
            continue_fork=fork,
            primary_session_mode="fork" if fork else "resume",
        ),
    )
    outcome = run_harness_process(
        resumed_context,
        HarnessRegistry.with_defaults(),
        prepared=resumed_context.prepared,
    )
    argv = (root.parent / "argv").read_text().splitlines()
    assert argv[argv.index("--fork" if fork else "--session") + 1] == str(source)
    assert native_id not in argv
    if fork:
        assert outcome.chat_id != first.chat_id
        assert outcome.chat_id is not None
        new_id, _ = assert_prebound(root, outcome.chat_id)
        assert new_id != native_id
    else:
        assert "--session-id" not in argv
    after = session_store.chat_record(root / ".meridian", first.chat_id)
    assert before is not None and after is not None
    assert (after.harness_session_id, after.native_store) == (
        before.harness_session_id,
        before.native_store,
    )
    assert outcome.exit_code == (
        1 if behavior == "mismatch" or (fork and behavior == "wrong-parent") else 0
    )
