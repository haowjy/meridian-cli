"""CLI command handlers for config.* operations."""

import sys
from collections.abc import Callable
from functools import partial

from cyclopts import App

from meridian.cli.ext_registration import register_extension_cli_group
from meridian.cli.invocation import Emitter, emit
from meridian.cli.utils import cli_project_root_posix
from meridian.lib.extensions.registry import get_command_registry
from meridian.lib.ops.config import (
    ConfigGetInput,
    ConfigInitInput,
    ConfigResetInput,
    ConfigSetInput,
    MarsSync,
    config_get_sync,
    config_init_sync,
    config_reset_sync,
    config_set_sync,
)


def _config_init(emit: Emitter) -> None:
    emit(config_init_sync(ConfigInitInput(project_root=cli_project_root_posix())))


def _config_set(emit: Emitter, key: str, value: str) -> None:
    root = cli_project_root_posix()
    output = config_set_sync(ConfigSetInput(key=key, value=value, project_root=root))
    emit(output)
    _warn_mars_sync(output.mars_sync)


def _config_get(emit: Emitter, key: str) -> None:
    emit(config_get_sync(ConfigGetInput(key=key, project_root=cli_project_root_posix())))


def _config_reset(emit: Emitter, key: str) -> None:
    output = config_reset_sync(ConfigResetInput(key=key, project_root=cli_project_root_posix()))
    emit(output)
    _warn_mars_sync(output.mars_sync)


def _warn_mars_sync(mars_sync: MarsSync | None) -> None:
    if mars_sync is not None and mars_sync.warning is not None:
        print(f"warning: {mars_sync.warning}", file=sys.stderr)


def register_config_commands(app: App) -> None:
    handlers: dict[str, Callable[[], Callable[..., None]]] = {
        "meridian.config.init": lambda: partial(_config_init, emit),
        "meridian.config.set": lambda: partial(_config_set, emit),
        "meridian.config.get": lambda: partial(_config_get, emit),
        "meridian.config.reset": lambda: partial(_config_reset, emit),
    }
    register_extension_cli_group(
        app,
        registry=get_command_registry(),
        group="config",
        handlers=handlers,
    )
