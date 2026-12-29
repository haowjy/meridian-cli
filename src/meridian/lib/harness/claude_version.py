import os
import re
import shutil
import subprocess
import threading
from collections.abc import Mapping

_VERSION_PATTERN = re.compile(r"(\d+)\.(\d+)\.(\d+)(?:[-+][0-9A-Za-z.+-]+)?")
_TIMEOUT_SECONDS = 10
_CACHE_LOCK = threading.Lock()
_VERSION_CACHE: dict[tuple[str, int, int], tuple[int, int, int]] = {}


def claude_version(env: Mapping[str, str]) -> tuple[int, int, int] | None:
    resolved = shutil.which("claude", path=env.get("PATH", os.defpath))
    if resolved is None:
        return None
    try:
        st = os.stat(resolved)
    except OSError:
        return None
    cache_key = (resolved, st.st_mtime_ns, st.st_size)
    with _CACHE_LOCK:
        cached = _VERSION_CACHE.get(cache_key)
    if cached is not None:
        return cached
    try:
        proc = subprocess.run(
            (resolved, "--version"),
            env=dict(env),
            capture_output=True,
            text=True,
            errors="ignore",
            timeout=_TIMEOUT_SECONDS,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    match = _VERSION_PATTERN.search(f"{proc.stdout}\n{proc.stderr}")
    if match is None:
        return None
    major, minor, patch = match.groups()
    version = (int(major), int(minor), int(patch))
    with _CACHE_LOCK:
        _VERSION_CACHE[cache_key] = version
    return version
