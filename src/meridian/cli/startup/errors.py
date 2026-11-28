"""Errors raised before a command's handler runs, printed in the command's own shape."""

from __future__ import annotations

import json

from meridian.cli.startup.policy import StartupErrorShape


def prints_startup_error(shape: StartupErrorShape, *, json_mode: bool) -> bool:
    """Whether an error raised before the handler is printed as an object on stdout."""

    return shape is StartupErrorShape.IDLE or (shape is StartupErrorShape.MESSAGE and json_mode)


def emit_startup_error(
    shape: StartupErrorShape, message: str, *, json_mode: bool, kind: str = "usage"
) -> bool:
    """Print *message* in the command's own error shape; False leaves it to the caller."""

    if not prints_startup_error(shape, json_mode=json_mode):
        return False
    if shape is StartupErrorShape.IDLE:
        print(json.dumps({"error": message}, separators=(",", ":")))
    else:
        from meridian.lib.message.result import print_startup_error

        print_startup_error(message, kind)
    return True


__all__ = ["emit_startup_error", "prints_startup_error"]
