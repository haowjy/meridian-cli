"use strict";
// The page renders what the server sends. What a state means, and the order that puts what
// needs Jimmy first, is decided in Meridian's ops; this file only formats it.

const POLL_MS = 10000;
const QUIET_DAYS = 7;

const ui = {
  overviewKey: "",
  mainKey: "",
  // Each load counts up its own counter; a response whose load is no longer the newest is dropped,
  // so a slow read for a view the user left never draws over the view they are on.
  railLoad: 0,
  mainLoad: 0,
  mainPolls: null, // a function that refreshes the open view, when it is one that changes
  showOlder: false,
  treeAll: false,
  projects: new Map(),
};

// --- DOM ---------------------------------------------------------------------------------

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

const $ = (id) => document.getElementById(id);

// replaceChildren with the parts a view leaves out (null, false) dropped.
function fill(el, ...kids) {
  el.replaceChildren(...kids.flat(Infinity).filter((kid) => kid !== null && kid !== undefined && kid !== false));
}

// --- Routes: everything the page shows is in the hash, so back and forward work ------------

function route() {
  const p = new URLSearchParams(location.hash.slice(1));
  const project = p.get("project") || "all";
  return {
    project, // the rail's filter
    p: p.get("p") || (project !== "all" ? project : null), // the project of what is open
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
  const merged = { project: r.project, ...params };
  for (const [key, value] of Object.entries(merged)) {
    if (value !== null && value !== undefined && value !== "" && value !== false) out.set(key, value);
  }
  return "#" + out.toString();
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
  fill(banner, 
    h("strong", {}, `Meridian ${installed} is installed.`),
    " This dashboard still runs the old version, which may misread what the new one writes. Restart it: ",
    h("code", {}, "meridian dashboard"),
    h("button", { class: "banner-close", type: "button", "aria-label": "Hide this notice", title: "Hide", onclick: () => banner.classList.add("dismissed") }, "×"),
  );
  banner.hidden = false;
}

function setStatus(text) {
  $("status").textContent = text;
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

// A live primary's state, in the words `meridian live` prints for it.
function sessionState(session) {
  const cls = { unreachable: "cold", waiting: "waiting", working: "working" }[session.state] || (session.warm ? "warm" : "cold");
  return stateWord(cls, session.state_words);
}

function spawnState(status) {
  const cls =
    status === "running" || status === "queued" || status === "finalizing"
      ? "working"
      : status === "failed" || status === "timed_out"
        ? "failed"
        : "done";
  return h("span", { class: `state ${cls}` }, status.replace("_", " "));
}

function stateWord(cls, text) {
  return h("span", { class: `state ${cls}` }, text);
}

// The state-word colour for a work item's attention.
function attentionClass(attention) {
  return attention === "spawns" ? "working" : attention;
}

function attentionWord(item) {
  switch (item.attention) {
    case "waiting":
      return stateWord("waiting", item.waiting > 1 ? `${item.waiting} waiting` : "waiting");
    case "working":
      return stateWord("working", "working");
    case "spawns":
      return stateWord("working", "spawns running");
    case "unread":
      return stateWord("unread", `${item.unread} unread`);
    case "warm":
      return stateWord("warm", "warm");
    case "cold":
      return stateWord("cold", "COLD");
    default:
      return stateWord("quiet", ago(item.last_active));
  }
}

// --- Copying ---------------------------------------------------------------------------------

async function copyText(text) {
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // fall back below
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

function copyButton(getText, what) {
  const button = h("button", { class: "copy", type: "button", "aria-label": `Copy ${what}` }, "Copy");
  button.addEventListener("click", async (event) => {
    event.preventDefault();
    event.stopPropagation();
    let ok = false;
    try {
      ok = await copyText(typeof getText === "function" ? await getText() : getText);
    } catch (error) {
      setStatus(String(error.message || error));
    }
    button.textContent = ok ? "Copied" : "Failed";
    button.classList.toggle("done", ok);
    setTimeout(() => {
      button.textContent = "Copy";
      button.classList.remove("done");
    }, 1400);
  });
  return button;
}

function command(label, text) {
  return h("div", { class: "cmd" }, h("span", { class: "cmd-label" }, label), h("code", {}, text), copyButton(text, label.toLowerCase()));
}

// --- Rendered Markdown -----------------------------------------------------------------------

const URL_RE = /\bhttps?:\/\/[^\s<>"'`)\]]+[^\s<>"'`)\].,;:!?]/g;
const PATH_RE = /^(~|\.{0,2}\/)?[\w.@-]+(\/[\w.@-]+)+\/?$/;

// The server renders Markdown with raw HTML off and images as links (it is the security
// boundary); here bare URLs become links and file paths copy on click.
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
    code.title = "Copy path";
    code.addEventListener("click", async () => {
      if (await copyText(code.textContent.trim())) setStatus(`Copied ${code.textContent.trim()}`);
    });
  }
  return box;
}

// --- The rail --------------------------------------------------------------------------------

async function loadProjects() {
  const select = $("project");
  try {
    const body = await api("projects");
    for (const project of body.projects) ui.projects.set(project.id, project);
    fill(select, 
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
    const key = JSON.stringify(body) + JSON.stringify(r) + ui.showOlder;
    if (key !== ui.overviewKey) {
      ui.overviewKey = key;
      renderRail(body, r);
    }
    return true;
  } catch (error) {
    if (load !== ui.railLoad) return true;
    if (!rail.childElementCount) fill(rail, h("p", { class: "rail-note error" }, `Couldn't read work items: ${error.message}`));
    setStatus(`Couldn't refresh: ${error.message}`);
    return false;
  }
}

function itemRow(item, r, allProjects) {
  const current = r.p === item.project.id && r.work === item.name && !r.view;
  return h(
    "a",
    { class: "item", href: href({ p: item.project.id, work: item.name }), "aria-current": current ? "page" : false },
    h("div", { class: "item-top" }, h("span", { class: "item-name" }, item.name), h("span", { class: "item-state" }, attentionWord(item))),
    item.headline ? h("div", { class: "item-headline" }, item.headline) : null,
    allProjects ? h("div", { class: "item-project" }, item.project.name) : null,
  );
}

function renderRail(body, r) {
  const allProjects = r.project === "all";
  const rail = $("rail");
  const cutoff = Date.now() - QUIET_DAYS * 86400 * 1000;
  const active = body.items.filter((item) => item.attention !== "quiet");
  const quiet = body.items.filter((item) => item.attention === "quiet");
  const recent = quiet.filter((item) => item.last_active && Date.parse(item.last_active) >= cutoff);
  const older = quiet.filter((item) => !recent.includes(item));
  const kids = [h("div", { class: "rail-head" }, h("span", {}, "Work items"), h("span", {}, String(body.items.length)))];
  if (!body.items.length) {
    const name = allProjects ? "these projects" : ui.projects.get(r.project)?.name || r.project;
    kids.push(h("p", { class: "rail-note" }, `No open work items in ${name}. Start one with `, h("code", {}, "meridian work start <name>"), "."));
  }
  kids.push(...active.map((item) => itemRow(item, r, allProjects)));
  kids.push(...recent.map((item) => itemRow(item, r, allProjects)));
  if (older.length) {
    if (ui.showOlder) kids.push(...older.map((item) => itemRow(item, r, allProjects)));
    kids.push(
      h(
        "button",
        {
          class: "rail-more",
          type: "button",
          "aria-expanded": String(ui.showOlder),
          onclick: () => {
            ui.showOlder = !ui.showOlder;
            ui.overviewKey = "";
            renderRail(body, route());
          },
        },
        ui.showOlder ? "Hide items quiet for over a week" : `${older.length} more, quiet for over a week`,
      ),
    );
  }
  if (body.unattached.length) {
    kids.push(h("hr", { class: "rail-sep" }));
    for (const row of body.unattached) {
      const current = r.loose && r.p === row.project.id && !r.view;
      kids.push(
        h(
          "a",
          { class: "item", href: href({ p: row.project.id, loose: "1" }), "aria-current": current ? "page" : false },
          h(
            "div",
            { class: "item-top" },
            h("span", { class: "item-name" }, "No work item"),
            h("span", { class: "item-state" }, stateWord(attentionClass(row.attention), `${row.online} online`)),
          ),
          allProjects ? h("div", { class: "item-project" }, row.project.name) : null,
        ),
      );
    }
  }
  if (body.omitted_projects) {
    kids.push(h("p", { class: "rail-note" }, `${body.omitted_projects} less recent projects are not read here. Pick one above to see its items.`));
  }
  fill(rail, ...kids);
}

// --- Main views ------------------------------------------------------------------------------

function backLink() {
  return h("a", { class: "back", href: href({}) }, "‹ Work items");
}

function crumbs(...parts) {
  const out = [];
  parts.filter(Boolean).forEach((part, index) => {
    if (index) out.push(" › ");
    out.push(part);
  });
  return h("div", { class: "crumbs" }, ...out);
}

function projectName(id) {
  return ui.projects.get(id)?.name || id;
}

async function renderMain() {
  const r = route();
  const main = $("main");
  $("layout").classList.toggle("detail", Boolean(r.view || r.ref || r.work || r.loose));
  $("live-link").setAttribute("aria-current", r.view === "live" ? "page" : "false");
  ui.mainPolls = null;
  ui.mainKey = "";
  main.scrollTop = 0;
  const load = ++ui.mainLoad;
  const view = { main, r, current: () => load === ui.mainLoad };
  try {
    if (!r.p && (r.ref || r.work)) throw new Error("This link names no project. Pick the project at the top, then the work item.");
    if (r.view === "live" || !(r.p && (r.ref || r.work || r.loose))) await showLive(view);
    else if (r.ref) await showSession(view);
    else await showWork(view);
  } catch (error) {
    if (view.current()) fill(main, backLink(), h("p", { class: "error" }, `Couldn't read this: ${error.message}`));
  }
}

// Install the open view's poller, unless the user has left the view.
function polls(view, refresh) {
  if (view.current()) ui.mainPolls = refresh;
}

// Replace the open view only when what it shows changed, so polling keeps scroll and selection.
// A view the user has left is not drawn.
function swap(view, key, build) {
  const { main } = view;
  if (!view.current() || key === ui.mainKey) return;
  ui.mainKey = key;
  const top = main.scrollTop;
  fill(main, ...build());
  main.scrollTop = top;
}

// All live primaries

async function showLive(view) {
  fill(view.main, h("p", { class: "loading" }, "Reading live sessions…"));
  const refresh = async () => {
    const body = await api("live");
    swap(view, JSON.stringify(body), () => liveTable(body, view.r));
  };
  await refresh();
  polls(view, refresh);
}

function liveTable(body, r) {
  const rows = body.primaries.filter((row) => r.project === "all" || row.project.id === r.project);
  const reachable = rows.filter((row) => row.session.reachable).length;
  const counts = [`${reachable} reachable`];
  if (rows.length > reachable) counts.push(`${rows.length - reachable} no route`);
  const head = [backLink(), h("h1", {}, "Live primaries"), h("div", { class: "meta" }, rows.length ? counts.join(", ") : "")];
  if (!rows.length) {
    const where = r.project === "all" ? "on this machine" : `in ${projectName(r.project)}`;
    return [...head, h("p", { class: "empty" }, `No primary session is running ${where}.`)];
  }
  const table = h(
    "table",
    { class: "live" },
    h("thead", {}, h("tr", {}, ...["Chat", "State", "Agent", "Work item", "Project", "Children", "Terminal"].map((name) => h("th", { scope: "col" }, name)))),
    h(
      "tbody",
      {},
      ...rows.map(({ project, session }) => {
        const chat = session.chat_id || session.spawn_id;
        const term = session.mux_terminal;
        return h(
          "tr",
          {},
          h("td", { class: "mono", "data-col": "Chat" }, h("a", { href: href({ p: project.id, ref: chat, work: session.work_id }) }, chat)),
          h("td", { "data-col": "State" }, sessionState(session)),
          h("td", { "data-col": "Agent" }, h("span", {}, session.agent || "-", " ", h("span", { class: "dim" }, session.model || ""))),
          h("td", { "data-col": "Work item" }, session.work_id ? h("a", { href: href({ p: project.id, work: session.work_id }) }, session.work_id) : "-"),
          h("td", { "data-col": "Project" }, project.name),
          h("td", { "data-col": "Children" }, session.active_children ? `${session.active_children} active` : "-"),
          h("td", { class: "mono", "data-col": "Terminal" }, term ? term.name || term.id || "-" : "-"),
        );
      }),
    ),
  );
  return [
    ...head,
    h("div", { class: "table-wrap" }, table),
    h("p", { class: "empty" }, "Message one with ", h("code", {}, 'meridian message <chat> "…"'), ". A COLD session needs ", h("code", {}, "--wake"), "."),
  ];
}

// A work item, or a project's sessions on no work item

async function showWork(view) {
  const { main, r } = view;
  fill(main, h("p", { class: "loading" }, "Reading the work item…"));
  const read = () => api("work/sessions", { project: r.p, work: r.loose ? null : r.work });
  const sessionsView = await read();
  if (r.loose || r.tab === "sessions") {
    const draw = (body) => swap(view, JSON.stringify(body), () => [...workHeader(body, r), ...sessionGroups(body, r)]);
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
  if (!work) {
    return [backLink(), crumbs(view.project.name), h("h1", {}, "Sessions on no work item")];
  }
  const goal = work.goal || work.description;
  const tab = (name, label) =>
    h("a", { class: "tab", role: "tab", href: href({ p: r.p, work: r.work, tab: name === "sessions" ? null : name }), "aria-selected": String(r.tab === name) }, label);
  return [
    backLink(),
    crumbs(view.project.name),
    h("h1", {}, work.name),
    goal ? h("p", { class: "goal" }, goal) : null,
    work.goal && work.description && work.description !== work.goal ? h("p", { class: "desc" }, work.description) : null,
    h(
      "div",
      { class: "meta" },
      h("span", {}, `status: ${work.status}`),
      h("span", {}, `created ${ago(work.created_at)} ago`),
      h("span", { class: "mono" }, work.work_dir),
    ),
    h(
      "div",
      { class: "tabs", role: "tablist" },
      tab("sessions", "Sessions"),
      tab("files", `Files (${view.file_count})`),
      tab("reports", `Reports (${view.report_count})`),
    ),
  ].filter(Boolean);
}

function liveRow(session, r) {
  const term = session.mux_terminal;
  const chat = session.chat_id || session.spawn_id;
  return h(
    "div",
    { class: "row" },
    h(
      "div",
      { class: "row-top" },
      h("a", { class: "id", href: href({ p: r.p, ref: chat, work: r.work }) }, chat),
      h("span", { class: "who" }, session.agent || "-"),
      h("span", { class: "dim" }, session.model),
      session.harness ? h("span", { class: "dim" }, session.harness) : null,
      sessionState(session),
      session.active_children ? h("span", { class: "tag" }, `${session.active_children} ${session.active_children === 1 ? "spawn" : "spawns"} running under it`) : null,
      session.unread ? stateWord("unread", `${session.unread} unread`) : null,
      session.now_on ? h("span", { class: "tag" }, `now on ${session.now_on}`) : null,
    ),
    h(
      "div",
      { class: "cmds" },
      term && session.attach_command ? command(`${term.kind} ${term.name || term.id}`, session.attach_command) : null,
      term && !session.attach_command ? h("div", { class: "row-sub" }, `${term.kind} ${term.name || term.id}`) : null,
      session.message_command ? command("Message", session.message_command) : null,
    ),
  );
}

function recentRow(session, r) {
  const term = session.mux_terminal;
  return h(
    "div",
    { class: "row" },
    h(
      "div",
      { class: "row-top" },
      h("a", { class: "id", href: href({ p: r.p, ref: session.chat_id, work: r.work }) }, session.chat_id),
      h("span", { class: "who" }, session.agent || "-"),
      h("span", { class: "dim" }, session.model || ""),
      h("span", { class: "dim" }, session.stopped_at ? `ended ${ago(session.stopped_at)} ago` : `started ${ago(session.started_at)} ago`),
      h("span", { class: "dim" }, session.harness),
      term ? h("span", { class: "tag" }, `${term.kind} ${term.name || term.id}`) : null,
    ),
  );
}

function sessionGroups(view, r) {
  const out = [];
  if (view.working.length) out.push(h("h2", {}, "Working now"), h("div", { class: "rows" }, ...view.working.map((s) => liveRow(s, r))));
  if (view.idle.length) out.push(h("h2", {}, "Online, idle"), h("div", { class: "rows" }, ...view.idle.map((s) => liveRow(s, r))));
  if (view.recent.length) out.push(h("h2", {}, "Recent"), h("div", { class: "rows" }, ...view.recent.map((s) => recentRow(s, r))));
  if (!out.length) {
    out.push(
      h(
        "p",
        { class: "empty" },
        view.work ? "No session has worked on this item yet. A session joins it with " : "No session on no work item. ",
        view.work ? h("code", {}, `meridian work switch ${view.work.name}`) : null,
        view.work ? "." : null,
      ),
    );
  }
  return out;
}

async function filesTab(r, work) {
  if (r.file) {
    const back = h("div", { class: "crumbs" }, h("a", { href: href({ p: r.p, work: r.work, tab: "files" }) }, "‹ Files"));
    let file;
    try {
      file = await api("work/file", { project: r.p, work: r.work, path: r.file });
    } catch (error) {
      // A file the page doesn't show (binary, over 2 MB) still has a path to open elsewhere.
      return [back, h("h2", { class: "file-path" }, r.file), h("p", { class: "empty" }, error.message), command("Path", `${work.work_dir}/${r.file}`)];
    }
    return [
      back,
      h("h2", { class: "file-path" }, file.path),
      h("div", { class: "meta" }, h("span", {}, size(file.size)), h("span", {}, `changed ${ago(file.modified)} ago`)),
      h("div", { class: "split" }, file.markdown !== null ? markdown(file.markdown) : h("pre", { class: "text" }, file.text)),
    ];
  }
  const body = await api("work/files", { project: r.p, work: r.work });
  if (!body.files.length) return [h("p", { class: "empty" }, "The work directory has no files yet.")];
  return [
    h(
      "div",
      { class: "rows" },
      ...body.files.map((file) =>
        h(
          "div",
          { class: "file-row" },
          h("a", { href: href({ p: r.p, work: r.work, tab: "files", file: file.path }) }, file.path),
          h("span", { class: "dim size" }, size(file.size)),
          h("span", { class: "dim" }, `${ago(file.modified)} ago`),
        ),
      ),
    ),
    body.truncated ? h("p", { class: "empty" }, "Only the first 1000 files are listed.") : null,
  ];
}

async function reportsTab(r) {
  const body = await api("work/reports", { project: r.p, work: r.work });
  if (!body.reports.length) return [h("p", { class: "empty" }, "No spawn has run on this work item yet.")];
  return [
    h(
      "div",
      { class: "rows" },
      ...body.reports.map((report, index) =>
        h(
          "details",
          { class: "report", open: index === 0 },
          h(
            "summary",
            {},
            h(
              "div",
              { class: "row-top" },
              h("a", { class: "id", href: href({ p: r.p, ref: report.spawn_id, work: r.work }) }, report.spawn_id),
              h("span", { class: "who" }, report.agent || "-"),
              h("span", { class: "dim" }, report.model || ""),
              spawnState(report.status),
              h("span", { class: "dim" }, duration(report.duration_secs)),
              h("span", { class: "dim" }, `${ago(report.started_at)} ago`),
            ),
            report.desc ? h("div", { class: "row-sub" }, report.desc) : null,
          ),
          h(
            "div",
            { class: "report-body" },
            report.report ? markdown(report.report) : h("p", { class: "empty" }, report.status === "running" ? "Still running." : "It wrote no report."),
            report.truncated ? h("p", { class: "empty" }, "The report is longer; this shows its first 256 KB.") : null,
          ),
        ),
      ),
    ),
    body.omitted ? h("p", { class: "empty" }, `${body.omitted} older spawns are not shown.`) : null,
  ];
}

// A session: its triage, its spawn tree, its conversation

async function showSession({ main, r }) {
  const triageBox = h("section", {}, h("p", { class: "loading" }, "Reading the conversation…"));
  const treeBox = h("section", {});
  const turnsBox = h("section", {});
  fill(main, 
    backLink(),
    crumbs(projectName(r.p), r.work ? h("a", { href: href({ p: r.p, work: r.work }) }, r.work) : null, r.ref),
    h("h1", {}, r.ref),
    triageBox,
    treeBox,
    turnsBox,
  );
  await Promise.all([drawTriage(triageBox, turnsBox, r), drawTree(treeBox, r)]);
}

function resumeLabel(text) {
  return text.includes(" --fork ") ? "Fork it" : "Continue it";
}

async function drawTriage(box, turnsBox, r) {
  let view;
  try {
    view = await api("session", { project: r.p, ref: r.ref });
  } catch (error) {
    fill(box, h("h2", {}, "Conversation"), h("p", { class: "error" }, error.message));
    return;
  }
  const t = view.triage;
  const term = t.mux_terminal;
  fill(box, 
    view.notes.length ? h("div", { class: "notes" }, ...view.notes.map((note) => h("div", {}, note))) : null,
    h("div", { class: "meta" }, t.state ? h("span", {}, `state: ${t.state}`) : null, h("span", { class: "mono" }, `session ${view.session_id}`)),
    h(
      "div",
      { class: "cmds" },
      t.resume_command ? command(resumeLabel(t.resume_command), t.resume_command) : null,
      !t.resume_command && t.resume_blocked ? h("div", { class: "row-sub" }, `Can't continue: ${t.resume_blocked}`) : null,
      t.start_from_command ? command("Start fresh from it", t.start_from_command) : null,
      term && t.attach_command ? command(`${term.kind} ${term.name || term.id}`, t.attach_command) : null,
      term && !t.attach_command ? h("div", { class: "row-sub" }, `Ran in ${term.kind} ${term.name || term.id}`) : null,
    ),
    t.asked ? h("h2", {}, "What it was asked") : null,
    t.asked ? h("div", { class: "quote" }, markdown(t.asked)) : null,
    t.ended ? h("h2", {}, "Where it ended") : null,
    t.ended ? h("div", { class: "quote" }, markdown(t.ended)) : null,
    !t.asked && !t.ended && !view.notes.length ? h("p", { class: "empty" }, "No turns yet.") : null,
  );
  const load = h("button", { class: "button", type: "button" }, "Show every turn");
  load.addEventListener("click", async () => {
    load.disabled = true;
    load.textContent = "Reading every turn…";
    try {
      const full = await api("session", { project: r.p, ref: r.ref, mode: "full" });
      fill(turnsBox, h("h2", {}, "Every turn"), h("div", { class: "turns" }, ...full.turns.map(turn)));
    } catch (error) {
      fill(turnsBox, h("h2", {}, "Every turn"), h("p", { class: "error" }, error.message));
    }
  });
  if (t.asked || t.ended) fill(turnsBox, h("h2", {}, "Conversation"), load);
}

function turn(item) {
  if (item.role === "tool") {
    const title = item.command || "tool result";
    if (item.output === null) return h("div", { class: "tool" }, h("code", {}, title));
    const more = item.more_lines ? `\n… ${item.more_lines} more lines` : "";
    return h("details", { class: "tool" }, h("summary", { title }, title), h("pre", { class: "text" }, item.output + more));
  }
  return h("div", { class: `turn ${item.role}` }, h("div", { class: "turn-role" }, item.role), item.text ? markdown(item.text) : null);
}

// The tools stay put while a toggle reads the other tree; the list it shows is swapped when
// the read arrives, and only the newest read draws.
async function drawTree(box, r) {
  const list = h("div", {}, h("p", { class: "loading" }, "Reading spawns…"));
  const tools = h("div", { class: "tree-tools" });
  let load = 0;
  const read = async () => {
    const mine = ++load;
    const scoped = Boolean(r.work) && !ui.treeAll;
    for (const button of tools.querySelectorAll(".switch button")) button.setAttribute("aria-pressed", String((button.dataset.all === "1") === ui.treeAll));
    list.setAttribute("aria-busy", "true");
    let shown;
    try {
      const body = await api("tree", { project: r.p, ref: r.ref, work: scoped ? r.work : null });
      const nodes = body.groups.flatMap((group) => group.spawns);
      shown = nodes.length
        ? h("div", { class: "rows" }, ...nodes.map((node) => treeNode(node, r, scoped)))
        : h("p", { class: "empty" }, scoped ? `It spawned nothing on ${r.work}.` : "It spawned nothing.");
    } catch (error) {
      shown = h("p", { class: "error" }, error.message);
    }
    if (mine !== load) return;
    list.removeAttribute("aria-busy");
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
    tools.append(
      h("div", { class: "switch", role: "group", "aria-label": "Which spawns" }, choice(`On ${r.work}`, false), choice("All", true)),
      h("span", { class: "copy-row" }, h("span", { class: "cmd-label" }, "PR trace"), copyButton(async () => (await api("trace", { project: r.p, work: r.work })).markdown, "PR trace")),
    );
  }
  fill(box, h("h2", {}, "Spawns"), r.work ? tools : null, list);
  await read();
}

function treeNode(node, r, scoped) {
  const children = h("div", { class: "node-children" }, ...node.children.map((child) => treeNode(child, r, scoped)));
  if (!node.children.length) children.hidden = true;
  const skills = node.requested_skills || [];
  const row = h(
    "div",
    { class: "node-row" },
    h("a", { class: "id", href: href({ p: r.p, ref: node.spawn_id, work: r.work }) }, node.spawn_id),
    h("span", { class: "who" }, node.agent || "-"),
    h("span", { class: "dim" }, node.model || ""),
    spawnState(node.status),
    h("span", { class: "dim" }, duration(node.duration_secs)),
    ...skills.map((name) => h("span", { class: "tag" }, `+${name}`)),
    node.launches > 1 ? h("span", { class: "tag" }, `${node.launches} launches`) : null,
    node.desc ? h("span", { class: "node-desc" }, node.desc) : null,
  );
  if (node.nested) {
    const more = h("button", { class: "nested", type: "button", "aria-expanded": "false" }, `+${node.nested} nested`);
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

// --- Start and poll --------------------------------------------------------------------------

async function refresh() {
  if (document.hidden) return;
  const ok = await loadOverview();
  if (ui.mainPolls) {
    try {
      await ui.mainPolls();
    } catch (error) {
      setStatus(`Couldn't refresh: ${error.message}`);
      return;
    }
  }
  if (ok) setStatus(`Updated ${new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" })}`);
}

async function onRoute() {
  const r = route();
  const select = $("project");
  if (select.value !== r.project) select.value = r.project;
  ui.overviewKey = "";
  await Promise.all([loadOverview(), renderMain()]);
}

async function start() {
  $("project").addEventListener("change", (event) => {
    location.hash = new URLSearchParams({ project: event.target.value }).toString();
  });
  window.addEventListener("hashchange", onRoute);
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) refresh();
  });
  await loadProjects();
  await onRoute();
  setStatus(`Updated ${new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" })}`);
  setInterval(refresh, POLL_MS);
}

start();
