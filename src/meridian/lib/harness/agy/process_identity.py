"""Process identity and ancestry for Antigravity's per-process state."""

import re
import subprocess
import sys
from pathlib import Path


def process_parent_and_birth(pid: int, *, timeout: float = 2.0) -> tuple[int, str] | None:
    """A parent PID and the birth token also produced by agy's guard.sh."""

    try:
        if sys.platform == "linux":
            # comm can contain spaces, closing parentheses and non-UTF-8 bytes.
            fields = Path(f"/proc/{pid}/stat").read_bytes().rpartition(b") ")[2].split()
            return int(fields[1]), str(int(fields[19]))
        out = subprocess.run(
            ["ps", "-o", "ppid=,lstart=", "-p", str(pid)],
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        ).stdout.strip()
        parent, birth = out.split(maxsplit=1)
        return int(parent), re.sub(r"[^A-Za-z0-9]", "_", birth)
    except (OSError, ValueError, IndexError, subprocess.SubprocessError):
        return None


def agy_state_root(user_home: Path) -> Path:
    return user_home / "agy"


def agy_process_dir(root: Path, pid: int, birth: str) -> Path:
    return root / f"{pid}-{birth}"


def agy_rows_dir(proc_dir: Path) -> Path:
    return proc_dir / "rows"


def agy_row_path(proc_dir: Path, conversation_id: str) -> Path:
    """The Meridian row the server holds for a conversation: IDs, agent profile, roots."""

    return agy_rows_dir(proc_dir) / f"{conversation_id}.json"
