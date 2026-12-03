"""The environment registry's own data invariants."""

from __future__ import annotations

from meridian.env_registry import session_free_env


def test_session_free_env_drops_identity_and_hook_payload_but_keeps_config() -> None:
    env = session_free_env(
        {
            "MERIDIAN_SPAWN_ID": "p9",
            "_MERIDIAN_DEPTH": "2",
            "MERIDIAN_CONTEXT_KB_DIR": "/kb",
            "MERIDIAN_SPAWN_STATUS": "success",
            "MERIDIAN_HOME": "/x",
            "MERIDIAN_CONFIG": "/x/config.toml",
            "MERIDIAN_HOOKS_ENABLED": "false",
            "PATH": "/bin",
        }
    )

    assert env == {
        "MERIDIAN_HOME": "/x",
        "MERIDIAN_CONFIG": "/x/config.toml",
        "MERIDIAN_HOOKS_ENABLED": "false",
        "PATH": "/bin",
    }
