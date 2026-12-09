// Session detail view: header, Spend & cache popover, More menu, Conversation thread, Spawn tree.

import {
  $,
  api,
  backLink,
  copyButton,
  createSearchJump,
  duration,
  fill,
  fmtTokens,
  fmtUsd,
  h,
  href,
  icon,
  markdown,
  shortModel,
  spawnState,
  svgEl,
  termCopyButton,
  truncate,
  ui,
  wirePopover,
} from "./dom.js";

function spendPopoverAnchor(spend) {
  if (!spend) return null;
  const pillLabel = fmtUsd(spend.total_cost_usd) || (spend.input_tokens ? `${fmtTokens(spend.input_tokens)} tok` : null);
  if (!pillLabel) return null;

  const trigger = h(
    "button",
    { class: "spend-pill", type: "button", title: "Per-session spend and cache hit rate" },
    h("span", {}, pillLabel),
    icon("chev"),
  );

  const tokParts = [
    spend.input_tokens !== null ? `${fmtTokens(spend.input_tokens)} in` : null,
    spend.output_tokens !== null ? `${fmtTokens(spend.output_tokens)} out` : null,
    spend.cache_read_input_tokens !== null ? `${fmtTokens(spend.cache_read_input_tokens)} cache` : null,
  ].filter(Boolean);

  let barSvg = null;
  if (spend.parts.length) {
    let x = 0;
    const rects = spend.parts.map((part, i) => {
      const w = Math.max(1, part.share_pct);
      const rect = svgEl("rect", { x: String(x), y: "0", width: String(Math.min(w, 100 - x)), height: "6", class: `seg-${i % 4}` });
      x = Math.min(100, x + w + 0.6);
      return rect;
    });
    barSvg = svgEl("svg", { class: "spend-bar", viewBox: "0 0 100 6", preserveAspectRatio: "none", "aria-hidden": "true" }, ...rects);
  }

  const spawnsCost =
    spend.total_cost_usd !== null && spend.own_cost_usd !== null
      ? Math.max(0, spend.total_cost_usd - spend.own_cost_usd)
      : null;

  const pop = h(
    "div",
    { class: "popover", hidden: true, role: "dialog", "aria-label": "Session spend and cache" },
    h(
      "div",
      { class: "pop-head" },
      h("span", { class: "pop-title" }, "Spend & cache"),
      spend.cache_hit_pct !== null ? h("span", { class: "pop-cache" }, `${spend.cache_hit_pct}% cache hit`) : null,
    ),
    h("div", { class: "pop-big" }, pillLabel),
    tokParts.length ? h("div", { class: "pop-sub" }, tokParts.join(" · ")) : null,
    barSvg,
    ...spend.parts.map((part) =>
      h(
        "div",
        { class: "pop-row" },
        h("span", { class: "pop-row-label" }, part.label),
        h("span", { class: "pop-row-val" }, `${fmtUsd(part.cost_usd) || "-"} · ${part.share_pct}%`),
      ),
    ),
    spend.own_cost_usd !== null && spawnsCost !== null && spawnsCost > 0
      ? h("div", { class: "pop-foot" }, h("span", {}, `This session ${fmtUsd(spend.own_cost_usd)}`), h("span", {}, `Spawns ${fmtUsd(spawnsCost)}`))
      : null,
  );
  wirePopover(trigger, pop);
  return h("span", { class: "popover-anchor" }, trigger, pop);
}

function moreMenuAnchor(view, r) {
  const t = view.triage;
  const trigger = h("button", { class: "btn", type: "button" }, h("span", {}, "More"), icon("chev"));
  const items = [];
  const addItem = (label, text, preview) => items.push(copyButton({ label, text, cls: "menu-item", preview }));

  if (t.message_command) addItem("Copy message", t.message_command, t.message_command);
  if (t.resume_command) {
    const label = t.resume_command.includes(" --fork ") ? "Copy fork command" : "Copy continue command";
    addItem(label, t.resume_command, t.resume_command);
  }
  if (t.start_from_command) addItem("Copy start-from command", t.start_from_command, t.start_from_command);
  if (r.work) {
    addItem("Copy PR trace", async () => (await api("trace", { project: r.p, work: r.work })).markdown, "Copies Markdown trace");
  }
  if (view.session_id) {
    if (items.length) items.push(h("hr", { class: "menu-sep" }));
    items.push(h("div", { class: "menu-meta", title: "Harness session ID" }, `session ${view.session_id}`));
  }
  const pop = h("div", { class: "menu-pop", hidden: true, role: "menu" }, ...items);
  wirePopover(trigger, pop);
  return h("span", { class: "popover-anchor" }, trigger, pop);
}

export async function showSession({ main, r }) {
  const headBox = h("div", {});
  const treeBox = h("section", {});
  const triageBox = h("section", {}, h("p", { class: "loading" }, "Reading conversation…"));
  const turnsBox = h("section", {});

  const backTarget = r.work ? href({ p: r.p, work: r.work, mode: null }) : href({ mode: null });
  const backText = r.work ? r.work : "Live";

  fill(main, backLink(backText, backTarget), headBox, treeBox, triageBox, turnsBox);
  fill(headBox, h("div", { class: "page-head" }, h("h1", { class: "mono" }, r.ref)));

  await Promise.all([drawSessionData(headBox, triageBox, turnsBox, r), drawTree(treeBox, r)]);
}

async function drawSessionData(headBox, triageBox, turnsBox, r) {
  let view;
  try {
    view = await api("session", { project: r.p, ref: r.ref });
  } catch (error) {
    fill(triageBox, h("p", { class: "error" }, error.message));
    return;
  }
  const t = view.triage;
  const term = t.mux_terminal;
  const modelShort = shortModel(t.model);
  const fullAgent = [t.agent, t.model, t.harness].filter(Boolean).join(" · ");

  let primaryBtn = null;
  if (term && t.attach_command) {
    primaryBtn = copyButton({ label: "Attach", text: t.attach_command, ico: "copy", cmd: t.attach_command });
  } else if (t.resume_command) {
    const label = t.resume_command.includes(" --fork ") ? "Fork" : "Continue";
    primaryBtn = copyButton({ label, text: t.resume_command, ico: "copy", cmd: t.resume_command });
  }

  fill(
    headBox,
    h(
      "div",
      { class: "page-head" },
      h(
        "div",
        {},
        h("h1", { class: "mono" }, r.ref),
        h(
          "div",
          { class: "meta-line" },
          t.agent ? h("span", { title: fullAgent }, t.agent, modelShort ? ` (${modelShort})` : "") : null,
          t.state ? h("span", {}, t.state) : null,
          term ? termCopyButton(term, t.attach_command) : null,
        ),
      ),
      h("div", { class: "head-actions" }, spendPopoverAnchor(view.spend), primaryBtn, moreMenuAnchor(view, r)),
    ),
  );

  const initialTurns = view.turns || [];
  const totalTurns = view.total_turns || initialTurns.length;
  fill(
    triageBox,
    view.notes.length ? h("div", { class: "notes" }, ...view.notes.map((note) => h("div", {}, note))) : null,
  );
  if (!initialTurns.length) {
    fill(turnsBox, !view.notes.length ? h("div", { class: "empty-card" }, "No turns recorded yet.") : null);
    return;
  }

  let loadedAll = initialTurns.length >= totalTurns;
  let allLoading = null;
  let marks = [];

  const isSpawnRef = Boolean(r.ref && r.ref.startsWith("p"));
  const countLabel = (shown, total) => (shown >= total ? `${total}` : `last ${shown} of ${total}`);
  const countSpan = h("span", { class: "sec-count" }, countLabel(initialTurns.length, totalTurns));
  const earlierBtn = h(
    "button",
    { class: "load-earlier", type: "button", hidden: loadedAll },
    `Load ${totalTurns - initialTurns.length} earlier`,
  );
  const threadList = h("div", { class: "conv-thread" });

  function renderTurns(list) {
    const els = buildTurnElements(list, { isSpawnRef, startsAtBeginning: loadedAll });
    fill(threadList, earlierBtn, ...els);
  }

  async function ensureFullLoaded() {
    if (loadedAll) return;
    if (allLoading) return allLoading;
    earlierBtn.disabled = true;
    earlierBtn.textContent = "Loading earlier…";
    allLoading = (async () => {
      try {
        const sheet = $("sheet");
        const prevHeight = sheet.scrollHeight;
        const prevTop = sheet.scrollTop;
        const full = await api("session", { project: r.p, ref: r.ref, mode: "full" });
        loadedAll = true;
        earlierBtn.hidden = true;
        countSpan.textContent = countLabel(full.turns.length, full.turns.length);
        renderTurns(full.turns);
        const delta = sheet.scrollHeight - prevHeight;
        if (delta > 0 && prevTop > 0) sheet.scrollTop = prevTop + delta;
      } catch (error) {
        earlierBtn.disabled = false;
        earlierBtn.textContent = `Couldn't load earlier: ${error.message}`;
      } finally {
        allLoading = null;
      }
    })();
    return allLoading;
  }

  earlierBtn.addEventListener("click", () => ensureFullLoaded());

  function clearMarks() {
    for (const mark of marks) {
      const parent = mark.parentNode;
      if (!parent) continue;
      parent.replaceChild(document.createTextNode(mark.textContent || ""), mark);
      parent.normalize();
    }
    marks = [];
  }

  function highlightMatches(query) {
    clearMarks();
    if (!query) return;
    const lowerQ = query.toLowerCase();
    const walker = document.createTreeWalker(threadList, NodeFilter.SHOW_TEXT, {
      acceptNode(node) {
        if (!node.nodeValue || !node.nodeValue.toLowerCase().includes(lowerQ)) return NodeFilter.FILTER_REJECT;
        const el = node.parentElement;
        if (!el || el.closest(".load-earlier")) return NodeFilter.FILTER_REJECT;
        return NodeFilter.FILTER_ACCEPT;
      },
    });
    const textNodes = [];
    for (let n = walker.nextNode(); n; n = walker.nextNode()) textNodes.push(n);
    for (const node of textNodes) {
      const val = node.nodeValue;
      const lower = val.toLowerCase();
      const frag = document.createDocumentFragment();
      let pos = 0;
      let idx = lower.indexOf(lowerQ, pos);
      while (idx !== -1) {
        if (idx > pos) frag.append(document.createTextNode(val.slice(pos, idx)));
        const m = h("mark", { class: "conv-hit" }, val.slice(idx, idx + query.length));
        marks.push(m);
        frag.append(m);
        pos = idx + query.length;
        idx = lower.indexOf(lowerQ, pos);
      }
      if (pos < val.length) frag.append(document.createTextNode(val.slice(pos)));
      node.parentNode.replaceChild(frag, node);
    }
  }

  const search = createSearchJump({
    placeholder: "Search conversation…",
    ariaLabel: "Search conversation turns",
    debounceMs: 180,
    async onQuery(q) {
      if (!q) {
        clearMarks();
        return 0;
      }
      if (!loadedAll) await ensureFullLoaded();
      if (search.input.value.trim() !== q) return 0;
      highlightMatches(q);
      return { count: marks.length, startAt: Math.max(0, marks.length - 1) };
    },
    onJump(idx) {
      for (const m of marks) m.classList.remove("conv-hit-active");
      if (idx < 0 || !marks[idx]) return;
      const target = marks[idx];
      target.classList.add("conv-hit-active");
      for (let p = target.parentElement; p && p !== threadList; p = p.parentElement) {
        if (p.tagName === "DETAILS") p.open = true;
      }
      target.scrollIntoView({ block: "center" });
    },
  });

  renderTurns(initialTurns);
  fill(
    turnsBox,
    h(
      "div",
      { class: "conv-head" },
      h("div", { class: "conv-title" }, h("span", {}, "Conversation"), countSpan),
      search.el,
    ),
    threadList,
  );
}

function buildTurnElements(list, opts = {}) {
  const out = [];
  let toolBuf = [];
  let seenUser = false;
  const flushTools = () => {
    if (!toolBuf.length) return;
    if (toolBuf.length === 1) {
      out.push(turn(toolBuf[0]));
    } else {
      const first = toolBuf[0].command || "tool";
      const label = `${toolBuf.length} tool calls · ${truncate(first, 56)}`;
      out.push(
        h(
          "details",
          { class: "tool-group" },
          h("summary", {}, icon("chev-side"), h("span", { class: "tool-summary-text" }, label)),
          h("div", { class: "tool-group-body" }, ...toolBuf.map(turn)),
        ),
      );
    }
    toolBuf = [];
  };
  for (const item of list) {
    if (item.role === "tool") {
      toolBuf.push(item);
    } else {
      flushTools();
      const isFirstUser = item.role === "user" && !seenUser && opts.startsAtBeginning;
      if (item.role === "user") seenUser = true;
      out.push(turn(item, { isFirstUser, isSpawnRef: opts.isSpawnRef }));
    }
  }
  flushTools();
  return out;
}

function turn(item, opts = {}) {
  if (item.role === "tool") {
    const title = item.command || "tool result";
    if (item.output === null) {
      return h("div", { class: "tool" }, h("summary", {}, h("span", { class: "tool-summary-text" }, title)));
    }
    const more = item.more_lines ? `\n… ${item.more_lines} more lines` : "";
    return h(
      "details",
      { class: "tool" },
      h("summary", { title }, icon("chev-side"), h("span", { class: "tool-summary-text" }, title)),
      h("pre", {}, item.output + more),
    );
  }
  if (item.role === "annotation") {
    if (item.text && item.text.length > 240) {
      return h(
        "details",
        { class: "tool" },
        h("summary", {}, icon("chev-side"), h("span", { class: "tool-summary-text" }, "Compaction summary")),
        h("div", { class: "disclosure-body" }, markdown(item.text)),
      );
    }
    return h("div", { class: "turn annotation" }, item.text ? markdown(item.text) : "Compaction boundary");
  }
  if (item.role === "injected" || item.role === "carried_context") {
    const label = item.role === "carried_context" ? "Carried context" : "System notice";
    return h(
      "details",
      { class: "tool" },
      h("summary", {}, icon("chev-side"), h("span", { class: "tool-summary-text" }, label)),
      h("div", { class: "disclosure-body" }, item.text ? markdown(item.text) : null),
    );
  }
  const roleLabel =
    item.role === "user"
      ? opts.isFirstUser && opts.isSpawnRef
        ? "Prompt"
        : "User"
      : item.role === "assistant"
        ? "Assistant"
        : item.role;
  return h("div", { class: `turn ${item.role}` }, h("div", { class: "turn-role" }, roleLabel), item.text ? markdown(item.text) : null);
}

// --- Spawn tree ------------------------------------------------------------------------------

async function drawTree(box, r) {
  const list = h("div", {}, h("p", { class: "loading" }, "Reading spawns…"));
  const head = h("div", { class: "panel-head" });
  const countSpan = h("span", { class: "sec-count" }, "");
  head.append(h("span", { class: "conv-title" }, h("span", {}, "Spawns"), countSpan));

  let load = 0;
  let seg = null;

  const read = async () => {
    const mine = ++load;
    const scoped = Boolean(r.work) && !ui.treeAll;
    if (seg) {
      for (const b of seg.querySelectorAll("button")) {
        b.setAttribute("aria-pressed", String((b.dataset.all === "1") === ui.treeAll));
      }
    }
    list.setAttribute("aria-busy", "true");
    let shown;
    let count = 0;
    try {
      const body = await api("tree", { project: r.p, ref: r.ref, work: scoped ? r.work : null });
      const nodes = body.groups.flatMap((group) => group.spawns);
      count = nodes.length;
      shown = nodes.length
        ? h("div", {}, ...nodes.map((node) => treeNode(node, r, scoped)))
        : scoped
          ? h("p", { class: "empty" }, `It spawned nothing on ${r.work}.`)
          : null;
    } catch (error) {
      shown = h("p", { class: "error" }, error.message);
    }
    if (mine !== load) return;
    list.removeAttribute("aria-busy");
    if (!shown) {
      box.hidden = true;
      return;
    }
    box.hidden = false;
    countSpan.textContent = String(count);
    fill(list, shown);
  };

  if (r.work) {
    const choice = (label, all) =>
      h(
        "button",
        {
          type: "button",
          "data-all": all ? "1" : "0",
          onclick: () => {
            ui.treeAll = all;
            read();
          },
        },
        label,
      );
    seg = h("div", { class: "seg", role: "group", "aria-label": "Which spawns" }, choice(`On ${r.work}`, false), choice("All", true));
    head.append(seg);
  }
  fill(box, head, h("div", { class: "panel" }, list));
  await read();
}

function treeNode(node, r, scoped) {
  const children = h("div", { class: "node-children" }, ...node.children.map((child) => treeNode(child, r, scoped)));
  if (!node.children.length) children.hidden = true;
  const skills = node.requested_skills || [];
  const modelShort = shortModel(node.model);
  const row = h(
    "div",
    { class: "node-row" },
    h("a", { class: "sess-id", href: href({ p: r.p, ref: node.spawn_id, work: r.work, mode: null }) }, node.spawn_id),
    h("span", { title: node.model || "" }, node.agent || "-", modelShort ? h("span", { class: "sess-model" }, ` (${modelShort})`) : null),
    spawnState(node.status),
    h("span", { class: "file-meta" }, duration(node.duration_secs)),
    ...skills.map((name) => h("span", { class: "tag" }, `+${name}`)),
    node.launches > 1 ? h("span", { class: "tag" }, `${node.launches} launches`) : null,
    node.desc ? h("span", { class: "node-desc" }, node.desc) : null,
  );
  if (node.nested) {
    const more = h("button", { class: "nested-btn", type: "button", "aria-expanded": "false" }, `+${node.nested} nested`);
    more.addEventListener("click", async () => {
      more.disabled = true;
      try {
        const body = await api("tree", { project: r.p, ref: node.spawn_id, work: scoped ? r.work : null });
        const kids = body.groups.flatMap((group) => group.spawns);
        fill(children, ...kids.map((kid) => treeNode(kid, r, scoped)));
        children.hidden = !kids.length;
        more.remove();
      } catch (error) {
        more.disabled = false;
        more.textContent = `Couldn't read: ${error.message}`;
      }
    });
    row.append(more);
  }
  return h("div", { class: "node" }, row, children);
}
