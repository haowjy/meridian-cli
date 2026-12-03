# qa-validated: test-suite-redesign

"""Cross-process locking and concurrent session-reserve tests.

Covers concurrent ID reservation and chat lock release or expiry.
Session CRUD and cleanup flows live in
test_session_store.py.
"""

from __future__ import annotations

from contextlib import nullcontext
from pathlib import Path
from types import SimpleNamespace

import pytest

from meridian.lib.platform import locking
from meridian.lib.state import session_store
from tests.support.fakes import FakeClock
from tests.support.process_race import run_spawn_race_or_skip
from tests.support.state_fixtures import state_root


def _reserve_chat_id_worker(state_root_str: str) -> str:
    runtime_root = Path(state_root_str)
    return session_store.reserve_chat_id(runtime_root)


def test_reserve_chat_id_is_safe_under_concurrency(tmp_path: Path) -> None:
    runtime_root = state_root(tmp_path)
    process_count = 8

    allocated = run_spawn_race_or_skip(
        _reserve_chat_id_worker,
        [(runtime_root.as_posix(),) for _ in range(process_count)],
    )

    allocated = sorted(allocated)
    assert allocated == [f"c{idx}" for idx in range(1, process_count + 1)]


@pytest.mark.parametrize("release", [True, False], ids=["brief-holder", "busy-holder"])
def test_chat_lock_waits_for_a_brief_holder_but_refuses_a_busy_one(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    release: bool,
) -> None:
    runtime_root = state_root(tmp_path)
    lock_path = runtime_root / "sessions" / "c1.lock"
    holder = locking.acquire_file_lock(lock_path, timeout=0)
    clock = FakeClock()
    tried_to_wait = False

    def step(seconds: float) -> None:
        # Called only after the real lock attempt failed.
        nonlocal tried_to_wait
        assert seconds > 0
        tried_to_wait = True
        if release:
            locking.release_file_lock(holder)
        clock.advance(seconds)

    monkeypatch.setattr(locking, "time", SimpleNamespace(monotonic=clock.monotonic, sleep=step))
    outcome = (
        nullcontext()
        if release
        else pytest.raises(session_store.ChatBusyError, match="Chat c1 is held")
    )
    try:
        with outcome, session_store.chat_lock(runtime_root, "c1"):
            pass
        assert tried_to_wait
    finally:
        if not holder.closed:
            locking.release_file_lock(holder)
