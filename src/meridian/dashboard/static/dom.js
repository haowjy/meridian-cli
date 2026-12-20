// Shared DOM, formatting, routing, API, copy, popover, and search-jump helpers.
// State rules live in Meridian's ops layer; this module only formats and wires UI.

export const POLL_MS = 10000;
const SVG_NS = "http://www.w3.org/2000/svg";

export const ui = {
  overviewKey: "",
  overviewProject: null,
  overviewBody: null,
  workCacheKey: "",
  workCacheBody: null,
  mainKey: "",
  railLoad: 0,
  mainLoad: 0,
  mainPolls: null,
  showRecent: false,
  showLoose: false,
  showIdle: false,
  showStopped: false,
  treeAll: false,
  graphRaf: 0,
  graphCleanup: null,
  refreshing: false,
  projects: new Map(),
  modelAliases: {},
};

export function stopGraphForce() {
  if (ui.graphRaf) {
    cancelAnimationFrame(ui.graphRaf);
    ui.graphRaf = 0;
  }
}

export const $ = (id) => document.getElementById(id);

export function h(tag, attrs, ...kids) {
  const el = document.createElement(tag);
  for (const [key, value] of Object.entries(attrs || {})) {
    if (value === null || value === undefined || value === false) continue;
    if (key === "class") el.className = value;
    else if (key.startsWith("on")) el.addEventListener(key.slice(2), value);
    else el.setAttribute(key, value === true ? "" : String(value));
  }
  for (const kid of kids.flat(Infinity)) {
    if (kid === null || kid === undefined || kid === false) continue;
    el.append(kid instanceof Node ? kid : String(kid));
  }
  return el;
}

export function svgEl(tag, attrs, ...kids) {
  const el = document.createElementNS(SVG_NS, tag);
  for (const [key, value] of Object.entries(attrs || {})) {
    if (value === null || value === undefined || value === false) continue;
    el.setAttribute(key, String(value));
  }
  for (const kid of kids.flat(Infinity)) {
    if (kid) el.append(kid);
  }
  return el;
}

export function icon(name) {
  const base = {
    class: "ico",
    viewBox: "0 0 16 16",
    fill: "none",
    stroke: "currentColor",
    "stroke-width": "1.5",
    "stroke-linecap": "round",
    "stroke-linejoin": "round",
    "aria-hidden": "true",
  };
  if (name === "folder") {
    return svgEl("svg", base, svgEl("path", { d: "M2 4.5A1.5 1.5 0 0 1 3.5 3h3l1.3 1.5h4.7A1.5 1.5 0 0 1 14 6v6a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 2 12V4.5Z" }));
  }
  if (name === "term") {
    return svgEl("svg", base, svgEl("rect", { x: "2", y: "3", width: "12", height: "10", rx: "2" }), svgEl("path", { d: "M5 6.5 7 8l-2 1.5M8.5 9.5H11" }));
  }
  if (name === "moon") {
    return svgEl("svg", base, svgEl("path", { d: "M13.2 9.6A5.5 5.5 0 0 1 6.4 2.8a5.5 5.5 0 1 0 6.8 6.8Z" }));
  }
  if (name === "sun") {
    return svgEl(
      "svg",
      base,
      svgEl("circle", { cx: "8", cy: "8", r: "2.8" }),
      svgEl("path", { d: "M8 1.8v1.4M8 12.8v1.4M1.8 8h1.4M12.8 8h1.4M3.6 3.6l1 1M11.4 11.4l1 1M12.4 3.6l-1 1M4.6 11.4l-1 1" }),
    );
  }
  if (name === "copy") {
    return svgEl(
      "svg",
      base,
      svgEl("rect", { x: "5.5", y: "5.5", width: "8", height: "8", rx: "1.5" }),
      svgEl("path", { d: "M3.5 10.5H3a1.5 1.5 0 0 1-1.5-1.5V3A1.5 1.5 0 0 1 3 1.5h6A1.5 1.5 0 0 1 10.5 3v.5" }),
    );
  }
  if (name === "chev" || name === "chev-side") {
    return svgEl(
      "svg",
      {
        class: name === "chev-side" ? "chev side" : "chev",
        viewBox: "0 0 14 14",
        fill: "none",
        stroke: "currentColor",
        "stroke-width": "1.6",
        "stroke-linecap": "round",
        "stroke-linejoin": "round",
        "aria-hidden": "true",
      },
      svgEl("path", { d: "M3.5 5.25 7 8.75l3.5-3.5" }),
    );
  }
  return svgEl("svg", base);
}

export function fill(el, ...kids) {
  el.replaceChildren(...kids.flat(Infinity).filter((kid) => kid !== null && kid !== undefined && kid !== false));
}

// --- Routes ----------------------------------------------------------------------------------

export function route() {
  const p = new URLSearchParams(location.hash.slice(1));
  const project = p.get("project") || "all";
  const win = p.get("win");
  return {
    project,
    p: p.get("p") || (project !== "all" ? project : null),
    work: p.get("work"),
    loose: p.get("loose") === "1",
    tab: p.get("tab"),
    ref: p.get("ref"),
    file: p.get("file"),
    view: p.get("view"),
    mode: p.get("mode") === "graph" ? "graph" : "list",
    win: win === "24h" || win === "7d" ? win : "live",
  };
}

// Carries project, mode, and win by default; pass mode: null / win: null to leave Graph.
export function href(params) {
  const r = route();
  const out = new URLSearchParams();
  const merged = {
    project: r.project === "all" ? null : r.project,
    mode: r.mode === "graph" ? "graph" : null,
    win: r.mode === "graph" && r.win !== "live" ? r.win : null,
    ...params,
  };
  if (merged.mode !== "graph") merged.win = null;
  for (const [key, value] of Object.entries(merged)) {
    if (value !== null && value !== undefined && value !== "" && value !== false) out.set(key, value);
  }
  const str = out.toString();
  return str ? "#" + str : "#";
}

export function backLink(label, targetHref) {
  return h("a", { class: "back-link", href: targetHref }, `‹ ${label}`);
}

export function projectName(id) {
  return ui.projects.get(id)?.name || id;
}

// --- Server ----------------------------------------------------------------------------------

export async function api(path, params) {
  const query = new URLSearchParams();
  for (const [key, value] of Object.entries(params || {})) {
    if (value !== null && value !== undefined && value !== "") query.set(key, value);
  }
  const url = "api/" + path + (query.size ? "?" + query.toString() : "");
  const res = await fetch(url, { headers: { Accept: "application/json" } });
  noticeUpgrade(res);
  let body;
  try {
    body = await res.json();
  } catch {
    body = { error: `${res.status} ${res.statusText}` };
  }
  if (!res.ok) throw new Error(body.error || `${res.status} ${res.statusText}`);
  return body;
}

function noticeUpgrade(res) {
  const installed = res.headers.get("X-Meridian-Installed");
  const banner = $("banner");
  if (!installed || !banner.hidden) return;
  fill(
    banner,
    h("strong", {}, `Meridian ${installed} is installed.`),
    " Restart to read newer state: ",
    h("code", {}, "meridian dashboard"),
    h("button", { class: "banner-close", type: "button", "aria-label": "Hide notice", title: "Hide", onclick: () => banner.classList.add("dismissed") }, "×"),
  );
  banner.hidden = false;
}

export function setStatus(text) {
  const el = $("status");
  if (!text) {
    el.textContent = "";
    el.hidden = true;
    return;
  }
  el.textContent = text;
  el.hidden = false;
}

export function polls(view, refresh) {
  if (view.current()) ui.mainPolls = refresh;
}

export function swap(view, key, build) {
  const { main } = view;
  if (!view.current() || key === ui.mainKey) return;
  ui.mainKey = key;
  const sheet = $("sheet");
  const top = sheet.scrollTop;
  fill(main, ...build());
  sheet.scrollTop = top;
}

// --- Formatting ------------------------------------------------------------------------------

export function ago(iso) {
  if (!iso) return "-";
  const seconds = Math.max(0, (Date.now() - Date.parse(iso)) / 1000);
  if (Number.isNaN(seconds)) return "-";
  if (seconds < 60) return `${Math.floor(seconds)}s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h`;
  return `${Math.floor(seconds / 86400)}d`;
}

export function duration(secs) {
  if (secs === null || secs === undefined) return "-";
  const total = Math.floor(secs);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const rest = total % 60;
  if (hours) return `${hours}h${String(minutes).padStart(2, "0")}m`;
  if (minutes) return `${minutes}m${String(rest).padStart(2, "0")}s`;
  return `${rest}s`;
}

export function size(bytes) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

export function shortModel(model) {
  if (!model) return "";
  const lower = model.toLowerCase();
  const bare = lower.includes("/") ? lower.slice(lower.lastIndexOf("/") + 1) : lower;
  const tierless = bare.replace(/-(none|minimal|low|medium|high|xhigh|max)$/, "");
  const alias = ui.modelAliases[lower] || ui.modelAliases[bare] || ui.modelAliases[tierless];
  if (alias) return alias;
  const rawBare = model.includes("/") ? model.slice(model.lastIndexOf("/") + 1) : model;
  return rawBare.length > 24 ? rawBare.slice(0, 22) + "…" : rawBare;
}

export function fmtTokens(n) {
  if (n === null || n === undefined) return null;
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${Math.round(n / 1_000)}k`;
  return String(n);
}

export function fmtUsd(v) {
  if (v === null || v === undefined) return null;
  if (v >= 0.01) return `$${v.toFixed(2)}`;
  return `$${v.toFixed(4)}`;
}

export function truncate(text, max) {
  if (!text) return "";
  return text.length > max ? text.slice(0, max - 1) + "…" : text;
}

export function termLabel(term) {
  if (!term) return null;
  return term.name || term.id || null;
}

export function dot(cls) {
  return h("span", { class: `dot ${cls}`, "aria-hidden": "true" });
}

export function sessionStateLabel(session) {
  const kids = session.active_children;
  return h(
    "span",
    { class: "state-group" },
    session.unread > 0 ? h("span", { class: "state-text unread" }, `${session.unread} unread`) : null,
    kids > 0 ? h("span", { class: "state-text working" }, `${kids} ${kids === 1 ? "child" : "children"}`) : null,
    h("span", { class: `state-text ${session.display_state}` }, session.state_words),
  );
}

export function spawnState(status) {
  const cls =
    status === "running" || status === "queued" || status === "finalizing"
      ? "working"
      : status === "failed" || status === "timed_out"
        ? "failed"
        : "done";
  return h("span", { class: `state-text ${cls}` }, status.replace("_", " "));
}

export function foldToggle(label, count, expanded, onToggle) {
  return h(
    "button",
    { class: "fold-btn", type: "button", "aria-expanded": String(expanded), onclick: onToggle },
    icon("chev-side"),
    h("span", {}, label),
    h("span", { class: "fold-count" }, String(count)),
  );
}

// --- Copying (one helper for every copy button in the app) -----------------------------------

export async function copyText(text) {
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // fall back
  }
  const area = h("textarea", { class: "visually-hidden", readonly: true });
  area.value = text;
  document.body.append(area);
  area.select();
  let ok = false;
  try {
    ok = document.execCommand("copy");
  } catch {
    ok = false;
  }
  area.remove();
  return ok;
}

export function copyButton({ label, text, cls = "btn", ico = null, cmd = null, preview = null, ariaLabel = null }) {
  const labelSpan = h("span", {}, label);
  const btn = h(
    "button",
    {
      class: cls,
      type: "button",
      "data-cmd": cmd,
      "aria-label": ariaLabel,
    },
    ico ? icon(ico) : null,
    labelSpan,
    preview ? h("span", { class: "menu-cmd" }, preview) : null,
  );
  btn.addEventListener("click", async (ev) => {
    ev.preventDefault();
    ev.stopPropagation();
    let ok = false;
    try {
      ok = await copyText(typeof text === "function" ? await text() : text);
    } catch (error) {
      setStatus(String(error.message || error));
    }
    labelSpan.textContent = ok ? "Copied" : "Failed";
    btn.classList.toggle("copied", ok);
    setTimeout(() => {
      labelSpan.textContent = label;
      btn.classList.remove("copied");
    }, 1300);
  });
  return btn;
}

export function termCopyButton(term, attachCmd) {
  const label = termLabel(term);
  if (!label) return null;
  if (!attachCmd) {
    return h("span", { class: "term-copy", title: `${term.kind} ${label}` }, icon("term"), label);
  }
  return copyButton({
    label,
    text: attachCmd,
    cls: "term-copy",
    ico: "term",
    cmd: attachCmd,
    ariaLabel: `Copy attach command: ${attachCmd}`,
  });
}

// --- Shared Search-and-Jump control (Conversation & Graph) -----------------------------------

export function createSearchJump({ placeholder, ariaLabel, debounceMs = 0, onQuery, onJump }) {
  const input = h("input", { type: "search", placeholder, "aria-label": ariaLabel });
  const countEl = h("span", { class: "conv-match-count", "aria-live": "polite", hidden: true });
  const prevBtn = h("button", { class: "conv-jump", type: "button", title: "Previous match (Shift+Enter)", "aria-label": "Previous match", disabled: true, hidden: true }, "↑");
  const nextBtn = h("button", { class: "conv-jump", type: "button", title: "Next match (Enter)", "aria-label": "Next match", disabled: true, hidden: true }, "↓");

  let total = 0;
  let idx = -1;
  let timer = 0;
  let querySeq = 0;

  function setControlsVisible(hasQuery) {
    countEl.hidden = !hasQuery;
    prevBtn.hidden = !hasQuery;
    nextBtn.hidden = !hasQuery;
  }

  function jump(nextIndex) {
    const hasQuery = Boolean(input.value.trim());
    setControlsVisible(hasQuery);
    if (!total) {
      idx = -1;
      countEl.textContent = hasQuery ? "No matches" : "";
      prevBtn.disabled = true;
      nextBtn.disabled = true;
      onJump(-1);
      return;
    }
    idx = ((nextIndex % total) + total) % total;
    countEl.textContent = `${idx + 1}/${total}`;
    prevBtn.disabled = total < 2;
    nextBtn.disabled = total < 2;
    onJump(idx);
  }

  async function runQuery() {
    const seq = ++querySeq;
    const q = input.value.trim();
    if (!q) {
      total = 0;
      idx = -1;
      countEl.textContent = "";
      prevBtn.disabled = true;
      nextBtn.disabled = true;
      setControlsVisible(false);
      await onQuery("");
      return;
    }
    const res = await onQuery(q);
    if (seq !== querySeq) return;
    total = typeof res === "number" ? res : res.count;
    const startAt = typeof res === "object" && res.startAt !== undefined ? res.startAt : 0;
    jump(startAt);
  }

  input.addEventListener("input", () => {
    clearTimeout(timer);
    if (!debounceMs || !input.value.trim()) {
      runQuery();
      return;
    }
    timer = setTimeout(runQuery, debounceMs);
  });
  input.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter" && total) {
      ev.preventDefault();
      jump(ev.shiftKey ? idx - 1 : idx + 1);
    }
  });
  prevBtn.addEventListener("click", () => jump(idx - 1));
  nextBtn.addEventListener("click", () => jump(idx + 1));

  return {
    el: h("div", { class: "conv-search" }, input, countEl, prevBtn, nextBtn),
    input,
    refresh: () => (input.value.trim() ? runQuery() : undefined),
  };
}

// --- Popovers (close on outside click or Escape) ---------------------------------------------

let activePopover = null;

export function closePopovers() {
  if (!activePopover) return;
  activePopover.pop.hidden = true;
  activePopover.trigger.setAttribute("aria-expanded", "false");
  activePopover = null;
}

document.addEventListener("click", (ev) => {
  if (!activePopover) return;
  if (activePopover.pop.contains(ev.target) || activePopover.trigger.contains(ev.target)) return;
  closePopovers();
});

document.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape") closePopovers();
});

export function wirePopover(trigger, pop) {
  trigger.setAttribute("aria-expanded", "false");
  trigger.addEventListener("click", (ev) => {
    ev.stopPropagation();
    const opening = pop.hidden;
    closePopovers();
    if (opening) {
      pop.hidden = false;
      trigger.setAttribute("aria-expanded", "true");
      activePopover = { trigger, pop };
    }
  });
}

// --- Rendered Markdown (server-sanitized MarkdownText only) ----------------------------------

const URL_RE = /\bhttps?:\/\/[^\s<>"'`)\]]+[^\s<>"'`)\].,;:!?]/g;
const PATH_RE = /^(~|\.{0,2}\/)?[\w.@-]+(\/[\w.@-]+)+\/?$/;

export function markdown(html) {
  const box = h("div", { class: "md" });
  box.innerHTML = html;
  const walker = document.createTreeWalker(box, NodeFilter.SHOW_TEXT);
  const texts = [];
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    if (!node.parentElement.closest("a") && URL_RE.test(node.nodeValue)) texts.push(node);
    URL_RE.lastIndex = 0;
  }
  for (const node of texts) {
    const parts = [];
    let last = 0;
    for (const match of node.nodeValue.matchAll(URL_RE)) {
      parts.push(node.nodeValue.slice(last, match.index), h("a", { href: match[0] }, match[0]));
      last = match.index + match[0].length;
    }
    parts.push(node.nodeValue.slice(last));
    node.replaceWith(...parts);
  }
  for (const link of box.querySelectorAll("a[href]")) {
    if (/^https?:/i.test(link.getAttribute("href"))) {
      link.target = "_blank";
      link.rel = "noopener noreferrer";
    }
  }
  for (const code of box.querySelectorAll("code")) {
    if (code.closest("pre") || code.closest("a") || !PATH_RE.test(code.textContent.trim())) continue;
    code.classList.add("path");
    code.title = "Click to copy path";
    code.addEventListener("click", async () => {
      await copyText(code.textContent.trim());
    });
  }
  return box;
}
