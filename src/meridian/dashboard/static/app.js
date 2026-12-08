"use strict";
// The page renders what the server sends. State rules (buckets, attention, sort order)
// live in Meridian's ops layer (`lib/ops/work_views.py`, `lib/ops/live.py`); this file only formats.

const POLL_MS = 10000;
const SVG_NS = "http://www.w3.org/2000/svg";

const ui = {
  overviewKey: "",
  mainKey: "",
  railLoad: 0,
  mainLoad: 0,
  mainPolls: null,
  showRecent: false,
  showLoose: false,
  showIdle: false,
  showStopped: false,
  treeAll: false,
  projects: new Map(),
};

// --- DOM & SVG helpers (no innerHTML except server-rendered MarkdownText) --------------------

function h(tag, attrs, ...kids) {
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

function svgEl(tag, attrs, ...kids) {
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

function icon(name) {
  const base = { class: "ico", viewBox: "0 0 16 16", fill: "none", stroke: "currentColor", "stroke-width": "1.5", "stroke-linecap": "round", "stroke-linejoin": "round", "aria-hidden": "true" };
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
    return svgEl("svg", base, svgEl("circle", { cx: "8", cy: "8", r: "2.8" }), svgEl("path", { d: "M8 1.8v1.4M8 12.8v1.4M1.8 8h1.4M12.8 8h1.4M3.6 3.6l1 1M11.4 11.4l1 1M12.4 3.6l-1 1M4.6 11.4l-1 1" }));
  }
  return svgEl("svg", base);
}

const $ = (id) => document.getElementById(id);

function fill(el, ...kids) {
  el.replaceChildren(...kids.flat(Infinity).filter((kid) => kid !== null && kid !== undefined && kid !== false));
}

// --- Theme -----------------------------------------------------------------------------------

function currentTheme() {
  return document.documentElement.getAttribute("data-theme") === "dark" ? "dark" : "light";
}

function applyTheme(theme) {
  if (theme === "dark") document.documentElement.setAttribute("data-theme", "dark");
  else document.documentElement.removeAttribute("data-theme");
  const btn = $("theme-toggle");
  if (btn) {
    fill(btn, icon(theme === "dark" ? "sun" : "moon"));
    btn.setAttribute("aria-label", theme === "dark" ? "Switch to light theme" : "Switch to dark theme");
    btn.title = theme === "dark" ? "Light theme" : "Dark theme";
  }
}

function initTheme() {
  let saved = null;
  try {
    saved = localStorage.getItem("meridian-theme");
  } catch {
    // ignore storage errors
  }
  const initial = saved === "dark" || saved === "light" ? saved : window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
  applyTheme(initial);
  $("theme-toggle").addEventListener("click", () => {
    const next = currentTheme() === "dark" ? "light" : "dark";
    applyTheme(next);
    try {
      localStorage.setItem("meridian-theme", next);
    } catch {
      // ignore
    }
  });
}

// --- Routes ----------------------------------------------------------------------------------

function route() {
  const p = new URLSearchParams(location.hash.slice(1));
  const project = p.get("project") || "all";
  return {
    project,
    p: p.get("p") || (project !== "all" ? project : null),
    work: p.get("work"),
    loose: p.get("loose") === "1",
    tab: p.get("tab") || "sessions",
    ref: p.get("ref"),
    file: p.get("file"),
    view: p.get("view"),
  };
}

function href(params) {
  const r = route();
  const out = new URLSearchParams();
  const merged = { project: r.project === "all" ? null : r.project, ...params };
  for (const [key, value] of Object.entries(merged)) {
    if (value !== null && value !== undefined && value !== "" && value !== false) out.set(key, value);
  }
  const str = out.toString();
  return str ? "#" + str : "#";
}

// --- Server ----------------------------------------------------------------------------------

async function api(path, params) {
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

function setStatus(text) {
  const el = $("status");
  if (!text) {
    el.textContent = "";
    el.hidden = true;
    return;
  }
  el.textContent = text;
  el.hidden = false;
}

// --- Formatting ------------------------------------------------------------------------------

function ago(iso) {
  if (!iso) return "-";
  const seconds = Math.max(0, (Date.now() - Date.parse(iso)) / 1000);
  if (Number.isNaN(seconds)) return "-";
  if (seconds < 60) return `${Math.floor(seconds)}s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h`;
  return `${Math.floor(seconds / 86400)}d`;
}

function duration(secs) {
  if (secs === null || secs === undefined) return "-";
  const total = Math.floor(secs);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const rest = total % 60;
  if (hours) return `${hours}h${String(minutes).padStart(2, "0")}m`;
  if (minutes) return `${minutes}m${String(rest).padStart(2, "0")}s`;
  return `${rest}s`;
}

function size(bytes) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

function shortModel(model) {
  if (!model) return "";
  const lower = model.toLowerCase();
  for (const name of ["opus", "sonnet", "haiku", "fable", "neon", "hydrogen", "carbon", "sol", "grok", "codex"]) {
    if (lower.includes(name)) return name;
  }
  return model.length > 18 ? model.slice(0, 16) + "…" : model;
}

function fmtTokens(n) {
  if (n === null || n === undefined) return null;
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${Math.round(n / 1_000)}k`;
  return String(n);
}

function fmtUsd(v) {
  if (v === null || v === undefined) return null;
  if (v >= 10) return `$${v.toFixed(1)}`;
  if (v >= 0.01) return `$${v.toFixed(2)}`;
  return `$${v.toFixed(4)}`;
}

function termLabel(term) {
  if (!term) return null;
  return term.name || term.id || null;
}

function dot(cls) {
  return h("span", { class: `dot ${cls}`, "aria-hidden": "true" });
}

function sessionDotClass(session) {
  if (session.state === "waiting") return "waiting";
  if (session.unread > 0) return "unread";
  if (session.state === "working" || session.active_children > 0) return "working";
  return session.warm ? "warm" : "cold";
}

function sessionStateLabel(session) {
  if (session.state === "waiting") return h("span", { class: "state-text waiting" }, session.state_words);
  if (session.unread > 0) return h("span", { class: "state-text unread" }, `${session.unread} unread`);
  if (session.active_children > 0) {
    return h("span", { class: "state-text working" }, `${session.active_children} ${session.active_children === 1 ? "child" : "children"}`);
  }
  if (session.state === "working") return h("span", { class: "state-text working" }, "working");
  return h("span", { class: `state-text ${session.warm ? "warm" : "cold"}` }, session.state_words);
}

function spawnState(status) {
  const cls =
    status === "running" || status === "queued" || status === "finalizing"
      ? "working"
      : status === "failed" || status === "timed_out"
        ? "failed"
        : "done";
  return h("span", { class: `state-text ${cls}` }, status.replace("_", " "));
}

function attentionDotClass(attention) {
  if (attention === "spawns") return "working";
  return attention;
}

// --- Copying ---------------------------------------------------------------------------------

async function copyText(text) {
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

function flashCopied(el, originalText, ok) {
  el.textContent = ok ? "Copied" : "Failed";
  el.classList.toggle("copied", ok);
  setTimeout(() => {
    el.textContent = originalText;
    el.classList.remove("copied");
  }, 1300);
}

function termCopyButton(term, attachCmd) {
  const label = termLabel(term);
  if (!label) return null;
  if (!attachCmd) {
    return h("span", { class: "term-copy", title: `${term.kind} ${label}` }, icon("term"), label);
  }
  const textSpan = h("span", {}, label);
  return h(
    "button",
    {
      class: "term-copy",
      type: "button",
      title: `Copy: ${attachCmd}`,
      "aria-label": `Copy attach command for ${label}`,
      onclick: async (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        const ok = await copyText(attachCmd);
        flashCopied(textSpan, label, ok);
        ev.currentTarget.classList.toggle("copied", ok);
        setTimeout(() => ev.currentTarget.classList.remove("copied"), 1300);
      },
    },
    icon("term"),
    textSpan,
  );
}

function hoverMessageButton(cmd) {
  if (!cmd) return null;
  return h(
    "button",
    {
      class: "hover-act",
      type: "button",
      title: `Copy: ${cmd}`,
      onclick: async (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        const ok = await copyText(cmd);
        flashCopied(ev.currentTarget, "Copy message", ok);
      },
    },
    "Copy message",
  );
}

// --- Popovers (close on outside click or Escape) ---------------------------------------------

let activePopover = null;

function closePopovers() {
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

function wirePopover(trigger, pop) {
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

function markdown(html) {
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

// --- Projects & Left Rail (1-line active items; Recent & No work item folded) ----------------

async function loadProjects() {
  const select = $("project");
  try {
    const body = await api("projects");
    for (const project of body.projects) ui.projects.set(project.id, project);
    fill(
      select,
      h("option", { value: "all" }, "All recent projects"),
      ...body.projects.map((project) => h("option", { value: project.id }, project.name)),
    );
  } catch (error) {
    setStatus(`Projects: ${error.message}`);
  }
  select.value = route().project;
  if (select.value !== route().project) {
    select.append(h("option", { value: route().project }, route().project));
    select.value = route().project;
  }
}

async function loadOverview() {
  const r = route();
  const rail = $("rail");
  const load = ++ui.railLoad;
  try {
    const body = await api("work", { project: r.project });
    if (load !== ui.railLoad) return true;
    const key = JSON.stringify(body) + JSON.stringify(r) + ui.showRecent + ui.showLoose;
    if (key !== ui.overviewKey) {
      ui.overviewKey = key;
      renderRail(body, r);
    }
    return true;
  } catch (error) {
    if (load !== ui.railLoad) return true;
    if (!rail.childElementCount) fill(rail, h("p", { class: "rail-note error" }, `Couldn't read work items: ${error.message}`));
    setStatus(`Offline: ${error.message}`);
    return false;
  }
}

function railItemRow(item, r, allProjects) {
  const current = r.p === item.project.id && r.work === item.name && !r.view;
  const tipParts = [item.headline, allProjects ? item.project.name : null].filter(Boolean);
  const trailing =
    item.attention === "quiet"
      ? h("span", { class: "rail-meta" }, ago(item.last_active))
      : dot(attentionDotClass(item.attention));
  return h(
    "a",
    {
      class: "rail-item",
      href: href({ p: item.project.id, work: item.name }),
      title: tipParts.join(" — ") || item.name,
      "aria-current": current ? "page" : false,
    },
    icon("folder"),
    h("span", { class: "rail-name" }, item.name),
    trailing,
  );
}

function foldToggle(label, count, expanded, onToggle) {
  return h(
    "button",
    {
      class: "fold-btn",
      type: "button",
      "aria-expanded": String(expanded),
      onclick: onToggle,
    },
    h("span", { class: "fold-chev", "aria-hidden": "true" }, "▸"),
    h("span", {}, label),
    h("span", { class: "fold-count" }, String(count)),
  );
}

function renderRail(body, r) {
  const allProjects = r.project === "all";
  const rail = $("rail");
  const active = body.items.filter((item) => item.attention !== "quiet");
  const recent = body.items.filter((item) => item.attention === "quiet");
  const kids = [h("div", { class: "rail-head" }, h("span", {}, "Active"), h("span", { class: "mono" }, String(active.length)))];

  if (active.length) {
    kids.push(...active.map((item) => railItemRow(item, r, allProjects)));
  } else {
    kids.push(h("p", { class: "rail-note" }, "No active work items."));
  }

  if (recent.length) {
    kids.push(
      h("hr", { class: "rail-sep" }),
      foldToggle("Recent", recent.length, ui.showRecent, () => {
        ui.showRecent = !ui.showRecent;
        ui.overviewKey = "";
        renderRail(body, route());
      }),
    );
    if (ui.showRecent) kids.push(...recent.map((item) => railItemRow(item, r, allProjects)));
  }

  if (body.unattached.length) {
    const looseCount = body.unattached.reduce((sum, row) => sum + row.online, 0);
    kids.push(
      foldToggle("No work item", looseCount, ui.showLoose, () => {
        ui.showLoose = !ui.showLoose;
        ui.overviewKey = "";
        renderRail(body, route());
      }),
    );
    if (ui.showLoose) {
      for (const row of body.unattached) {
        const current = r.loose && r.p === row.project.id && !r.view;
        kids.push(
          h(
            "a",
            {
              class: "rail-item",
              href: href({ p: row.project.id, loose: "1" }),
              "aria-current": current ? "page" : false,
            },
            h("span", { class: "rail-name" }, allProjects ? row.project.name : "Loose sessions"),
            h("span", { class: "rail-meta" }, `${row.online}`),
          ),
        );
      }
    }
  }

  if (body.omitted_projects) {
    kids.push(h("p", { class: "rail-note" }, `${body.omitted_projects} less recent projects omitted.`));
  }
  fill(rail, ...kids);
}

// --- Main views ------------------------------------------------------------------------------

function projectName(id) {
  return ui.projects.get(id)?.name || id;
}

function backLink(label, targetHref) {
  return h("a", { class: "back-link", href: targetHref }, `‹ ${label}`);
}

function crumbs(...parts) {
  const out = [];
  parts.filter(Boolean).forEach((part, index) => {
    if (index) out.push(" / ");
    out.push(part);
  });
  return h("div", { class: "crumbs" }, ...out);
}

async function renderMain() {
  const r = route();
  const main = $("main");
  const isPhoneItems = r.view === "items";
  $("layout").classList.toggle("phone-items", isPhoneItems);
  $("phone-live").setAttribute("aria-selected", String(!isPhoneItems && !r.work && !r.ref && !r.loose));
  $("phone-items").setAttribute("aria-selected", String(isPhoneItems));
  $("phone-live").href = href({ view: null, p: null, work: null, ref: null, loose: null });
  $("phone-items").href = href({ view: "items", p: null, work: null, ref: null, loose: null });
  $("brand").href = href({ view: null, p: null, work: null, ref: null, loose: null });

  closePopovers();
  ui.mainPolls = null;
  ui.mainKey = "";
  $("sheet").scrollTop = 0;

  if (isPhoneItems) return;

  const load = ++ui.mainLoad;
  const view = { main, r, current: () => load === ui.mainLoad };
  try {
    if (!r.p && (r.ref || r.work)) throw new Error("Pick a project at the top first.");
    if (r.view === "live" || !(r.p && (r.ref || r.work || r.loose))) await showLive(view);
    else if (r.ref) await showSession(view);
    else await showWork(view);
  } catch (error) {
    if (view.current()) fill(main, backLink("Live", href({})), h("p", { class: "error" }, `Couldn't read this: ${error.message}`));
  }
}

function polls(view, refresh) {
  if (view.current()) ui.mainPolls = refresh;
}

function swap(view, key, build) {
  const { main } = view;
  if (!view.current() || key === ui.mainKey) return;
  ui.mainKey = key;
  const sheet = $("sheet");
  const top = sheet.scrollTop;
  fill(main, ...build());
  sheet.scrollTop = top;
}

// --- Landing: Live triage grouped into distinct Work containers ------------------------------

async function showLive(view) {
  fill(view.main, h("p", { class: "loading" }, "Reading live sessions…"));
  const refresh = async () => {
    const body = await api("live");
    const key = JSON.stringify(body) + view.r.project + ui.showIdle;
    swap(view, key, () => buildLiveTriage(body, view.r));
  };
  await refresh();
  polls(view, refresh);
}

function groupByWork(entries) {
  const groups = [];
  const map = new Map();
  for (const item of entries) {
    const work = item.session.work_id || "";
    const key = `${item.project.id}\0${work}`;
    let group = map.get(key);
    if (!group) {
      group = { project: item.project, work: item.session.work_id, items: [] };
      map.set(key, group);
      groups.push(group);
    }
    group.items.push(item);
  }
  return groups;
}

function liveSessionRow(project, session, workId) {
  const chat = session.chat_id || session.spawn_id;
  const modelShort = shortModel(session.model);
  const fullAgentTitle = [session.agent, session.model, session.harness].filter(Boolean).join(" · ");
  return h(
    "a",
    {
      class: "sess-row",
      href: href({ p: project.id, ref: chat, work: workId || session.work_id }),
    },
    dot(sessionDotClass(session)),
    h("span", { class: "sess-id" }, chat),
    h(
      "span",
      { class: "sess-agent", title: fullAgentTitle },
      session.agent || "-",
      modelShort ? h("span", { class: "sess-model" }, ` (${modelShort})`) : null,
    ),
    h(
      "span",
      { class: "sess-mid" },
      session.now_on ? h("span", { class: "tag" }, `now on ${session.now_on}`) : null,
    ),
    h(
      "span",
      { class: "sess-right" },
      hoverMessageButton(session.message_command),
      sessionStateLabel(session),
      termCopyButton(session.mux_terminal, session.attach_command),
    ),
  );
}

function workContainer(group, allProjects) {
  const headHref = group.work
    ? href({ p: group.project.id, work: group.work })
    : href({ p: group.project.id, loose: "1" });
  return h(
    "section",
    { class: group.work ? "work-card" : "work-card loose" },
    h(
      "a",
      { class: "work-card-head", href: headHref },
      h("span", { class: "work-card-icon", "aria-hidden": "true" }, icon("folder")),
      h("span", { class: "work-card-title" }, group.work || "No work item"),
      allProjects ? h("span", { class: "work-card-proj" }, group.project.name) : null,
    ),
    h("div", { class: "work-card-body" }, ...group.items.map(({ project, session }) => liveSessionRow(project, session, group.work))),
  );
}

function buildLiveTriage(body, r) {
  const allProjects = r.project === "all";
  const rows = body.primaries.filter((row) => allProjects || row.project.id === r.project);
  const needsYou = rows.filter((row) => row.session.bucket === "needs_you");
  const working = rows.filter((row) => row.session.bucket === "working");
  const idle = rows.filter((row) => row.session.bucket === "idle");

  const activeCount = needsYou.length + working.length;
  $("phone-live").textContent = activeCount ? `Live (${activeCount})` : "Live";

  const out = [];
  if (needsYou.length) {
    out.push(
      h("div", { class: "sec-head" }, h("span", {}, "Needs you"), h("span", { class: "sec-count" }, String(needsYou.length))),
      ...groupByWork(needsYou).map((g) => workContainer(g, allProjects)),
    );
  }
  if (working.length) {
    out.push(
      h("div", { class: "sec-head" }, h("span", {}, "Working"), h("span", { class: "sec-count" }, String(working.length))),
      ...groupByWork(working).map((g) => workContainer(g, allProjects)),
    );
  }
  if (!needsYou.length && !working.length) {
    const where = allProjects ? "" : ` in ${projectName(r.project)}`;
    out.push(h("div", { class: "empty-card" }, `All quiet${where} — nothing waiting on you or running.`));
  }
  if (idle.length) {
    const foldBody = h("div", { class: "main-fold-body", hidden: !ui.showIdle }, ...groupByWork(idle).map((g) => workContainer(g, allProjects)));
    const toggle = foldToggle("Idle / COLD", idle.length, ui.showIdle, () => {
      ui.showIdle = !ui.showIdle;
      foldBody.hidden = !ui.showIdle;
      toggle.setAttribute("aria-expanded", String(ui.showIdle));
    });
    out.push(h("div", { class: "main-fold" }, toggle, foldBody));
  }
  return out;
}

// --- Work item view --------------------------------------------------------------------------

async function showWork(view) {
  const { main, r } = view;
  fill(main, h("p", { class: "loading" }, "Reading work item…"));
  const read = () => api("work/sessions", { project: r.p, work: r.loose ? null : r.work });
  const sessionsView = await read();
  if (r.loose || r.tab === "sessions") {
    const draw = (body) => swap(view, JSON.stringify(body) + ui.showStopped, () => [...workHeader(body, r), ...workSessionsBody(body, r)]);
    draw(sessionsView);
    polls(view, async () => draw(await read()));
    return;
  }
  if (!view.current()) return;
  const header = workHeader(sessionsView, r);
  fill(main, ...header, h("p", { class: "loading" }, "Reading…"));
  let body;
  try {
    body = r.tab === "files" ? await filesTab(r, sessionsView.work) : await reportsTab(r);
  } catch (error) {
    body = [h("p", { class: "error" }, `Couldn't read this: ${error.message}`)];
  }
  if (view.current()) fill(main, ...header, ...body);
}

function workHeader(view, r) {
  const work = view.work;
  const back = backLink("Live", href({}));
  if (!work) {
    return [
      back,
      h(
        "div",
        { class: "work-title-row" },
        h("span", { class: "work-card-icon", "aria-hidden": "true" }, icon("folder")),
        h("h1", {}, "No work item"),
        h("span", { class: "work-card-proj" }, view.project.name),
      ),
    ];
  }
  // Consistent Work header: [folder] title [project] on left, status/age on right; Goal below.
  const goal = work.goal || work.description;
  const tab = (name, label) =>
    h(
      "a",
      {
        class: "tab",
        role: "tab",
        href: href({ p: r.p, work: r.work, tab: name === "sessions" ? null : name }),
        "aria-selected": String(r.tab === name),
      },
      label,
    );
  return [
    back,
    h(
      "div",
      { class: "work-title-row" },
      h("span", { class: "work-card-icon", "aria-hidden": "true" }, icon("folder")),
      h("h1", {}, work.name),
      h("span", { class: "work-card-proj" }, view.project.name),
      h("span", { class: "work-title-meta" }, h("span", {}, work.status), h("span", {}, `${ago(work.created_at)} ago`)),
    ),
    goal ? h("p", { class: "goal" }, goal) : null,
    h(
      "div",
      { class: "tabs", role: "tablist" },
      tab("sessions", "Sessions"),
      tab("files", `Files (${view.file_count})`),
      tab("reports", `Reports (${view.report_count})`),
    ),
  ].filter(Boolean);
}

function recentSessionRow(session, r) {
  const modelShort = shortModel(session.model);
  const fullAgentTitle = [session.agent, session.model, session.harness].filter(Boolean).join(" · ");
  return h(
    "a",
    { class: "sess-row", href: href({ p: r.p, ref: session.chat_id, work: r.work }) },
    dot("quiet"),
    h("span", { class: "sess-id" }, session.chat_id),
    h(
      "span",
      { class: "sess-agent", title: fullAgentTitle },
      session.agent || "-",
      modelShort ? h("span", { class: "sess-model" }, ` (${modelShort})`) : null,
    ),
    h("span", { class: "sess-mid" }),
    h(
      "span",
      { class: "sess-right" },
      h("span", { class: "state-text done" }, session.stopped_at ? `ended ${ago(session.stopped_at)} ago` : `${ago(session.started_at)} ago`),
    ),
  );
}

function workSessionsBody(view, r) {
  const out = [];
  const active = [...view.working, ...view.idle];
  if (active.length) {
    out.push(
      h("div", { class: "sec-head" }, h("span", {}, "Active"), h("span", { class: "sec-count" }, String(active.length))),
      h("div", { class: "panel" }, ...active.map((s) => liveSessionRow(view.project, s, r.work))),
    );
  }
  if (view.recent.length) {
    const foldBody = h(
      "div",
      { class: "main-fold-body", hidden: !ui.showStopped },
      h("div", { class: "panel" }, ...view.recent.map((s) => recentSessionRow(s, r))),
    );
    const toggle = foldToggle("Recent stopped", view.recent.length, ui.showStopped, () => {
      ui.showStopped = !ui.showStopped;
      foldBody.hidden = !ui.showStopped;
      toggle.setAttribute("aria-expanded", String(ui.showStopped));
    });
    out.push(h("div", { class: "main-fold" }, toggle, foldBody));
  }
  if (!active.length && !view.recent.length) {
    out.push(h("div", { class: "empty-card" }, "No sessions recorded here yet."));
  }
  return out;
}

async function filesTab(r, work) {
  const pathBar = work?.work_dir
    ? h(
        "div",
        { class: "path-bar" },
        h("code", { title: work.work_dir }, work.work_dir),
        h(
          "button",
          {
            class: "btn",
            type: "button",
            onclick: async (ev) => {
              const ok = await copyText(work.work_dir);
              flashCopied(ev.currentTarget, "Copy path", ok);
            },
          },
          "Copy path",
        ),
      )
    : null;

  if (r.file) {
    const back = h("div", { class: "crumbs" }, h("a", { href: href({ p: r.p, work: r.work, tab: "files" }) }, "‹ Files"));
    let file;
    try {
      file = await api("work/file", { project: r.p, work: r.work, path: r.file });
    } catch (error) {
      return [
        pathBar,
        back,
        h("h1", {}, r.file),
        h("p", { class: "empty" }, error.message),
      ].filter(Boolean);
    }
    return [
      pathBar,
      back,
      h("h1", { class: "mono" }, file.path),
      h("div", { class: "meta-line" }, h("span", {}, size(file.size)), h("span", {}, `changed ${ago(file.modified)} ago`)),
      h("div", { class: "prose-box" }, file.markdown !== null ? markdown(file.markdown) : h("pre", { class: "plain-text" }, file.text)),
    ].filter(Boolean);
  }
  const body = await api("work/files", { project: r.p, work: r.work });
  if (!body.files.length) return [pathBar, h("div", { class: "empty-card" }, "No files in the work directory yet.")].filter(Boolean);
  return [
    pathBar,
    h(
      "div",
      { class: "panel" },
      ...body.files.map((file) =>
        h(
          "div",
          { class: "file-row" },
          h("a", { href: href({ p: r.p, work: r.work, tab: "files", file: file.path }) }, file.path),
          h("span", { class: "file-meta mono" }, size(file.size)),
          h("span", { class: "file-meta" }, `${ago(file.modified)} ago`),
        ),
      ),
    ),
    body.truncated ? h("p", { class: "empty" }, "Showing first 1000 files.") : null,
  ].filter(Boolean);
}

async function reportsTab(r) {
  const body = await api("work/reports", { project: r.p, work: r.work });
  if (!body.reports.length) return [h("div", { class: "empty-card" }, "No spawns have run on this work item yet.")];
  return [
    ...body.reports.map((report, index) =>
      h(
        "details",
        { class: "disclosure", open: index === 0 },
        h(
          "summary",
          {},
          h(
            "div",
            { class: "report-summary-row" },
            h("a", { class: "sess-id", href: href({ p: r.p, ref: report.spawn_id, work: r.work }), onclick: (e) => e.stopPropagation() }, report.spawn_id),
            h("span", {}, report.agent || "-"),
            report.model ? h("span", { class: "sess-model" }, `(${shortModel(report.model)})`) : null,
            spawnState(report.status),
            h("span", { class: "file-meta" }, duration(report.duration_secs)),
            h("span", { class: "file-meta" }, `${ago(report.started_at)} ago`),
            report.desc ? h("div", { class: "report-desc" }, report.desc) : null,
          ),
        ),
        h(
          "div",
          { class: "disclosure-body" },
          report.report ? markdown(report.report) : h("p", { class: "empty" }, report.status === "running" ? "Still running." : "No report written."),
          report.truncated ? h("p", { class: "empty" }, "Showing first 256 KB.") : null,
        ),
      ),
    ),
    body.omitted ? h("p", { class: "empty" }, `${body.omitted} older spawns omitted.`) : null,
  ].filter(Boolean);
}

// --- Session detail (Triage-first: Spawns + Where it ended above the fold) -------------------

function spendPopoverAnchor(spend) {
  if (!spend) return null;
  const pillLabel = fmtUsd(spend.total_cost_usd) || (spend.input_tokens ? `${fmtTokens(spend.input_tokens)} tok` : null);
  if (!pillLabel) return null;

  const trigger = h("button", { class: "spend-pill", type: "button", title: "Per-session spend and cache hit rate" }, `${pillLabel} ▾`);

  const tokParts = [
    spend.input_tokens !== null ? `${fmtTokens(spend.input_tokens)} in` : null,
    spend.output_tokens !== null ? `${fmtTokens(spend.output_tokens)} out` : null,
    spend.cache_read_input_tokens !== null ? `${fmtTokens(spend.cache_read_input_tokens)} cache` : null,
  ].filter(Boolean);

  // CSP-safe segmented SVG bar (no inline styles)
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
  const trigger = h("button", { class: "btn", type: "button" }, "More ▾");
  const items = [];

  const copyItem = (label, getText) =>
    h(
      "button",
      {
        class: "menu-item",
        type: "button",
        onclick: async (ev) => {
          const text = typeof getText === "function" ? await getText() : getText;
          const ok = await copyText(text);
          flashCopied(ev.currentTarget, label, ok);
        },
      },
      label,
    );

  if (t.message_command) items.push(copyItem("Copy message", t.message_command));
  if (t.resume_command) {
    const label = t.resume_command.includes(" --fork ") ? "Copy fork command" : "Copy continue command";
    items.push(copyItem(label, t.resume_command));
  }
  if (t.start_from_command) items.push(copyItem("Copy start-from command", t.start_from_command));
  if (r.work) {
    items.push(copyItem("Copy PR trace", async () => (await api("trace", { project: r.p, work: r.work })).markdown));
  }
  if (view.session_id) {
    if (items.length) items.push(h("hr", { class: "menu-sep" }));
    items.push(h("div", { class: "menu-meta", title: "Harness session ID" }, `session ${view.session_id}`));
  }
  const pop = h("div", { class: "menu-pop", hidden: true, role: "menu" }, ...items);
  wirePopover(trigger, pop);
  return h("span", { class: "popover-anchor" }, trigger, pop);
}

async function showSession({ main, r }) {
  const headBox = h("div", {});
  const treeBox = h("section", {});
  const triageBox = h("section", {}, h("p", { class: "loading" }, "Reading conversation…"));
  const turnsBox = h("section", {});

  const backTarget = r.work ? href({ p: r.p, work: r.work }) : href({});
  const backText = r.work ? r.work : "Live";

  fill(
    main,
    backLink(backText, backTarget),
    crumbs(projectName(r.p), r.work ? h("a", { href: href({ p: r.p, work: r.work }) }, r.work) : null, r.ref),
    headBox,
    treeBox,
    triageBox,
    turnsBox,
  );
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

  // Primary action button: Attach when terminal exists, else Continue/Fork
  let primaryBtn = null;
  if (term && t.attach_command) {
    primaryBtn = h(
      "button",
      {
        class: "btn primary",
        type: "button",
        title: `Copy: ${t.attach_command}`,
        onclick: async (ev) => {
          const ok = await copyText(t.attach_command);
          flashCopied(ev.currentTarget, "Attach", ok);
        },
      },
      "Attach",
    );
  } else if (t.resume_command) {
    const label = t.resume_command.includes(" --fork ") ? "Fork" : "Continue";
    primaryBtn = h(
      "button",
      {
        class: "btn primary",
        type: "button",
        title: `Copy: ${t.resume_command}`,
        onclick: async (ev) => {
          const ok = await copyText(t.resume_command);
          flashCopied(ev.currentTarget, label, ok);
        },
      },
      label,
    );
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

  // Triage body: Where it ended upfront; What it was asked collapsed by default
  fill(
    triageBox,
    view.notes.length ? h("div", { class: "notes" }, ...view.notes.map((note) => h("div", {}, note))) : null,
    t.ended ? h("div", { class: "sec-head" }, h("span", {}, "Where it ended")) : null,
    t.ended ? h("div", { class: "prose-box" }, markdown(t.ended)) : null,
    t.asked
      ? h(
          "details",
          { class: "disclosure" },
          h("summary", {}, "What it was asked"),
          h("div", { class: "disclosure-body" }, markdown(t.asked)),
        )
      : null,
    !t.asked && !t.ended && !view.notes.length ? h("div", { class: "empty-card" }, "No turns recorded yet.") : null,
  );

  if (t.asked || t.ended) {
    const loadBtn = h("button", { class: "btn", type: "button" }, "Show every turn");
    loadBtn.addEventListener("click", async () => {
      loadBtn.disabled = true;
      loadBtn.textContent = "Reading turns…";
      try {
        const full = await api("session", { project: r.p, ref: r.ref, mode: "full" });
        fill(
          turnsBox,
          h("div", { class: "sec-head" }, h("span", {}, "Every turn"), h("span", { class: "sec-count" }, String(full.turns.length))),
          h("div", { class: "prose-box" }, ...full.turns.map(turn)),
        );
      } catch (error) {
        fill(turnsBox, h("p", { class: "error" }, error.message));
      }
    });
    fill(turnsBox, h("div", { class: "main-fold" }, loadBtn));
  }
}

function turn(item) {
  if (item.role === "tool") {
    const title = item.command || "tool result";
    if (item.output === null) return h("div", { class: "tool" }, h("summary", {}, title));
    const more = item.more_lines ? `\n… ${item.more_lines} more lines` : "";
    return h("details", { class: "tool" }, h("summary", { title }, title), h("pre", {}, item.output + more));
  }
  return h("div", { class: `turn ${item.role}` }, h("div", { class: "turn-role" }, item.role), item.text ? markdown(item.text) : null);
}

// --- Spawn tree (above the fold on Session detail, no spend on list rows) --------------------

async function drawTree(box, r) {
  const list = h("div", {}, h("p", { class: "loading" }, "Reading spawns…"));
  const head = h("div", { class: "panel-head" });
  const titleSpan = h("span", { class: "panel-title" }, "Spawns");
  head.append(titleSpan);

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
        : null;
    } catch (error) {
      shown = h("p", { class: "error" }, error.message);
    }
    if (mine !== load) return;
    list.removeAttribute("aria-busy");
    if (!shown) {
      // Hide empty Spawns panel entirely when a session has no spawns (quiet!)
      box.hidden = true;
      return;
    }
    box.hidden = false;
    titleSpan.textContent = `Spawns (${count})`;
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
    h("a", { class: "sess-id", href: href({ p: r.p, ref: node.spawn_id, work: r.work }) }, node.spawn_id),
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

// --- Start & poll (silent when healthy; only shows status pill on error) ---------------------

async function refresh() {
  if (document.hidden) return;
  const ok = await loadOverview();
  if (ui.mainPolls) {
    try {
      await ui.mainPolls();
    } catch (error) {
      setStatus(`Offline: ${error.message}`);
      return;
    }
  }
  if (ok) setStatus("");
}

async function onRoute() {
  const r = route();
  const select = $("project");
  if (select.value !== r.project) select.value = r.project;
  ui.overviewKey = "";
  await Promise.all([loadOverview(), renderMain()]);
}

async function start() {
  initTheme();
  $("project").addEventListener("change", (event) => {
    const val = event.target.value;
    location.hash = val === "all" ? "" : new URLSearchParams({ project: val }).toString();
  });
  window.addEventListener("hashchange", onRoute);
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) refresh();
  });
  await loadProjects();
  await onRoute();
  setInterval(refresh, POLL_MS);
}

start();
