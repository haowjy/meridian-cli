from __future__ import annotations

from pathlib import Path
from tempfile import NamedTemporaryFile

from pydantic import BaseModel, ConfigDict

from meridian.lib.context.resolved import IndexedContextBackend, ResolvedContext
from meridian.lib.core.util import FormatContext
from meridian.lib.ops.runtime import resolve_runtime_authority_for_read
from meridian.lib.platform.temp import (
    ensure_private_directory,
    system_temp_dir,
    user_temp_dir_name,
)

_NO_SESSION = "no-session"


class ScratchOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    path: str

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        return self.path


def _require_path_segment(value: str, *, label: str) -> str:
    if not value or value in {".", ".."} or "/" in value or "\\" in value or "\0" in value:
        raise ValueError(f"Invalid {label} for scratch folder: {value!r}")
    return value


def _scratch_segments() -> tuple[str, str]:
    authority = resolve_runtime_authority_for_read()
    if authority.project_id is None:
        raise ValueError("Project has no identity; run `meridian init` to give it one.")
    resolved = ResolvedContext.from_environment(
        explicit_project_root=authority.project_root,
        explicit_runtime_root=authority.runtime_root,
        backend=IndexedContextBackend(),
    )
    project = _require_path_segment(authority.project_id, label="project ID")
    scope = _require_path_segment(
        resolved.work_id or resolved.chat_id or _NO_SESSION,
        label="session or work ID",
    )
    return project, scope


def scratch_sync() -> ScratchOutput:
    project, scope = _scratch_segments()
    path: Path | None = None
    try:
        user_root = system_temp_dir() / user_temp_dir_name()
        project_dir = user_root / project
        path = project_dir / scope
        ensure_private_directory(user_root)
        ensure_private_directory(project_dir)
        ensure_private_directory(path)
        # A sandbox can refuse writes in a directory that exists and that this user owns.
        with NamedTemporaryFile(dir=path):
            pass
    except OSError as exc:
        target = f" {path}" if path is not None else ""
        raise OSError(
            f"Can't write to the scratch folder{target}: {exc.strerror or exc}. "
            "If this session runs in a sandbox, the sandbox may not allow it. Use another temp "
            "folder you can write to, such as $TMPDIR; don't put throwaway files in the work "
            "directory."
        ) from exc
    return ScratchOutput(path=path.as_posix())


__all__ = ["ScratchOutput", "scratch_sync"]
