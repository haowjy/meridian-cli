from __future__ import annotations

import os
import stat
import sys
from pathlib import Path

# <unistd.h> _CS_DARWIN_USER_TEMP_DIR; `os.confstr_names` has no entry for it.
_CS_DARWIN_USER_TEMP_DIR = 65537


def system_temp_dir() -> Path:
    """The user's temp directory as the OS assigns it, the same in every process.

    Not ``tempfile.gettempdir()``: harnesses set their own ``TMPDIR``, so that differs
    between a session and the sessions it starts.
    """

    if sys.platform == "darwin":
        assigned = os.confstr(_CS_DARWIN_USER_TEMP_DIR)
        if assigned:
            return Path(assigned)
    return Path("/tmp")


def user_temp_dir_name() -> str:
    return f"meridian-{os.getuid()}"


def ensure_private_directory(path: Path) -> None:
    """Create ``path`` for this user alone, refusing one that another user planted."""

    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    found = path.lstat()
    if not stat.S_ISDIR(found.st_mode) or found.st_uid != os.getuid():
        raise PermissionError(f"not a directory owned by the current user: {path}")
    # Following the path again is safe: temp is sticky, so nobody else can replace it now.
    if stat.S_IMODE(found.st_mode) != 0o700:
        path.chmod(0o700)


__all__ = ["ensure_private_directory", "system_temp_dir", "user_temp_dir_name"]
