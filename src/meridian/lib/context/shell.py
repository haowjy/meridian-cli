"""Give local shell commands a harness-owned session when no launch named one."""

import os
from collections.abc import Generator
from contextlib import contextmanager

from meridian.lib.harness.plugin_hosted import resolve_shell_session


@contextmanager
def shell_session_scope() -> Generator[None]:
    env = os.environ
    # A message's wake names the spawn's owner, or none; its shell is the sender's.
    if any(
        env.get(name, "").strip()
        for name in ("MERIDIAN_CHAT_ID", "MERIDIAN_SPAWN_ID", "_MERIDIAN_WAKE_LAUNCH")
    ):
        yield
        return

    session = resolve_shell_session(env)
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
