// Network graph mode: SVG nodes/edges with elastic physics + plain HTML overlays
// (hover tooltip, +N expand menu, draggable/resizable floating preview card).

import {
  ago,
  api,
  copyButton,
  createSearchJump,
  dot,
  fill,
  fmtUsd,
  h,
  href,
  markdown,
  polls,
  shortModel,
  stopGraphForce,
  svgEl,
  truncate,
  ui,
} from "./dom.js";

const GRAPH_EXPAND_STEP = 5;
const STATE_CLASSES = ["working", "waiting", "unread", "warm", "cold", "closed", "failed", "done", "faded"];

function graphStructureKey(body) {
  return JSON.stringify({
    w: body.window,
    s: body.scope_label,
    n: body.nodes.map((n) => `${n.id}\0${n.kind}`).sort(),
    e: body.edges.map((e) => `${e.kind}\0${e.source}\0${e.target}`).sort(),
  });
}

function agentModelText(n) {
  if (!n.agent) return n.sublabel || "";
  const m = shortModel(n.model);
  return m ? `${n.agent} (${m})` : n.agent;
}

export async function showGraph(view) {
  const { main, r } = view;
  const expanded = new Map();
  let readSeq = 0;
  let pendingOrigin = null;
  let pendingBody = null;
  let selectedId = null;
  let liveGraph = null;

  fill(main, h("p", { class: "loading" }, "Building session graph…"));

  // Persistent toolbar & HTML overlay layer (survives SVG structural rebuilds across 10s polls)
  const scopeSpan = h("span", { class: "graph-scope" });
  const winLink = (win, label) =>
    h(
      "a",
      {
        class: "mode-tab",
        href: href({ p: r.p, work: r.work, ref: r.ref, mode: "graph", win: win === "live" ? null : win }),
        "aria-current": r.win === win ? "page" : false,
      },
      label,
    );
  const resetBtn = h("button", { class: "btn", type: "button", hidden: true, title: "Reset dragged positions to activity order" }, "Reset");
  const fitBtn = h("button", { class: "btn", type: "button" }, "Fit");
  const search = createSearchJump({
    placeholder: "Find session or work…",
    ariaLabel: "Find node in graph",
    onQuery(q) {
      return liveGraph ? liveGraph.applyFind(q) : 0;
    },
    onJump(idx) {
      if (liveGraph) liveGraph.jumpFind(idx);
    },
  });

  const bar = h(
    "div",
    { class: "graph-bar" },
    scopeSpan,
    h("div", { class: "seg", role: "group", "aria-label": "Time window" }, winLink("live", "Live"), winLink("24h", "24h"), winLink("7d", "7d")),
    h(
      "div",
      { class: "graph-legend" },
      h("span", { class: "graph-legend-item" }, h("span", { class: "graph-legend-work" }), "Work"),
      h("span", { class: "graph-legend-item" }, dot("working"), "Working"),
      h("span", { class: "graph-legend-item" }, dot("waiting"), "Waiting"),
      h("span", { class: "graph-legend-item" }, dot("warm"), "Warm"),
      h("span", { class: "graph-legend-item" }, dot("cold"), "Cold"),
    ),
    h("span", { class: "bar-spacer" }),
    search.el,
    resetBtn,
    fitBtn,
  );

  // Plain HTML overlays positioned via CSSOM translate (CSP-safe, selectable text, real focus)
  const tipEl = h("div", { class: "g-tip", hidden: true, role: "tooltip" });
  const menuEl = h("div", { class: "g-expand-menu", hidden: true });

  const drawerHead = h("span", {}, "Preview");
  const drawerOpen = h("a", { class: "btn", href: "#", hidden: true }, "Open →");
  const drawerBody = h("div", { class: "graph-drawer-body" });
  const drawerBar = h(
    "div",
    { class: "graph-drawer-head" },
    drawerHead,
    h(
      "div",
      { class: "graph-drawer-actions" },
      drawerOpen,
      h("button", { class: "icon-btn", type: "button", "aria-label": "Close preview", onclick: () => closeDrawer() }, "×"),
    ),
  );
  const drawerResize = h("div", { class: "graph-resize", title: "Drag to resize", "aria-hidden": "true" });
  const drawer = h("aside", { class: "graph-drawer", hidden: true, "aria-label": "Graph preview" }, drawerBar, drawerBody, drawerResize);
  const drawerState = { x: 12, y: 12, w: 350, h: 420 };

  const svgHost = h("div", { class: "graph-svg-host" });
  const wrap = h("div", { class: "graph-wrap" }, svgHost, tipEl, menuEl, drawer);

  function applyDrawerBox() {
    drawer.style.translate = `${Math.round(drawerState.x)}px ${Math.round(drawerState.y)}px`;
    drawer.style.width = `${Math.round(drawerState.w)}px`;
    drawer.style.height = `${Math.round(drawerState.h)}px`;
  }

  function closeMenu() {
    menuEl.hidden = true;
    menuEl.replaceChildren();
  }

  function closeDrawer() {
    drawer.hidden = true;
    selectedId = null;
    if (liveGraph) liveGraph.setSelected(null);
  }

  function placeDrawerNear(sx, sy) {
    const cw = wrap.clientWidth || 960;
    const ch = wrap.clientHeight || 560;
    const fw = Math.min(350, Math.max(260, cw - 24));
    const fh = Math.min(420, Math.max(220, ch - 24));
    let x = sx + 48;
    if (x + fw > cw - 12) x = sx - fw - 48;
    drawerState.w = fw;
    drawerState.h = fh;
    drawerState.x = Math.max(12, Math.min(cw - fw - 12, x));
    drawerState.y = Math.max(12, Math.min(ch - fh - 12, sy - 60));
    applyDrawerBox();
    drawer.hidden = false;
  }

  // Drag floating preview card by its header bar
  let draggingCard = null;
  drawerBar.addEventListener("pointerdown", (ev) => {
    if (ev.button !== 0 || ev.target.closest("a, button")) return;
    ev.stopPropagation();
    draggingCard = { ox: ev.clientX - drawerState.x, oy: ev.clientY - drawerState.y };
    drawerBar.setPointerCapture(ev.pointerId);
  });
  drawerBar.addEventListener("pointermove", (ev) => {
    if (!draggingCard) return;
    const cw = wrap.clientWidth || 960;
    const ch = wrap.clientHeight || 560;
    drawerState.x = Math.max(8, Math.min(cw - drawerState.w - 8, ev.clientX - draggingCard.ox));
    drawerState.y = Math.max(8, Math.min(ch - drawerState.h - 8, ev.clientY - draggingCard.oy));
    applyDrawerBox();
  });
  drawerBar.addEventListener("pointerup", () => {
    draggingCard = null;
  });

  // Resize floating preview card from bottom-right grip
  let resizingCard = null;
  drawerResize.addEventListener("pointerdown", (ev) => {
    if (ev.button !== 0) return;
    ev.stopPropagation();
    resizingCard = { sx: ev.clientX, sy: ev.clientY, w: drawerState.w, h: drawerState.h };
    drawerResize.setPointerCapture(ev.pointerId);
  });
  drawerResize.addEventListener("pointermove", (ev) => {
    if (!resizingCard) return;
    const cw = wrap.clientWidth || 960;
    const ch = wrap.clientHeight || 560;
    drawerState.w = Math.max(260, Math.min(cw - drawerState.x - 8, resizingCard.w + (ev.clientX - resizingCard.sx)));
    drawerState.h = Math.max(180, Math.min(ch - drawerState.y - 8, resizingCard.h + (ev.clientY - resizingCard.sy)));
    applyDrawerBox();
  });
  drawerResize.addEventListener("pointerup", () => {
    resizingCard = null;
  });
  drawer.addEventListener("pointerdown", (ev) => ev.stopPropagation());
  drawer.addEventListener("wheel", (ev) => ev.stopPropagation());

  const onKeyDown = (ev) => {
    if (ev.key === "Escape") {
      closeMenu();
      closeDrawer();
    }
  };
  document.addEventListener("keydown", onKeyDown);
  ui.graphCleanup = () => document.removeEventListener("keydown", onKeyDown);

  let drawerLoad = 0;
  async function openNodeDrawer(n, sx, sy) {
    const mine = ++drawerLoad;
    selectedId = n.id;
    if (liveGraph) liveGraph.setSelected(n.id);
    tipEl.hidden = true;
    closeMenu();
    drawerHead.textContent = n.label;
    drawerOpen.href =
      n.kind === "work"
        ? href({ mode: null, win: null, p: n.project_id, work: n.work_id })
        : href({ mode: null, win: null, p: n.project_id, ref: n.ref, work: n.work_id });
    drawerOpen.textContent = n.kind === "work" ? "Open work →" : "Open session →";
    drawerOpen.hidden = false;
    fill(drawerBody, h("p", { class: "loading" }, "Loading preview…"));
    placeDrawerNear(sx, sy);

    try {
      if (n.kind === "work") {
        const wv = await api("work/sessions", { project: n.project_id, work: n.work_id });
        if (mine !== drawerLoad) return;
        const goal = wv.work?.goal || wv.work?.description;
        const active = [...(wv.working || []), ...(wv.idle || [])];
        fill(
          drawerBody,
          h(
            "div",
            { class: "graph-drawer-meta" },
            h("span", { class: "work-card-proj" }, wv.project.name),
            wv.work ? h("span", {}, wv.work.status) : null,
            wv.work ? h("span", {}, `${ago(wv.work.created_at)} ago`) : null,
          ),
          goal ? h("p", { class: "goal" }, goal) : null,
          active.length ? h("div", { class: "graph-drawer-sec" }, `Active sessions (${active.length})`) : null,
          ...active.map((s) => {
            const cid = s.chat_id || s.spawn_id;
            return h(
              "div",
              { class: "graph-msg" },
              h(
                "div",
                { class: "graph-msg-meta" },
                h("a", { class: "sess-id", href: href({ mode: null, win: null, p: n.project_id, ref: cid, work: n.work_id }) }, cid),
                h("span", {}, s.state_words),
              ),
              h("div", {}, `${s.agent || "-"}${s.model ? ` (${shortModel(s.model)})` : ""}`),
            );
          }),
          !active.length ? h("p", { class: "empty" }, "No active sessions.") : null,
        );
      } else {
        const sv = await api("session", { project: n.project_id, ref: n.ref });
        if (mine !== drawerLoad) return;
        const t = sv.triage;
        const cmds = [];
        if (t.attach_command) {
          cmds.push(copyButton({ label: "Attach", text: t.attach_command, ico: "copy", cmd: t.attach_command }));
        }
        if (t.message_command) {
          cmds.push(copyButton({ label: "Message", text: t.message_command, ico: "copy", cmd: t.message_command }));
        }
        const turns = (sv.turns || []).filter((x) => x.role === "user" || x.role === "assistant").slice(-2);
        fill(
          drawerBody,
          h(
            "div",
            { class: "graph-drawer-meta" },
            agentModelText(n) ? h("span", {}, agentModelText(n)) : null,
            h("span", {}, n.state_words || n.state),
            n.cost_usd !== null && n.cost_usd !== undefined ? h("span", { class: "mono" }, fmtUsd(n.cost_usd)) : null,
          ),
          cmds.length ? h("div", { class: "graph-drawer-cmds" }, ...cmds) : null,
          turns.length ? h("div", { class: "graph-drawer-sec" }, "Latest") : null,
          ...turns.map((item) =>
            h(
              "div",
              { class: "graph-msg" },
              h("div", { class: "graph-msg-meta" }, h("span", {}, item.role === "user" ? "User" : "Assistant")),
              item.text ? markdown(item.text) : null,
            ),
          ),
          !turns.length && sv.notes.length ? h("p", { class: "empty" }, sv.notes[0]) : null,
        );
      }
    } catch (error) {
      if (mine === drawerLoad) fill(drawerBody, h("p", { class: "error" }, error.message));
    }
  }

  function showHtmlTip(sx, sy, headText, lines) {
    fill(tipEl, h("div", { class: "g-tip-head" }, headText), ...lines.map((l) => h("div", { class: "g-tip-line" }, l)));
    tipEl.hidden = false;
    const cw = wrap.clientWidth || 960;
    const ch = wrap.clientHeight || 560;
    const tw = tipEl.offsetWidth || 200;
    const th = tipEl.offsetHeight || 54;
    let x = sx + 14;
    if (x + tw > cw - 8) x = sx - tw - 14;
    x = Math.max(8, Math.min(cw - tw - 8, x));
    const y = Math.max(8, Math.min(ch - th - 8, sy - 18));
    tipEl.style.translate = `${Math.round(x)}px ${Math.round(y)}px`;
  }

  function hideTip() {
    tipEl.hidden = true;
  }

  function showExpandMenu(sx, sy, refId, hiddenCount, origin) {
    hideTip();
    const mk = (label, step) =>
      h(
        "button",
        {
          class: "btn",
          type: "button",
          onclick: (ev) => {
            ev.stopPropagation();
            closeMenu();
            onExpand(refId, step, origin);
          },
        },
        label,
      );
    fill(menuEl, mk(`+${GRAPH_EXPAND_STEP}`, GRAPH_EXPAND_STEP), mk(`All (${hiddenCount})`, hiddenCount));
    menuEl.hidden = false;
    const cw = wrap.clientWidth || 960;
    const ch = wrap.clientHeight || 560;
    const mw = menuEl.offsetWidth || 120;
    const mh = menuEl.offsetHeight || 36;
    const x = Math.max(8, Math.min(cw - mw - 8, sx - mw / 2));
    const y = Math.max(8, Math.min(ch - mh - 8, sy + 14));
    menuEl.style.translate = `${Math.round(x)}px ${Math.round(y)}px`;
  }

  let mountedShell = false;

  const fetchGraph = async () => {
    const seq = ++readSeq;
    const body = await api("graph", {
      project: r.p || r.project,
      window: r.win,
      work: r.work,
      ref: r.ref,
      expand: expanded.size
        ? [...expanded.entries()]
            .sort((a, b) => a[0].localeCompare(b[0]))
            .map(([id, n]) => `${id}:${n}`)
            .join(",")
        : null,
    });
    if (seq !== readSeq || !view.current()) return null;
    return body;
  };

  const onExpand = async (refId, step = GRAPH_EXPAND_STEP, origin = null) => {
    if (!refId) return;
    pendingOrigin = origin;
    expanded.set(refId, (expanded.get(refId) || 0) + step);
    const body = await fetchGraph();
    if (body) draw(body);
  };

  const draw = (body) => {
    if (!view.current()) return;
    scopeSpan.textContent = body.scope_label;
    if (!body.nodes.length) {
      mountedShell = false;
      liveGraph = null;
      ui.mainKey = "";
      fill(main, bar, h("div", { class: "main" }, h("div", { class: "empty-card" }, `No sessions in ${body.scope_label} (${body.window}).`)));
      return;
    }
    if (!mountedShell) {
      fill(main, bar, wrap);
      mountedShell = true;
    }

    const key = graphStructureKey(body);
    if (key === ui.mainKey && liveGraph) {
      liveGraph.update(body);
      return;
    }
    if (liveGraph && liveGraph.isInteracting()) {
      pendingBody = body;
      return;
    }
    pendingBody = null;
    const prev = liveGraph ? liveGraph.snapshot() : null;
    const origin = pendingOrigin;
    pendingOrigin = null;
    ui.mainKey = key;
    stopGraphForce();
    liveGraph = mountGraphSvg({
      svgHost,
      wrap,
      body,
      prev,
      expandOrigin: origin,
      selectedId,
      onExpand,
      showHtmlTip,
      hideTip,
      showExpandMenu,
      closeMenu,
      openNodeDrawer,
      closeDrawer,
      onPinChange: (hasPinned) => {
        resetBtn.hidden = !hasPinned;
      },
      onInteractEnd: () => {
        if (pendingBody) {
          const deferred = pendingBody;
          pendingBody = null;
          draw(deferred);
        }
      },
    });
    if (search.input.value.trim()) search.refresh();
  };

  resetBtn.addEventListener("click", () => {
    if (liveGraph) liveGraph.resetLayout();
  });
  fitBtn.addEventListener("click", () => {
    if (liveGraph) liveGraph.fit();
  });

  const initial = await fetchGraph();
  if (initial) draw(initial);
  polls(view, async () => {
    const next = await fetchGraph();
    if (next) draw(next);
  });
}

function mountGraphSvg({
  svgHost,
  wrap,
  body,
  prev,
  expandOrigin,
  selectedId,
  onExpand,
  showHtmlTip,
  hideTip,
  showExpandMenu,
  closeMenu,
  openNodeDrawer,
  closeDrawer,
  onPinChange,
  onInteractEnd,
}) {
  const svg = svgEl("svg", { class: "graph-svg", role: "img", "aria-label": `Session graph for ${body.scope_label}` });
  const viewport = svgEl("g", {});
  const haloLayer = svgEl("g", {});
  const edgeLayer = svgEl("g", {});
  const nodeLayer = svgEl("g", {});
  viewport.append(haloLayer, edgeLayer, nodeLayer);
  svg.append(viewport);
  fill(svgHost, svg);

  const W = Math.max(640, wrap.clientWidth || 960);
  const H = Math.max(420, wrap.clientHeight || 560);
  const cx = W / 2;
  const cy = H / 2;

  const nodes = body.nodes.map((n) => ({
    ...n,
    x: cx,
    y: cy,
    ax: null,
    ay: null,
    vx: 0,
    vy: 0,
    fixed: false,
    pinned: false,
    cluster: n.work_id ? `${n.project_id}:${n.work_id}` : "",
  }));
  const byId = new Map(nodes.map((n) => [n.id, n]));
  const edges = body.edges
    .map((e) => ({ ...e, a: byId.get(e.source), b: byId.get(e.target) }))
    .filter((e) => e.a && e.b);

  const parentOf = new Map();
  for (const e of edges) parentOf.set(e.b.id, e.a);

  // Organize top-level clusters (Work hubs + loose Sessions) in reading order by
  // activity priority first (waiting/unread -> working -> warm -> cold/closed),
  // then most recently active first.
  const workNodes = nodes.filter((n) => n.kind === "work");
  const rootNodes = nodes
    .filter((n) => n.kind === "work" || (n.kind === "session" && !parentOf.has(n.id)))
    .sort((a, b) => {
      const ra = a.activity_rank ?? 3;
      const rb = b.activity_rank ?? 3;
      if (ra !== rb) return ra - rb;
      const la = a.last_active || "";
      const lb = b.last_active || "";
      if (la !== lb) return lb.localeCompare(la);
      return a.label.localeCompare(b.label);
    });

  const cols = Math.max(1, Math.min(4, Math.ceil(Math.sqrt(rootNodes.length * 1.35))));
  const colGap = 310;
  const rowGap = 270;
  const rows = Math.ceil(rootNodes.length / cols);
  const startX = cx - ((cols - 1) * colGap) / 2;
  const startY = cy - ((rows - 1) * rowGap) / 2;

  rootNodes.forEach((n, i) => {
    const col = i % cols;
    const row = Math.floor(i / cols);
    n.ax = startX + col * colGap;
    n.ay = startY + row * rowGap;
    n.x = n.ax;
    n.y = n.ay;
  });

  const childIndex = new Map();
  const nextAngle = (pid) => {
    const k = childIndex.get(pid) || 0;
    childIndex.set(pid, k + 1);
    return k * 2.39996; // golden angle
  };

  for (const n of nodes) {
    if (prev && prev.pos.has(n.id)) {
      const saved = prev.pos.get(n.id);
      n.x = saved.x;
      n.y = saved.y;
      if (prev.pinned && prev.pinned.has(n.id)) {
        n.pinned = true;
        n.fixed = true;
      }
      continue;
    }
    if (n.ax !== null) continue;
    const p = parentOf.get(n.id);
    if (prev && expandOrigin) {
      const ang = nextAngle("__expand__");
      n.x = expandOrigin.x + Math.cos(ang) * 28;
      n.y = expandOrigin.y + Math.sin(ang) * 28;
    } else if (p) {
      const ang = nextAngle(p.id);
      const dist = n.kind === "session" ? 116 : n.kind === "lead" ? 94 : 68;
      n.x = p.x + Math.cos(ang) * dist;
      n.y = p.y + Math.sin(ang) * dist;
    }
  }
  if (onPinChange) onPinChange(nodes.some((n) => n.pinned));

  // Cluster halos
  const clusterMembers = new Map();
  for (const wn of workNodes) clusterMembers.set(wn.cluster, [wn]);
  for (const n of nodes) {
    if (n.kind !== "work" && n.cluster && clusterMembers.has(n.cluster)) {
      clusterMembers.get(n.cluster).push(n);
    }
  }
  const haloEls = workNodes.map((wn) => {
    const circle = svgEl("circle", { class: "cluster-halo", cx: "0", cy: "0", r: "0" });
    haloLayer.append(circle);
    return { cluster: wn.cluster, el: circle };
  });

  // Camera
  const cam = { x: 0, y: 0, k: 1 };
  const toScreen = (wx, wy) => ({ sx: wx * cam.k + cam.x, sy: wy * cam.k + cam.y });
  const applyCam = () => {
    viewport.setAttribute("transform", `translate(${cam.x.toFixed(1)},${cam.y.toFixed(1)}) scale(${cam.k.toFixed(3)})`);
    svg.classList.toggle("zoom-far", cam.k < 0.72);
  };

  function showNodeTip(n) {
    const meta = [];
    if (n.kind === "work") {
      meta.push(`Project: ${n.project_name}`);
    } else if (n.kind === "more") {
      if (n.sublabel) meta.push(n.sublabel);
    } else {
      const am = agentModelText(n);
      if (am) meta.push(am);
      const parts = [n.state_words || n.state];
      if (n.cost_usd !== null && n.cost_usd !== undefined) parts.push(fmtUsd(n.cost_usd));
      if (n.cache_hit_pct !== null && n.cache_hit_pct !== undefined) parts.push(`${n.cache_hit_pct}% cache`);
      meta.push(parts.join(" · "));
    }
    if (n.kind === "more") meta.push("Click to expand");
    else if (n.kind !== "spawn") meta.push("Click to preview · double-click to open");
    const { sx, sy } = toScreen(n.x, n.y);
    showHtmlTip(sx, sy, n.label, meta);
  }

  // Edges
  const edgeViews = edges.map((e) => {
    const cls = e.kind === "work" ? "edge-work" : "edge-spawn";
    const width = e.kind === "spawn" ? Math.min(2.6, Math.max(1.1, 1.1 + Math.log10(1 + (e.weight || 0.15) * 4))) : 1.4;
    const line = svgEl("line", { class: cls, "stroke-width": width.toFixed(2) });
    edgeLayer.append(line);
    return { e, line };
  });

  // Nodes
  let dragged = null;
  let dragStart = null;
  let didDrag = false;

  const nodeViews = nodes.map((n) => {
    const classes = ["g-node", `g-${n.kind}`, n.state, !n.live ? "faded" : "", n.id === selectedId ? "g-selected" : ""].filter(Boolean).join(" ");
    const g = svgEl("g", { class: classes });

    if (n.kind === "work") {
      const label = truncate(n.label, 22);
      const rectW = Math.max(112, label.length * 7.2 + 24);
      g.append(
        svgEl("rect", { x: String(-rectW / 2), y: "-19", width: String(rectW), height: "38", rx: "8" }),
        svgEl("text", { class: "g-title", y: "-2" }, label),
        svgEl("text", { class: "g-sub", y: "12" }, truncate(n.sublabel || n.project_name, 20)),
      );
    } else if (n.kind === "session" || n.kind === "lead") {
      const radius = n.kind === "session" ? 33 : 28;
      g.append(
        svgEl("circle", { r: String(radius) }),
        svgEl("text", { class: "g-id", y: "-2" }, truncate(n.label, 10)),
        svgEl("text", { class: "g-sub", y: "12" }, truncate(n.agent || "", n.kind === "session" ? 13 : 11)),
      );
    } else if (n.kind === "more") {
      const pillW = Math.max(36, n.label.length * 7 + 14);
      g.append(
        svgEl("rect", { x: String(-pillW / 2), y: "-10", width: String(pillW), height: "20", rx: "10" }),
        svgEl("text", { y: "0" }, n.label),
      );
    } else {
      g.append(
        svgEl("circle", { r: "8" }),
        svgEl("text", { y: "20" }, truncate(n.label, 14)),
      );
    }

    g.addEventListener("mouseenter", () => showNodeTip(n));
    g.addEventListener("mouseleave", hideTip);
    g.addEventListener("pointerdown", (ev) => {
      if (ev.button !== 0) return;
      ev.stopPropagation();
      dragged = n;
      dragStart = { x: ev.clientX, y: ev.clientY };
      didDrag = false;
      n.fixed = true;
      g.setPointerCapture(ev.pointerId);
      runForce(180);
    });
    g.addEventListener("pointermove", (ev) => {
      if (dragged !== n) return;
      if (Math.hypot(ev.clientX - dragStart.x, ev.clientY - dragStart.y) > 4) didDrag = true;
      const rect = svg.getBoundingClientRect();
      n.x = (ev.clientX - rect.left - cam.x) / cam.k;
      n.y = (ev.clientY - rect.top - cam.y) / cam.k;
      n.vx = 0;
      n.vy = 0;
      paintPositions();
    });
    const endNodeDrag = (cancelled) => {
      if (dragged !== n) return;
      if (!cancelled && didDrag) {
        n.pinned = true;
        n.fixed = true;
        if (onPinChange) onPinChange(true);
      } else {
        n.fixed = n.pinned;
      }
      dragged = null;
      if (!cancelled && !didDrag && n.kind !== "spawn") {
        const { sx, sy } = toScreen(n.x, n.y);
        if (n.kind === "more") {
          const hiddenCount = parseInt(n.label.replace(/\D/g, ""), 10) || GRAPH_EXPAND_STEP;
          if (!n.ref) return;
          const origin = { x: n.x, y: n.y };
          if (hiddenCount <= GRAPH_EXPAND_STEP) {
            closeMenu();
            onExpand(n.ref, hiddenCount, origin);
          } else {
            showExpandMenu(sx, sy, n.ref, hiddenCount, origin);
          }
        } else if (n.kind === "work" || n.ref) {
          openNodeDrawer(n, sx, sy);
        }
      }
      if (onInteractEnd) onInteractEnd();
    };
    g.addEventListener("pointerup", () => endNodeDrag(false));
    g.addEventListener("pointercancel", () => endNodeDrag(true));
    if (n.kind !== "spawn" && n.kind !== "more") {
      g.addEventListener("dblclick", (ev) => {
        ev.stopPropagation();
        if (n.kind === "work") {
          location.hash = href({ mode: null, win: null, p: n.project_id, work: n.work_id }).slice(1);
        } else if (n.ref) {
          location.hash = href({ mode: null, win: null, p: n.project_id, ref: n.ref, work: n.work_id }).slice(1);
        }
      });
    }

    nodeLayer.append(g);
    return { n, g };
  });

  // Pan & zoom
  let panning = null;
  let panMoved = false;
  svg.addEventListener("pointerdown", (ev) => {
    if (ev.button !== 0 || dragged) return;
    closeMenu();
    panMoved = false;
    panning = { x: ev.clientX - cam.x, y: ev.clientY - cam.y, sx: ev.clientX, sy: ev.clientY };
    svg.setPointerCapture(ev.pointerId);
  });
  svg.addEventListener("pointermove", (ev) => {
    if (!panning) return;
    if (Math.hypot(ev.clientX - panning.sx, ev.clientY - panning.sy) > 4) panMoved = true;
    cam.x = ev.clientX - panning.x;
    cam.y = ev.clientY - panning.y;
    applyCam();
  });
  const endPan = (cancelled) => {
    if (!panning) return;
    if (!cancelled && !panMoved) closeDrawer();
    panning = null;
    if (onInteractEnd) onInteractEnd();
  };
  svg.addEventListener("pointerup", () => endPan(false));
  svg.addEventListener("pointercancel", () => endPan(true));
  svg.addEventListener(
    "wheel",
    (ev) => {
      ev.preventDefault();
      closeMenu();
      const rect = svg.getBoundingClientRect();
      const mx = ev.clientX - rect.left;
      const my = ev.clientY - rect.top;
      const factor = ev.deltaY < 0 ? 1.12 : 0.89;
      const nextK = Math.min(2.4, Math.max(0.3, cam.k * factor));
      const ratio = nextK / cam.k;
      cam.x = mx - (mx - cam.x) * ratio;
      cam.y = my - (my - cam.y) * ratio;
      cam.k = nextK;
      applyCam();
    },
    { passive: false },
  );

  // Force simulation
  function stepForce() {
    for (let i = 0; i < nodes.length; i++) {
      const a = nodes[i];
      for (let j = i + 1; j < nodes.length; j++) {
        const b = nodes[j];
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let d2 = dx * dx + dy * dy;
        if (d2 < 1) {
          dx = 0.5;
          dy = 0.5;
          d2 = 0.5;
        }
        const sameCluster = a.cluster && a.cluster === b.cluster;
        const workBoost = a.kind === "work" || b.kind === "work" ? 2.4 : 1;
        const rep = (sameCluster ? 3800 : 14000) * workBoost;
        const f = rep / d2;
        const dist = Math.sqrt(d2);
        const fx = (dx / dist) * f;
        const fy = (dy / dist) * f;
        if (!a.fixed) {
          a.vx -= fx;
          a.vy -= fy;
        }
        if (!b.fixed) {
          b.vx += fx;
          b.vy += fy;
        }
      }
    }
    for (const e of edges) {
      const dx = e.b.x - e.a.x;
      const dy = e.b.y - e.a.y;
      const dist = Math.max(1, Math.hypot(dx, dy));
      const ideal = e.kind === "work" ? 126 : e.b.kind === "lead" ? 96 : 72;
      const k = e.kind === "work" ? 0.032 : 0.042;
      const f = (dist - ideal) * k;
      const fx = (dx / dist) * f;
      const fy = (dy / dist) * f;
      if (!e.a.fixed) {
        e.a.vx += fx;
        e.a.vy += fy;
      }
      if (!e.b.fixed) {
        e.b.vx -= fx;
        e.b.vy -= fy;
      }
    }
    let maxV = 0;
    for (const n of nodes) {
      if (n.fixed) continue;
      if (n.ax !== null && n.ay !== null) {
        n.vx = (n.vx + (n.ax - n.x) * 0.014) * 0.86;
        n.vy = (n.vy + (n.ay - n.y) * 0.014) * 0.86;
      } else {
        n.vx *= 0.86;
        n.vy *= 0.86;
      }
      n.x += Math.max(-18, Math.min(18, n.vx));
      n.y += Math.max(-18, Math.min(18, n.vy));
      const v = Math.hypot(n.vx, n.vy);
      if (v > maxV) maxV = v;
    }
    return maxV;
  }

  function paintPositions() {
    for (const { cluster, el } of haloEls) {
      const members = clusterMembers.get(cluster) || [];
      if (members.length < 2) {
        el.setAttribute("r", "0");
        continue;
      }
      let sx = 0;
      let sy = 0;
      for (const m of members) {
        sx += m.x;
        sy += m.y;
      }
      const mx = sx / members.length;
      const my = sy / members.length;
      let maxR = 0;
      for (const m of members) {
        const d = Math.hypot(m.x - mx, m.y - my) + (m.kind === "work" ? 54 : 34);
        if (d > maxR) maxR = d;
      }
      el.setAttribute("cx", mx.toFixed(1));
      el.setAttribute("cy", my.toFixed(1));
      el.setAttribute("r", maxR.toFixed(1));
    }
    for (const ev of edgeViews) {
      ev.line.setAttribute("x1", ev.e.a.x.toFixed(1));
      ev.line.setAttribute("y1", ev.e.a.y.toFixed(1));
      ev.line.setAttribute("x2", ev.e.b.x.toFixed(1));
      ev.line.setAttribute("y2", ev.e.b.y.toFixed(1));
    }
    for (const { n, g } of nodeViews) {
      g.setAttribute("transform", `translate(${n.x.toFixed(1)},${n.y.toFixed(1)})`);
    }
  }

  function runForce(ticks) {
    stopGraphForce();
    let left = ticks;
    const loop = () => {
      const maxV = stepForce();
      paintPositions();
      left -= 1;
      if (left > 0 && (maxV > 0.08 || dragged)) ui.graphRaf = requestAnimationFrame(loop);
      else ui.graphRaf = 0;
    };
    ui.graphRaf = requestAnimationFrame(loop);
  }

  function fitGraph() {
    let minX = Infinity;
    let maxX = -Infinity;
    let minY = Infinity;
    let maxY = -Infinity;
    for (const n of nodes) {
      const pad = n.kind === "work" ? 72 : n.kind === "spawn" ? 28 : 44;
      if (n.x - pad < minX) minX = n.x - pad;
      if (n.x + pad > maxX) maxX = n.x + pad;
      if (n.y - pad < minY) minY = n.y - pad;
      if (n.y + pad > maxY) maxY = n.y + pad;
    }
    const cw = wrap.clientWidth || W;
    const ch = wrap.clientHeight || H;
    const bw = Math.max(120, maxX - minX);
    const bh = Math.max(120, maxY - minY);
    cam.k = Math.min(1.2, Math.max(0.35, Math.min((cw - 48) / bw, (ch - 48) / bh)));
    cam.x = cw / 2 - ((minX + maxX) / 2) * cam.k;
    cam.y = ch / 2 - ((minY + maxY) / 2) * cam.k;
    applyCam();
  }

  // Initial settle or smooth outward burst from clicked +N pill
  if (prev) {
    const newNodes = [];
    for (const n of nodes) {
      if (prev.pos.has(n.id)) n.fixed = true;
      else newNodes.push(n);
    }
    for (let i = 0; i < 40; i++) stepForce();
    for (const n of nodes) n.fixed = n.pinned;
    cam.x = prev.cam.x;
    cam.y = prev.cam.y;
    cam.k = prev.cam.k;
    applyCam();

    if (expandOrigin && newNodes.length) {
      const targets = new Map(newNodes.map((n) => [n.id, { x: n.x, y: n.y }]));
      const t0 = performance.now();
      const dur = 220;
      const tickBurst = (now) => {
        const raw = Math.min(1, (now - t0) / dur);
        const ease = 1 - (1 - raw) ** 3;
        for (const n of newNodes) {
          const t = targets.get(n.id);
          n.x = expandOrigin.x + (t.x - expandOrigin.x) * ease;
          n.y = expandOrigin.y + (t.y - expandOrigin.y) * ease;
        }
        paintPositions();
        if (raw < 1) ui.graphRaf = requestAnimationFrame(tickBurst);
        else ui.graphRaf = 0;
      };
      tickBurst(t0);
    } else {
      paintPositions();
    }
  } else {
    for (let i = 0; i < 150; i++) stepForce();
    paintPositions();
    fitGraph();
  }

  let foundViews = [];

  return {
    fit: fitGraph,
    isInteracting: () => Boolean(dragged || panning),
    resetLayout() {
      for (const n of nodes) {
        n.pinned = false;
        n.fixed = false;
        if (n.ax !== null && n.ay !== null) {
          n.vx = (n.ax - n.x) * 0.1;
          n.vy = (n.ay - n.y) * 0.1;
        }
      }
      if (onPinChange) onPinChange(false);
      runForce(180);
    },
    setSelected(id) {
      for (const v of nodeViews) v.g.classList.toggle("g-selected", v.n.id === id);
    },
    applyFind(q) {
      const lower = q.toLowerCase();
      foundViews = [];
      for (const v of nodeViews) v.g.classList.remove("g-dim", "g-hit");
      if (!lower) {
        hideTip();
        return 0;
      }
      for (const v of nodeViews) {
        const hay = [v.n.label, v.n.agent, v.n.model, v.n.sublabel, v.n.project_name, v.n.work_id, v.n.ref]
          .filter(Boolean)
          .join(" ")
          .toLowerCase();
        if (hay.includes(lower)) foundViews.push(v);
        else v.g.classList.add("g-dim");
      }
      return foundViews.length;
    },
    jumpFind(idx) {
      for (const v of foundViews) v.g.classList.remove("g-hit");
      if (idx < 0 || !foundViews[idx]) {
        hideTip();
        return;
      }
      const hit = foundViews[idx];
      hit.g.classList.add("g-hit");
      const cw = wrap.clientWidth || W;
      const ch = wrap.clientHeight || H;
      cam.k = Math.max(cam.k, 1.0);
      cam.x = cw / 2 - hit.n.x * cam.k;
      cam.y = ch / 2 - hit.n.y * cam.k;
      applyCam();
      showNodeTip(hit.n);
    },
    snapshot() {
      return {
        cam: { x: cam.x, y: cam.y, k: cam.k },
        pos: new Map(nodes.map((n) => [n.id, { x: n.x, y: n.y }])),
        pinned: new Set(nodes.filter((n) => n.pinned).map((n) => n.id)),
      };
    },
    update(nextBody) {
      const nextById = new Map(nextBody.nodes.map((n) => [n.id, n]));
      for (const { n, g } of nodeViews) {
        const fresh = nextById.get(n.id);
        if (!fresh) continue;
        n.state = fresh.state;
        n.state_words = fresh.state_words;
        n.live = fresh.live;
        n.cost_usd = fresh.cost_usd;
        n.cache_hit_pct = fresh.cache_hit_pct;
        if (n.kind === "more" && (fresh.label !== n.label || fresh.sublabel !== n.sublabel)) {
          n.label = fresh.label;
          n.sublabel = fresh.sublabel;
          const textEl = g.querySelector("text");
          if (textEl) textEl.textContent = n.label;
        }
        // Toggle only state classes so g-selected, g-hit, and g-dim survive 10s polls.
        for (const cls of STATE_CLASSES) g.classList.remove(cls);
        if (n.state) g.classList.add(n.state);
        if (!n.live) g.classList.add("faded");
      }
    },
  };
}
