"""Network graph model for `meridian dashboard`: Work hubs, Primary/Lead session nodes,
and leaf Spawn dots."""

from __future__ import annotations

import time
from collections import Counter
from collections.abc import Mapping
from datetime import UTC, datetime, timedelta
from typing import Literal

from pydantic import BaseModel, ConfigDict

from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.harness.cost import uncached_input_tokens
from meridian.lib.ops.spawn.models import SpawnListOutput
from meridian.lib.ops.work_views import (
    DisplayState,
    LivePrimary,
    ProjectRef,
    live_primaries,
    project_ref,
    recent_projects,
)
from meridian.lib.state.history_index import (
    HistoryIndex,
    HistoryIndexIncomplete,
    SpawnLink,
)
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn_tree import iter_descendant_ids
from meridian.lib.state.user_paths import get_project_home

GraphWindow = Literal["live", "24h", "7d"]
NodeKind = Literal["work", "session", "lead", "spawn", "more"]
EdgeKind = Literal["work", "spawn"]

_MAX_HISTORY_PROJECTS = 15
_HISTORY_DEADLINE_SECS = 1.5
_MAX_SESSIONS = 40
_MAX_SPAWNS = 160
_MAX_HIST_SPAWNS_PER_SESSION = 6


class GraphNode(BaseModel):
    model_config = ConfigDict(frozen=True)

    id: str
    kind: NodeKind
    label: str
    sublabel: str | None = None
    agent: str | None = None
    model: str | None = None
    project_id: str
    project_name: str
    work_id: str | None = None
    ref: str | None = None
    state: DisplayState | Literal["work"] = "warm"
    state_words: str | None = None
    live: bool = True
    cost_usd: float | None = None
    cache_hit_pct: int | None = None
    last_active: str | None = None
    activity_rank: int = 3


class GraphEdge(BaseModel):
    model_config = ConfigDict(frozen=True)

    kind: EdgeKind
    source: str
    target: str
    weight: float = 1.0


class GraphView(BaseModel):
    model_config = ConfigDict(frozen=True)

    window: GraphWindow
    scope_label: str
    nodes: tuple[GraphNode, ...]
    edges: tuple[GraphEdge, ...]


def _parse_iso(value: str | None) -> datetime | None:
    if not value:
        return None
    try:
        dt = datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return None
    return dt if dt.tzinfo is not None else dt.replace(tzinfo=UTC)


def _cache_hit_pct(rows: list[SpawnRecord]) -> int | None:
    cache_read = 0
    has_cache_read = False
    denom = 0
    for row in rows:
        u = row.total_usage
        if u.cache_read_input_tokens is not None:
            cache_read += u.cache_read_input_tokens
            has_cache_read = True
        uncached = uncached_input_tokens(
            row.harness,
            u.input_tokens,
            u.cache_read_input_tokens,
            u.cache_creation_input_tokens,
        )
        denom += (
            (u.cache_read_input_tokens or 0)
            + (u.cache_creation_input_tokens or 0)
            + (uncached or 0)
        )
    if not has_cache_read or denom <= 0:
        return None
    return round(100 * cache_read / denom)


def _subtree_cost(rows: list[SpawnRecord]) -> float | None:
    costs = [r.total_usage.total_cost_usd for r in rows if r.total_usage.total_cost_usd is not None]
    return round(sum(costs), 4) if costs else None


def _state_rank(state: str) -> int:
    if state in ("waiting", "unread"):
        return 0
    if state == "working":
        return 1
    if state == "warm":
        return 2
    return 3


def _agent_breakdown(rows: list[SpawnRecord]) -> str:
    counts = Counter((r.agent or "spawn") for r in rows)
    parts = [f"{n} {name}" for name, n in counts.most_common(4)]
    if len(counts) > 4:
        parts.append(f"+{len(counts) - 4} more types")
    return ", ".join(parts)


def graph_view(
    *,
    project_id: str | None,
    window: GraphWindow,
    listing: SpawnListOutput,
    work_id: str | None = None,
    ref: str | None = None,
    expanded: Mapping[str, int] | None = None,
    primaries: tuple[LivePrimary, ...] | None = None,
) -> GraphView:
    """Build the clustered network graph for the requested scope and time window.

    Uses ``HistoryIndex.spawn_links`` to traverse trees without deserializing full history,
    then loads ``SpawnRecord`` rows only for the primaries and descendants shown.
    """

    now = datetime.now(UTC)
    cutoff = (
        now - timedelta(hours=24)
        if window == "24h"
        else now - timedelta(days=7)
        if window == "7d"
        else None
    )
    deadline = time.monotonic() + _HISTORY_DEADLINE_SECS

    live_all = primaries if primaries is not None else live_primaries(listing).primaries
    live_filtered: list[LivePrimary] = [
        row for row in live_all if project_id is None or row.project.id == project_id
    ]

    projects_by_id: dict[str, ProjectRef] = {}
    for row in live_filtered:
        projects_by_id[row.project.id] = row.project
    if project_id is not None and project_id not in projects_by_id:
        projects_by_id[project_id] = project_ref(project_id, work_id)

    if project_id is None and window != "live":
        for pref in recent_projects().projects:
            if len(projects_by_id) >= _MAX_HISTORY_PROJECTS:
                break
            projects_by_id.setdefault(pref.id, pref)

    nodes_by_id: dict[str, GraphNode] = {}
    work_meta: dict[str, tuple[int, str | None]] = {}
    edges: list[GraphEdge] = []
    edge_keys: set[tuple[str, str, str]] = set()

    def add_edge(kind: EdgeKind, source: str, target: str, weight: float = 1.0) -> None:
        key = (kind, source, target)
        if key in edge_keys or source == target:
            return
        edge_keys.add(key)
        edges.append(GraphEdge(kind=kind, source=source, target=target, weight=weight))

    def ensure_work(pref: ProjectRef, work: str) -> str:
        wid = f"w:{pref.id}:{work}"
        if wid not in nodes_by_id:
            nodes_by_id[wid] = GraphNode(
                id=wid,
                kind="work",
                label=work,
                sublabel=pref.name,
                project_id=pref.id,
                project_name=pref.name,
                work_id=work,
                state="work",
                live=True,
            )
        return wid

    live_by_spawn: dict[str, LivePrimary] = {row.session.spawn_id: row for row in live_filtered}
    project_count = max(1, len(projects_by_id))
    per_project_cap = (
        _MAX_SESSIONS if project_id is not None else max(6, _MAX_SESSIONS // project_count + 2)
    )

    session_count = 0
    spawn_count = 0

    for pid, pref in projects_by_id.items():
        if session_count >= _MAX_SESSIONS:
            break
        has_live = any(row.project.id == pid for row in live_filtered)
        if not has_live and time.monotonic() > deadline:
            break

        runtime_root = get_project_home(pid)
        idx = HistoryIndex(runtime_root)
        query_deadline = None if has_live else deadline
        try:
            links = idx.spawn_links(deadline=query_deadline)
        except HistoryIndexIncomplete:
            continue

        link_by_id: dict[str, SpawnLink] = {lnk.spawn_id: lnk for lnk in links}
        children_map: dict[str, list[str]] = {}
        for lnk in links:
            if lnk.parent_id:
                children_map.setdefault(lnk.parent_id, []).append(lnk.spawn_id)

        chosen_primary_ids: list[str] = []
        seen_primaries: set[str] = set()
        for row in live_filtered:
            if row.project.id != pid:
                continue
            sid = row.session.spawn_id
            if sid in link_by_id and sid not in seen_primaries:
                chosen_primary_ids.append(sid)
                seen_primaries.add(sid)

        if cutoff is not None:
            hist_links = [
                lnk
                for lnk in links
                if lnk.kind == "primary"
                and lnk.spawn_id not in seen_primaries
                and (dt := _parse_iso(lnk.started)) is not None
                and dt >= cutoff
            ]
            hist_links.sort(key=lambda r: r.started or "", reverse=True)
            room = min(per_project_cap - len(chosen_primary_ids), _MAX_SESSIONS - session_count)
            if room > 0:
                chosen_primary_ids.extend(lnk.spawn_id for lnk in hist_links[:room])

        kept_primaries: list[tuple[str, list[str]]] = []
        needed_ids: set[str] = set()
        for prim_id in chosen_primary_ids:
            if session_count + len(kept_primaries) >= _MAX_SESSIONS:
                break
            lp = live_by_spawn.get(prim_id)
            lnk = link_by_id[prim_id]
            p_work = (lp.session.work_id if lp is not None else None) or lnk.work_id
            desc_ids = list(iter_descendant_ids(prim_id, children_map))

            if (
                work_id is not None
                and p_work != work_id
                and not any(link_by_id[d].work_id == work_id for d in desc_ids if d in link_by_id)
            ):
                continue
            if ref is not None:
                live_chat = lp.session.chat_id if lp is not None else None
                if ref not in (prim_id, live_chat) and ref not in desc_ids and lp is not None:
                    continue

            filtered_desc = [
                d
                for d in desc_ids
                if d in link_by_id and (work_id is None or link_by_id[d].work_id == work_id)
            ]
            kept_primaries.append((prim_id, filtered_desc))
            needed_ids.add(prim_id)
            needed_ids.update(filtered_desc)

        if not needed_ids:
            continue

        try:
            hydrated = idx.spawns(spawn_id=needed_ids, deadline=query_deadline)
        except HistoryIndexIncomplete:
            continue
        by_id: dict[str, SpawnRecord] = {row.id: row for row in hydrated}

        for prim_id, desc_ids in kept_primaries:
            if session_count >= _MAX_SESSIONS:
                break
            prim = by_id.get(prim_id)
            if prim is None:
                continue
            lp = live_by_spawn.get(prim.id)
            chat_id = (
                (lp.session.chat_id if lp is not None else None) or prim.continue_chat_id or prim.id
            )
            p_work = (lp.session.work_id if lp is not None else None) or prim.work_id

            if ref is not None and ref not in (chat_id, prim.id) and ref not in desc_ids:
                continue

            desc_rows = [by_id[d] for d in desc_ids if d in by_id]
            subtree = [prim, *desc_rows]

            s_state: DisplayState = lp.session.display_state if lp is not None else "closed"
            s_state_words = (
                (
                    f"{lp.session.unread} unread, {lp.session.state_words}"
                    if lp.session.unread > 0
                    else lp.session.state_words
                )
                if lp is not None
                else "ended"
            )
            s_node_id = f"s:{pid}:{chat_id}"
            agent_label = (lp.session.agent if lp else prim.agent) or "session"
            model_raw = lp.session.model if lp else prim.model

            s_rank = _state_rank(s_state)
            timestamps = [
                ts
                for ts in (
                    lp.session.idle.since if (lp is not None and lp.session.idle) else None,
                    prim.started_at,
                    *(d.started_at for d in desc_rows),
                )
                if ts
            ]
            s_last_active = max(timestamps) if timestamps else None

            nodes_by_id[s_node_id] = GraphNode(
                id=s_node_id,
                kind="session",
                label=chat_id,
                agent=agent_label,
                model=model_raw,
                project_id=pid,
                project_name=pref.name,
                work_id=p_work,
                ref=chat_id,
                state=s_state,
                state_words=s_state_words,
                live=lp is not None,
                cost_usd=_subtree_cost(subtree),
                cache_hit_pct=_cache_hit_pct(subtree),
                last_active=s_last_active,
                activity_rank=s_rank,
            )
            session_count += 1

            if p_work:
                w_node_id = ensure_work(pref, p_work)
                add_edge("work", w_node_id, s_node_id)
                prev_rank, prev_last = work_meta.get(w_node_id, (3, None))
                best_last = (
                    max(prev_last, s_last_active)
                    if (prev_last and s_last_active)
                    else (s_last_active or prev_last)
                )
                work_meta[w_node_id] = (min(prev_rank, s_rank), best_last)

            # Budget direct children per parent (primary session AND each promoted lead):
            # in Live, show active spawns + promoted leads upfront and fold finished leaves into
            # a per-parent "+N" pill; in 24h/7d, show up to _MAX_HIST_SPAWNS_PER_SESSION upfront.
            exp_map = expanded or {}
            base_leaf_cap = 0 if window == "live" else _MAX_HIST_SPAWNS_PER_SESSION
            by_parent: dict[str, list[SpawnRecord]] = {}
            for d in desc_rows:
                p_key = d.parent_id if (d.parent_id and d.parent_id in by_id) else prim.id
                by_parent.setdefault(p_key, []).append(d)

            omitted_by_parent: dict[str, tuple[list[SpawnRecord], str, str]] = {}
            queue: list[tuple[str, str, str]] = [(prim.id, s_node_id, chat_id)]
            while queue:
                parent_sid, parent_node_id, parent_ref = queue.pop(0)
                direct = by_parent.get(parent_sid, [])
                if not direct:
                    continue
                extra = exp_map.get(parent_ref, 0) + (
                    exp_map.get(parent_sid, 0) if parent_sid != parent_ref else 0
                )
                active_d = [d for d in direct if is_active_spawn_status(d.status)]
                active_ids = {d.id for d in active_d}
                lead_d = [d for d in direct if d.id not in active_ids and bool(by_parent.get(d.id))]
                keep_ids = active_ids | {d.id for d in lead_d}
                rest_d = sorted(
                    [d for d in direct if d.id not in keep_ids],
                    key=lambda r: r.started_at or "",
                    reverse=True,
                )
                leaf_budget = base_leaf_cap + extra
                picked = [*active_d, *lead_d, *rest_d[:leaf_budget]]
                added_ids: set[str] = set()
                for child in picked:
                    if extra <= 0 and spawn_count >= _MAX_SPAWNS:
                        break
                    is_lead = bool(by_parent.get(child.id))
                    c_node_id = f"p:{pid}:{child.id}"
                    c_live = is_active_spawn_status(child.status)
                    c_state: DisplayState = (
                        "working"
                        if c_live
                        else "failed"
                        if child.status in ("failed", "timed_out")
                        else "done"
                    )
                    c_agent = child.agent or "spawn"
                    nodes_by_id[c_node_id] = GraphNode(
                        id=c_node_id,
                        kind="lead" if is_lead else "spawn",
                        label=child.id if is_lead else c_agent,
                        sublabel=None if is_lead else f"{child.id} {c_agent}",
                        agent=c_agent,
                        model=child.model,
                        project_id=pid,
                        project_name=pref.name,
                        work_id=child.work_id or p_work,
                        ref=child.id if is_lead else None,
                        state=c_state,
                        state_words=child.status.replace("_", " "),
                        live=c_live,
                        cost_usd=child.total_usage.total_cost_usd,
                        cache_hit_pct=_cache_hit_pct([child]),
                    )
                    add_edge(
                        "spawn",
                        parent_node_id,
                        c_node_id,
                        weight=float(child.total_usage.total_cost_usd or 0.15),
                    )
                    spawn_count += 1
                    added_ids.add(child.id)
                    if is_lead:
                        queue.append((child.id, c_node_id, child.id))

                hidden_rows = [d for d in direct if d.id not in added_ids]
                if hidden_rows:
                    omitted_by_parent[parent_sid] = (hidden_rows, parent_node_id, parent_ref)

            for parent_sid, (hidden_rows, parent_node_id, parent_ref) in omitted_by_parent.items():
                m_node_id = f"m:{pid}:{parent_sid}"
                omitted = len(hidden_rows)
                nodes_by_id[m_node_id] = GraphNode(
                    id=m_node_id,
                    kind="more",
                    label=f"+{omitted}",
                    sublabel=_agent_breakdown(hidden_rows),
                    project_id=pid,
                    project_name=pref.name,
                    work_id=p_work,
                    ref=parent_ref,
                    state="done",
                    live=lp is not None,
                )
                add_edge("spawn", parent_node_id, m_node_id, weight=0.1)

    for wid, (w_rank, w_last) in work_meta.items():
        wn = nodes_by_id.get(wid)
        if wn is not None:
            nodes_by_id[wid] = wn.model_copy(
                update={"activity_rank": w_rank, "last_active": w_last}
            )

    scope_label = (
        f"{ref}"
        if ref
        else f"{work_id}"
        if work_id
        else projects_by_id[project_id].name
        if project_id and project_id in projects_by_id
        else "All recent projects"
    )
    return GraphView(
        window=window,
        scope_label=scope_label,
        nodes=tuple(nodes_by_id.values()),
        edges=tuple(edges),
    )


__all__ = [
    "EdgeKind",
    "GraphEdge",
    "GraphNode",
    "GraphView",
    "GraphWindow",
    "NodeKind",
    "graph_view",
]
