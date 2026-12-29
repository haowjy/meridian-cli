from pydantic import BaseModel, ConfigDict

from meridian.lib.ops.runtime import resolve_roots_for_read
from meridian.lib.state.history_index import HistoryIndex
from meridian.lib.state.session_fold import LineageKind


class SessionLineageInput(BaseModel):
    model_config = ConfigDict(frozen=True)
    chat_id: str
    project_root: str | None = None


class SessionLineageEdge(BaseModel):
    child_chat_id: str
    parent_chat_id: str
    kind: LineageKind


class SessionLineageOutput(BaseModel):
    edges: tuple[SessionLineageEdge, ...] = ()


def session_lineage_sync(payload: SessionLineageInput) -> SessionLineageOutput:
    roots = resolve_roots_for_read(payload.project_root)
    edges = HistoryIndex(roots.runtime_root).lineage_edges(payload.chat_id) if roots else []
    return SessionLineageOutput(
        edges=tuple(
            SessionLineageEdge(
                child_chat_id=edge.child,
                parent_chat_id=edge.parent,
                kind=edge.kind,
            )
            for edge in edges
        ),
    )
