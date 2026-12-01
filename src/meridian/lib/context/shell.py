"""Give local shell commands a harness-owned session when no launch named one."""

import os
from collections.abc import Generator
from contextlib import contextmanager
from pathlib import Path

from meridian.lib.harness.shell_session import resolve_shell_session


@contextmanager
def shell_session_scope(project_root: Path | None, *, enabled: bool) -> Generator[None]:
    env = os.environ
    if (
        not enabled
        or env.get("MERIDIAN_CHAT_ID", "").strip()
        or env.get("MERIDIAN_SPAWN_ID", "").strip()
    ):
        yield
        return

    session = resolve_shell_session(env, project_root)
    if session is None:
        yield
        return

    spawn_id, chat_id, root = session
    overrides = {
        "MERIDIAN_SPAWN_ID": str(spawn_id),
        "MERIDIAN_CHAT_ID": chat_id,
        "MERIDIAN_PROJECT_DIR": root.as_posix(),
    }
    saved = {key: env.get(key) for key in overrides}
    env.update(overrides)
    try:
        yield
    finally:
        for key, value in saved.items():
            if value is None:
                env.pop(key, None)
            else:
                env[key] = value
