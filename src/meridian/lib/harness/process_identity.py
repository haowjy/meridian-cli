"""Process identity and ancestry for Antigravity's per-process state."""

import re
import subprocess
import sys
from pathlib import Path


def process_parent_and_birth(pid: int) -> tuple[int, str] | None:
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
            timeout=0.5,
            check=False,
        ).stdout.strip()
        parent, birth = out.split(maxsplit=1)
        return int(parent), re.sub(r"[^A-Za-z0-9]", "_", birth)
    except (OSError, ValueError, IndexError, subprocess.SubprocessError):
        return None
