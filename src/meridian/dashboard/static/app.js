// Dashboard entry point: theme, top bar navigation, routing, and background polling.

import { $, POLL_MS, backLink, closePopovers, fill, h, href, icon, route, setStatus, stopGraphForce, ui } from "./dom.js";
import { showGraph } from "./graph.js";
import { loadModelAliases, loadOverview, loadProjects, renderRail, showLive, showWork } from "./list.js";
import { showSession } from "./session.js";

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

// --- Top bar breadcrumb & routing ------------------------------------------------------------

const phoneMq = window.matchMedia("(max-width: 760px)");

function renderBarNav(r) {
  const nav = $("bar-nav");
  if (!nav) return;
  const parts = [];
  const pushSep = () => parts.push(h("span", { class: "bar-nav-sep", "aria-hidden": "true" }, "/"));

  const rootLabel = r.mode === "graph" && r.win !== "live" ? `Graph (${r.win})` : "Live";
  const atRoot = !r.work && !r.ref && !r.loose;
  if (atRoot) {
    parts.push(h("span", { class: "bar-nav-cur" }, rootLabel));
  } else {
    parts.push(h("a", { href: href({ view: null, p: null, work: null, ref: null, loose: null }) }, rootLabel));
  }

  if (r.loose) {
    pushSep();
    parts.push(h("span", { class: "bar-nav-cur" }, "No work item"));
  } else if (r.work) {
    pushSep();
    if (r.ref || r.file) {
      parts.push(h("a", { href: href({ p: r.p, work: r.work }) }, r.work));
    } else {
      parts.push(h("span", { class: "bar-nav-cur" }, r.work));
    }
  }

  if (r.file && r.work) {
    pushSep();
    parts.push(h("a", { href: href({ p: r.p, work: r.work, tab: "files", mode: null }) }, "Files"));
    pushSep();
    parts.push(h("span", { class: "bar-nav-cur mono", title: r.file }, r.file));
  } else if (r.ref) {
    pushSep();
    parts.push(h("span", { class: "bar-nav-cur mono" }, r.ref));
  }

  fill(nav, ...parts);
}

async function renderMain() {
  const r = route();
  const main = $("main");
  const isPhone = phoneMq.matches;
  const isPhoneItems = r.view === "items";
  const isGraph = r.mode === "graph" && !isPhoneItems && !isPhone;

  stopGraphForce();
  if (ui.graphCleanup) {
    ui.graphCleanup();
    ui.graphCleanup = null;
  }
  renderBarNav(r);

  const isWorkFull = !isGraph && !isPhoneItems && Boolean(r.p && (r.work || r.loose) && !r.ref);
  $("layout").classList.toggle("phone-items", isPhoneItems);
  $("sheet").classList.toggle("graph-active", isGraph);
  $("sheet").classList.toggle("work-active", isWorkFull);
  $("phone-live").setAttribute("aria-selected", String(!isPhoneItems && !r.work && !r.ref && !r.loose));
  $("phone-items").setAttribute("aria-selected", String(isPhoneItems));
  $("phone-live").href = href({ view: null, p: null, work: null, ref: null, loose: null, mode: null });
  $("phone-items").href = href({ view: "items", p: null, work: null, ref: null, loose: null, mode: null });
  $("brand").href = href({ view: null, p: null, work: null, ref: null, loose: null });

  const listTab = $("mode-list");
  const graphTab = $("mode-graph");
  if (listTab && graphTab) {
    listTab.href = href({
      p: r.p,
      work: r.work,
      ref: r.ref,
      loose: r.loose ? "1" : null,
      tab: r.tab,
      mode: null,
    });
    graphTab.href = href({
      p: r.p,
      work: r.work,
      ref: r.ref,
      loose: r.loose ? "1" : null,
      tab: r.tab,
      mode: "graph",
    });
    if (isGraph) {
      listTab.removeAttribute("aria-current");
      graphTab.setAttribute("aria-current", "page");
    } else {
      listTab.setAttribute("aria-current", "page");
      graphTab.removeAttribute("aria-current");
    }
  }

  closePopovers();
  ui.mainPolls = null;
  ui.mainKey = "";
  $("sheet").scrollTop = 0;

  if (isPhoneItems) return;

  const load = ++ui.mainLoad;
  const view = { main, r, current: () => load === ui.mainLoad };
  try {
    if (isGraph) await showGraph(view);
    else if (!r.p && (r.ref || r.work)) throw new Error("Pick a project at the top first.");
    else if (r.view === "live" || !(r.p && (r.ref || r.work || r.loose))) await showLive(view);
    else if (r.ref) await showSession(view);
    else await showWork(view);
  } catch (error) {
    if (view.current()) fill(main, backLink("Live", href({ mode: null })), h("p", { class: "error" }, `Couldn't read this: ${error.message}`));
  }
}

// --- Start & poll ----------------------------------------------------------------------------

async function refresh() {
  if (document.hidden || ui.refreshing) return;
  ui.refreshing = true;
  try {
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
  } finally {
    ui.refreshing = false;
  }
}

async function onRoute() {
  const r = route();
  const select = $("project");
  if (select.value !== r.project) select.value = r.project;
  if (ui.overviewBody && ui.overviewProject === r.project) {
    renderRail(ui.overviewBody, r);
    await renderMain();
    return;
  }
  ui.overviewKey = "";
  await Promise.all([loadOverview(), renderMain()]);
}

async function start() {
  initTheme();
  $("nav-back").addEventListener("click", () => history.back());
  $("nav-fwd").addEventListener("click", () => history.forward());
  $("project").addEventListener("change", (event) => {
    const val = event.target.value;
    location.hash = href({ project: val === "all" ? null : val }).slice(1);
  });
  phoneMq.addEventListener("change", () => {
    if (route().mode === "graph") renderMain();
  });
  window.addEventListener("hashchange", onRoute);
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) refresh();
  });
  await Promise.all([loadProjects(), loadModelAliases()]);
  await onRoute();
  setInterval(refresh, POLL_MS);
}

start();
