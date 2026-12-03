# qa-validated: test-suite-redesign
"""Config get/set/reset operations and precedence resolution tests."""

import tomllib
from pathlib import Path
from threading import Event, Thread

import pytest

import meridian.lib.ops.config as config_module
from meridian.lib.config.loader import load_config
from meridian.lib.config.preserving_edit import project_config_lock_path
from meridian.lib.ops.config import (
    ConfigGetInput,
    ConfigInitInput,
    ConfigResetInput,
    ConfigSetInput,
    ConfigShowInput,
    config_get_sync,
    config_init_sync,
    config_reset_sync,
    config_set_sync,
    config_show_sync,
)
from meridian.lib.platform import locking
from tests.support.state_fixtures import lock_contention_observer


def test_config_set_and_identity_creation_share_one_transaction(
    tmp_path: Path, project_root: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    config_path = project_root / "meridian.toml"
    config_path.write_text("[defaults]\nmax_depth = 4\n", encoding="utf-8")

    config_edit_entered = Event()
    release_config_edit = Event()
    identity_contended = Event()
    identity_ids: list[str | None] = []
    failures: list[BaseException] = []
    original_set_scalar_option = config_module.set_scalar_option

    def pause_config_edit(*args: object, **kwargs: object):
        config_edit_entered.set()
        if not release_config_edit.wait(timeout=5):
            raise TimeoutError("test did not release config edit")
        return original_set_scalar_option(*args, **kwargs)  # pyright: ignore[reportArgumentType]

    monkeypatch.setattr(config_module, "set_scalar_option", pause_config_edit)

    def set_config() -> None:
        try:
            config_set_sync(
                ConfigSetInput(
                    project_root=project_root.as_posix(),
                    key="defaults.max_depth",
                    value="9",
                )
            )
        except BaseException as exc:
            failures.append(exc)

    def create_identity() -> None:
        try:
            from meridian.lib.state.project_identity import ensure_project_identity

            identity_ids.append(ensure_project_identity(project_root).id)
        except BaseException as exc:
            failures.append(exc)

    config_thread = Thread(target=set_config)
    identity_thread = Thread(target=create_identity)
    config_thread.start()
    try:
        assert config_edit_entered.wait(timeout=5)
        lock_path = project_config_lock_path(project_root, tmp_path / "user-home")
        monkeypatch.setattr(
            locking,
            "_acquire_blocking",
            lock_contention_observer(lock_path, identity_contended.set),
        )
        identity_thread.start()
        assert identity_contended.wait(timeout=5), failures
    finally:
        release_config_edit.set()
        config_thread.join(timeout=5)
        if identity_thread.ident is not None:
            identity_thread.join(timeout=5)

    assert not config_thread.is_alive()
    assert not identity_thread.is_alive()
    assert failures == []
    payload = tomllib.loads(config_path.read_text(encoding="utf-8"))
    assert payload["defaults"]["max_depth"] == 9
    assert payload["project"]["id"] == identity_ids[0]


def test_config_get_text_stays_one_line_for_unminted_project(project_root: Path) -> None:
    (project_root / "meridian.toml").write_text("[defaults]\nmax_depth = 3\n", encoding="utf-8")

    result = config_get_sync(
        ConfigGetInput(project_root=project_root.as_posix(), key="defaults.max_depth")
    )

    assert result.format_text() == "defaults.max_depth: 3 [source: file]"
    assert "project_identity" not in result.model_dump()


@pytest.mark.parametrize(
    (
        "project_toml",
        "local_toml",
        "user_toml",
        "env",
        "key",
        "expected_value",
        "expected_source",
        "expected_env_var",
    ),
    [
        (
            '[primary]\nagent = "reviewer"\n',
            None,
            '[primary]\nagent = "coder"\n',
            {},
            "primary.agent",
            "reviewer",
            "file",
            None,
        ),
        (
            '[primary]\nagent = "reviewer"\n',
            None,
            '[primary]\nagent = "coder"\n',
            {"MERIDIAN_AGENT": "planner"},
            "primary.agent",
            "planner",
            "env var",
            "MERIDIAN_AGENT",
        ),
        (
            None,
            None,
            '[primary]\nagent = "reviewer"\n',
            {},
            "primary.agent",
            "reviewer",
            "user-config",
            None,
        ),
        (
            '[primary]\nagent = "reviewer"\n',
            '[primary]\nagent = "coder"\n',
            None,
            {},
            "primary.agent",
            "coder",
            "file",
            None,
        ),
        (
            None,
            None,
            None,
            {
                "MERIDIAN_DEFAULT_WAIT_YIELD_SECONDS": "120",
                "MERIDIAN_MIN_WAIT_YIELD_SECONDS": "45",
            },
            "spawn.default_wait_yield_seconds",
            120.0,
            "env var",
            "MERIDIAN_DEFAULT_WAIT_YIELD_SECONDS",
        ),
    ],
    ids=[
        "project-over-user",
        "env-over-project",
        "env-selected-user-config",
        "local-over-project",
        "default-wait-env",
    ],
)
def test_config_show_get_and_loader_report_same_winning_source(
    tmp_path: Path,
    project_root: Path,
    monkeypatch: pytest.MonkeyPatch,
    project_toml: str | None,
    local_toml: str | None,
    user_toml: str | None,
    env: dict[str, str],
    key: str,
    expected_value: object,
    expected_source: str,
    expected_env_var: str | None,
) -> None:
    if project_toml is not None:
        (project_root / "meridian.toml").write_text(project_toml, encoding="utf-8")
    if local_toml is not None:
        (project_root / "meridian.local.toml").write_text(local_toml, encoding="utf-8")
    if user_toml is not None:
        user_config = tmp_path / "user-config.toml"
        user_config.write_text(user_toml, encoding="utf-8")
        monkeypatch.setenv("MERIDIAN_CONFIG", user_config.as_posix())
    for env_var, value in env.items():
        monkeypatch.setenv(env_var, value)

    shown = config_show_sync(ConfigShowInput(project_root=project_root.as_posix()))
    gotten = config_get_sync(ConfigGetInput(project_root=project_root.as_posix(), key=key))
    shown_value = next(item for item in shown.values if item.key == key)

    assert shown_value.value == expected_value
    assert shown_value.source == expected_source
    assert shown_value.env_var == expected_env_var
    assert gotten.key == key
    assert gotten.value == expected_value
    assert gotten.source == expected_source
    assert gotten.env_var == expected_env_var
    loaded = load_config(project_root)
    if key == "primary.agent":
        assert loaded.primary.agent == expected_value


def test_config_set_preserves_dynamic_sections_comments_and_unknown_content(
    project_root: Path,
) -> None:
    config_path = project_root / "meridian.toml"
    original = (
        "# top-level comment\n"
        "[primary]\n"
        'agent = "reviewer" # inline comment\n'
        "\n"
        "[context.work]\n"
        'source = "git"\n'
        'remote = "https://example.com/work.git"\n'
        "\n"
        "[workspace.docs]\n"
        'path = "./docs"\n'
        "\n"
        "[custom_agents.reviewer]\n"
        'model = "gpt55"\n'
        "\n"
        "[custom]\n"
        'value = "keep-me"\n'
        "\n"
        "[[hooks]]\n"
        'event = "spawn.started"\n'
        'run = "echo hi"\n'
    )
    config_path.write_text(original, encoding="utf-8")

    result = config_set_sync(
        ConfigSetInput(
            project_root=project_root.as_posix(),
            key="primary.agent",
            value="coder",
        )
    )

    updated = config_path.read_text(encoding="utf-8")

    assert result.key == "primary.agent"
    assert result.value == "coder"
    assert "# top-level comment" in updated
    assert 'agent = "coder" # inline comment' in updated
    assert "[context.work]" in updated
    assert 'remote = "https://example.com/work.git"' in updated
    assert "[workspace.docs]" in updated
    assert "[custom_agents.reviewer]" in updated
    assert 'model = "gpt55"' in updated
    assert "[custom]" in updated
    assert 'value = "keep-me"' in updated
    assert "[[hooks]]" in updated
    assert 'run = "echo hi"' in updated
    assert load_config(project_root).primary.agent == "coder"


def test_config_set_spawn_deny_headless_harnesses_empty_list_round_trip(project_root: Path) -> None:
    config_init_sync(ConfigInitInput(project_root=project_root.as_posix()))

    set_result = config_set_sync(
        ConfigSetInput(
            project_root=project_root.as_posix(),
            key="spawn.deny_headless_harnesses",
            value="[]",
        )
    )
    gotten = config_get_sync(
        ConfigGetInput(
            project_root=project_root.as_posix(),
            key="spawn.deny_headless_harnesses",
        )
    )

    assert set_result.key == "spawn.deny_headless_harnesses"
    assert set_result.value == ()
    assert gotten.value == ()
    assert gotten.source == "file"
    assert load_config(project_root).deny_headless_harnesses == ()


_SIBLINGS = (
    "\n[harness.{h}.idle]\nkeepwarm_pings = 2\n\n[harness.{h}.spawn_watch]\nenabled = false\n"
)

_HARNESS_SHAPES = {
    "table": '[notify]\nntfy_topic = "t"\n\n[harness.{h}]\nwait_yield_seconds = 1200\n' + _SIBLINGS,
    "dotted": (
        '[harness]\n{h}.wait_yield_seconds = 1200\n\n[notify]\nntfy_topic = "t"\n\n' + _SIBLINGS
    ),
    "out-of-order": (
        '[harness]\n# per-harness overrides\n\n[notify]\nntfy_topic = "t"\n\n'
        "[harness.{h}]\nwait_yield_seconds = 1200\n" + _SIBLINGS
    ),
}


def _assert_siblings_survive(project_root: Path, harness: str) -> None:
    data = tomllib.loads((project_root / "meridian.toml").read_text(encoding="utf-8"))
    table = data["harness"][harness]
    assert table["idle"] == {"keepwarm_pings": 2}
    assert table["spawn_watch"] == {"enabled": False}
    assert data["notify"] == {"ntfy_topic": "t"}
    profile = getattr(load_config(project_root).harness, harness)
    assert profile.idle.keepwarm_pings == 2


@pytest.mark.parametrize("harness", ["claude", "codex"])
@pytest.mark.parametrize("shape", sorted(_HARNESS_SHAPES))
def test_config_set_and_reset_harness_wait_keep_sibling_tables(
    project_root: Path, harness: str, shape: str
) -> None:
    config_path = project_root / "meridian.toml"
    config_path.write_text(_HARNESS_SHAPES[shape].format(h=harness), encoding="utf-8")
    key = f"harness.{harness}.wait_yield_seconds"
    root = project_root.as_posix()

    config_set_sync(ConfigSetInput(project_root=root, key=key, value="900"))
    assert load_config(project_root).harness.model_dump()[harness]["wait_yield_seconds"] == 900
    assert (
        tomllib.loads(config_path.read_text(encoding="utf-8"))["harness"][harness][
            "wait_yield_seconds"
        ]
        == 900
    )
    _assert_siblings_survive(project_root, harness)

    reset = config_reset_sync(ConfigResetInput(project_root=root, key=key))
    assert reset.removed is True
    assert (
        "wait_yield_seconds"
        not in tomllib.loads(config_path.read_text(encoding="utf-8"))["harness"][harness]
    )
    assert config_get_sync(ConfigGetInput(project_root=root, key=key)).source != "file"
    _assert_siblings_survive(project_root, harness)

    again = config_reset_sync(ConfigResetInput(project_root=root, key=key))
    assert again.removed is False


@pytest.mark.parametrize(
    ("original", "key", "value"),
    [
        (
            "harness = { claude = { wait_yield_seconds = 1200 } }\n",
            "harness.claude.idle.keepwarm",
            "true",
        ),
        (
            "[harness]\nclaude = { wait_yield_seconds = 1200 }\n",
            "harness.claude.idle.keepwarm",
            "true",
        ),
        (
            "harness = { codex = { wait_yield_seconds = 1200 } }\n",
            "harness.claude.wait_yield_seconds",
            "900.0",
        ),
    ],
)
def test_config_set_under_an_inline_table_writes_valid_toml(
    project_root: Path, original: str, key: str, value: str
) -> None:
    config_path = project_root / "meridian.toml"
    config_path.write_text(original, encoding="utf-8")
    root = project_root.as_posix()

    config_set_sync(ConfigSetInput(project_root=root, key=key, value=value))

    tomllib.loads(config_path.read_text(encoding="utf-8"))
    assert str(config_get_sync(ConfigGetInput(project_root=root, key=key)).value).lower() == value


def test_config_set_refuses_to_replace_a_table_and_leaves_file_unchanged(
    project_root: Path,
) -> None:
    config_path = project_root / "meridian.toml"
    original = "[defaults.max_depth]\nx = 1\n"
    config_path.write_text(original, encoding="utf-8")

    with pytest.raises(ValueError, match="table"):
        config_set_sync(
            ConfigSetInput(
                project_root=project_root.as_posix(), key="defaults.max_depth", value="3"
            )
        )
    assert config_path.read_text(encoding="utf-8") == original


def test_config_init_scaffold_with_appended_harness_idle_table_still_edits(
    project_root: Path,
) -> None:
    config_init_sync(ConfigInitInput(project_root=project_root.as_posix()))
    config_path = project_root / "meridian.toml"
    with config_path.open("a", encoding="utf-8") as handle:
        handle.write("\n[harness.claude.idle]\nkeepwarm_pings = 2\n")
    root = project_root.as_posix()

    config_set_sync(
        ConfigSetInput(project_root=root, key="harness.claude.wait_yield_seconds", value="900")
    )
    assert (
        config_get_sync(
            ConfigGetInput(project_root=root, key="harness.claude.wait_yield_seconds")
        ).value
        == 900
    )
    assert load_config(project_root).harness.claude.idle.keepwarm_pings == 2

    assert config_reset_sync(
        ConfigResetInput(project_root=root, key="harness.claude.wait_yield_seconds")
    ).removed
    assert load_config(project_root).harness.claude.idle.keepwarm_pings == 2


def test_config_get_rejects_a_retired_routing_key(project_root: Path) -> None:
    config_init_sync(ConfigInitInput(project_root=project_root.as_posix()))

    with pytest.raises(ValueError, match="Unknown config key"):
        config_get_sync(ConfigGetInput(project_root=project_root.as_posix(), key="defaults.model"))
