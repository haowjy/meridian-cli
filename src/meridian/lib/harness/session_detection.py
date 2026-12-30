import json
import re
from pathlib import Path
from typing import Any, cast

from pydantic import TypeAdapter, ValidationError

from meridian.lib.core.types import HarnessId
from meridian.lib.harness.bundle import get_launch_registry
from meridian.lib.harness.registry import HarnessRegistry, get_default_harness_registry

_SESSION_ID_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9_-]*")


def infer_harness_from_untracked_session_ref(
    project_root: Path,
    session_ref: str,
    *,
    registry: HarnessRegistry | None = None,
) -> HarnessId | None:
    """The harness holding *session_ref* for this project.

    Only ID-shaped text is looked up: the ID is put unescaped into file names, globs, and the
    commands and prompt blocks agents read.
    """

    normalized = session_ref.strip()
    if _SESSION_ID_RE.fullmatch(normalized) is None:
        return None

    seen_harnesses: set[HarnessId] = set()
    owners: set[HarnessId] = set()
    for harness_id, bundle in get_launch_registry().items():
        seen_harnesses.add(harness_id)
        owns_untracked = cast(
            "Any",
            getattr(bundle.adapter, "owns_untracked_session", None),
        )
        if callable(owns_untracked) and owns_untracked(
            project_root=project_root,
            session_ref=normalized,
        ):
            owners.add(harness_id)

    active_registry = registry if registry is not None else get_default_harness_registry()
    for harness_id in active_registry.ids():
        if harness_id in seen_harnesses:
            continue
        try:
            adapter = active_registry.get_subprocess_harness(harness_id)
        except TypeError:
            continue
        if adapter.owns_untracked_session(project_root=project_root, session_ref=normalized):
            owners.add(harness_id)
    if len(owners) > 1:
        raise ValueError(
            "Native session reference is ambiguous across harnesses; specify --harness."
        )
    return next(iter(owners), None)


_HEADER = TypeAdapter(dict[str, object])


def detect_transcript_file(path: Path) -> tuple[str, str]:
    """The harness and session ID of a native transcript file passed by path;
    ``ValueError`` when the file is not one.

    A file is one when it is JSONL and some harness recognises its first line. Its harness
    is the first, in registration order, whose store holds the path, else the one that
    recognised the first line (each keys on a field the others' first lines lack); its
    session ID is the first a harness reads from the file name, else the file's stem.
    """

    with path.open("rb") as handle:
        prefix = handle.read(16)
        handle.seek(0)
        first = handle.readline(64 * 1024 + 1)
    try:
        header: dict[str, object] | None = _HEADER.validate_python(json.loads(first))
    except (UnicodeDecodeError, ValueError, ValidationError):
        header = None
    facts = [
        (harness_id, reader.transcript_file_facts(path, prefix=prefix, header=header))
        for harness_id, reader in get_default_harness_registry().readers()
    ]
    refusal = next((fact.refusal for _, fact in facts if fact.refusal), None)
    if refusal is not None:
        raise ValueError(refusal)
    if path.suffix.lower() != ".jsonl" or not any(fact.header for _, fact in facts):
        raise ValueError("not a native transcript")
    harness = next((harness_id.value for harness_id, fact in facts if fact.in_store), None)
    if harness is None:
        harness = next(harness_id.value for harness_id, fact in facts if fact.header)
    session_id = next((fact.session_id for _, fact in facts if fact.session_id), None)
    if session_id is None:
        session_id = path.stem if path.suffix == ".jsonl" and path.stem else path.name
    return harness, session_id
