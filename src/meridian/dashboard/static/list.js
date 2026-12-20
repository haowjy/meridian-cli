// Left rail, Live triage list, and Work item views (Sessions, Files, Reports).

import {
  $,
  ago,
  api,
  copyButton,
  dot,
  duration,
  fill,
  foldToggle,
  h,
  href,
  icon,
  markdown,
  polls,
  projectName,
  route,
  sessionStateLabel,
  setStatus,
  shortModel,
  size,
  spawnState,
  swap,
  termCopyButton,
  ui,
} from "./dom.js";

// --- Projects & Left Rail --------------------------------------------------------------------

export async function loadModelAliases() {
  try {
    const body = await api("model-aliases");
    ui.modelAliases = body.aliases || {};
  } catch {
    // Non-fatal: shortModel() falls back to the bare model ID without Mars.
  }
}

export async function loadProjects() {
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

export async function loadOverview() {
  const r = route();
  const rail = $("rail");
  const load = ++ui.railLoad;
  try {
    const body = await api("work", { project: r.project });
    if (load !== ui.railLoad) return true;
    ui.overviewProject = r.project;
    ui.overviewBody = body;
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
      : dot(item.attention === "spawns" ? "working" : item.attention);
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

export function renderRail(body, r) {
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
              href: href({ p: row.project.id, loose: "1", mode: null }),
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

// --- Live Triage -----------------------------------------------------------------------------

export async function showLive(view) {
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
  const fullAgentTitle = [session.agent, session.model, session.harness].filter(Boolean).join(" / ");
  return h(
    "a",
    {
      class: "sess-row",
      href: href({ p: project.id, ref: chat, work: workId || session.work_id, mode: null }),
    },
    dot(session.display_state),
    h("span", { class: "sess-id" }, chat),
    h(
      "span",
      { class: "sess-agent", title: fullAgentTitle },
      session.agent || "-",
      modelShort ? h("span", { class: "sess-model" }, ` (${modelShort})`) : null,
    ),
    h("span", { class: "sess-mid" }, session.now_on ? h("span", { class: "tag" }, `now on ${session.now_on}`) : null),
    h(
      "span",
      { class: "sess-right" },
      session.message_command
        ? copyButton({ label: "Copy message", text: session.message_command, cls: "hover-act", cmd: session.message_command })
        : null,
      sessionStateLabel(session),
      termCopyButton(session.mux_terminal, session.attach_command),
    ),
  );
}

function workContainer(group, allProjects) {
  const headHref = group.work
    ? href({ p: group.project.id, work: group.work, mode: null })
    : href({ p: group.project.id, loose: "1", mode: null });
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

// --- Work Item View --------------------------------------------------------------------------

export async function showWork(view) {
  const { main, r } = view;
  const cacheKey = `${r.p}\0${r.loose ? "" : r.work || ""}`;
  const read = async () => {
    const body = await api("work/sessions", { project: r.p, work: r.loose ? null : r.work });
    ui.workCacheKey = cacheKey;
    ui.workCacheBody = body;
    ui.workCacheAt = Date.now();
    return body;
  };

  let sessionsView = ui.workCacheKey === cacheKey && Date.now() - (ui.workCacheAt || 0) < 15000 ? ui.workCacheBody : null;
  if (!sessionsView) {
    fill(main, h("p", { class: "loading" }, "Reading work item…"));
    sessionsView = await read();
  }
  if (!view.current()) return;

  const activeTab = r.loose ? "sessions" : r.tab || (sessionsView.has_catch_up ? "catch-up" : "sessions");
  if (r.loose || activeTab === "sessions") {
    const draw = (body) =>
      swap(view, JSON.stringify(body) + ui.showStopped + activeTab, () => [
        workStrip(body, r, activeTab),
        h("div", { class: "work-scroll" }, h("div", { class: "work-inner" }, ...workSessionsBody(body, r))),
      ]);
    draw(sessionsView);
    polls(view, async () => draw(await read()));
    return;
  }
  const strip = workStrip(sessionsView, r, activeTab);
  if (activeTab === "catch-up") {
    fill(main, strip, catchUpBody(r, sessionsView));
    return;
  }
  fill(main, strip, h("div", { class: "work-scroll" }, h("div", { class: "work-inner" }, h("p", { class: "loading" }, "Reading…"))));
  let body;
  try {
    body = activeTab === "files" ? await filesTab(r, sessionsView.work) : await reportsTab(r);
  } catch (error) {
    body = [h("p", { class: "error" }, `Couldn't read this: ${error.message}`)];
  }
  if (view.current()) fill(main, strip, h("div", { class: "work-scroll" }, h("div", { class: "work-inner" }, ...body)));
}

function workStrip(view, r, activeTab) {
  const work = view.work;
  if (!work) {
    return h(
      "div",
      { class: "work-strip" },
      h("div", { class: "work-strip-title" }, h("span", { class: "work-card-proj" }, view.project.name), h("strong", {}, "No work item")),
    );
  }
  const activeCount = view.working.length + view.idle.length;
  const defaultTab = view.has_catch_up ? "catch-up" : "sessions";
  const tab = (name, label) =>
    h(
      "a",
      {
        class: "tab",
        role: "tab",
        href: href({ p: r.p, work: r.work, tab: name === defaultTab ? null : name, mode: null }),
        "aria-selected": String(activeTab === name),
      },
      label,
    );
  const catchUpLabel = view.catch_up_open > 0 ? `Catch-up (${view.catch_up_open})` : "Catch-up";
  const sessionsLabel = activeCount > 0 ? `Sessions (${activeCount})` : "Sessions";
  const tabs = h(
    "div",
    { class: "tabs work-strip-tabs", role: "tablist" },
    view.has_catch_up ? tab("catch-up", catchUpLabel) : null,
    tab("sessions", sessionsLabel),
    tab("files", `Files (${view.file_count})`),
    tab("reports", `Reports (${view.report_count})`),
  );

  let right;
  if (activeTab === "catch-up" && view.has_catch_up) {
    const pageUrl = `work-pages/${encodeURIComponent(r.p)}/${encodeURIComponent(r.work)}/index.html`;
    const localPath = work.work_dir ? `${work.work_dir}/catch-up/index.html` : null;
    right = h(
      "div",
      { class: "work-strip-actions" },
      h("a", { class: "btn", href: pageUrl, target: "_blank", rel: "noopener noreferrer" }, "Open ↗"),
      view.catch_up_url
        ? h("a", { class: "btn", href: view.catch_up_url, target: "_blank", rel: "noopener noreferrer" }, "Artifact ↗")
        : null,
      localPath ? copyButton({ label: "Copy path", text: localPath, cmd: localPath }) : null,
    );
  } else {
    right = h(
      "span",
      { class: "work-title-meta" },
      h("span", { class: "work-card-proj" }, view.project.name),
      h("span", {}, work.status),
      h("span", {}, `${ago(work.created_at)} ago`),
    );
  }

  const mobileHead = h(
    "div",
    { class: "work-strip-mobile" },
    h("span", { class: "work-card-icon", "aria-hidden": "true" }, icon("folder")),
    h("strong", {}, work.name),
    h("span", { class: "work-card-proj" }, view.project.name),
  );

  return h("div", { class: "work-strip" }, mobileHead, tabs, h("span", { class: "bar-spacer" }), right);
}

function recentSessionRow(session, r) {
  const modelShort = shortModel(session.model);
  const fullAgentTitle = [session.agent, session.model, session.harness].filter(Boolean).join(" / ");
  return h(
    "a",
    { class: "sess-row", href: href({ p: r.p, ref: session.chat_id, work: r.work, mode: null }) },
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
  const goal = view.work?.goal || view.work?.description;
  if (goal) out.push(h("p", { class: "goal" }, goal));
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

function catchUpBody(r, view) {
  if (!view.has_catch_up) {
    return h("div", { class: "work-scroll" }, h("div", { class: "work-inner" }, h("div", { class: "empty-card" }, "No catch-up page in this work item yet (catch-up/index.html).")));
  }
  const pageUrl = `work-pages/${encodeURIComponent(r.p)}/${encodeURIComponent(r.work)}/index.html`;
  return h("iframe", {
    class: "catch-up-frame",
    src: pageUrl,
    sandbox: "allow-scripts allow-downloads",
    title: `Catch-up page for ${r.work}`,
  });
}

async function filesTab(r, work) {
  const pathBar = work?.work_dir
    ? h(
        "div",
        { class: "path-bar" },
        h("code", { title: work.work_dir }, work.work_dir),
        copyButton({ label: "Copy path", text: work.work_dir }),
      )
    : null;

  if (r.file) {
    const backBtn = h("a", { class: "btn file-back", href: href({ p: r.p, work: r.work, tab: "files", mode: null }) }, "← Files");
    let file;
    try {
      file = await api("work/file", { project: r.p, work: r.work, path: r.file });
    } catch (error) {
      return [
        pathBar,
        h("div", { class: "file-head" }, backBtn, h("h2", { class: "file-title" }, r.file)),
        h("p", { class: "empty" }, error.message),
      ].filter(Boolean);
    }
    const isCatchUpHtml = file.path.startsWith("catch-up/") && file.path.endsWith(".html");
    const previewLink = !isCatchUpHtml
      ? null
      : file.path === "catch-up/index.html"
        ? h("a", { class: "btn", href: href({ p: r.p, work: r.work, tab: "catch-up", mode: null }) }, "Preview page →")
        : h(
            "a",
            {
              class: "btn",
              href: `work-pages/${encodeURIComponent(r.p)}/${encodeURIComponent(r.work)}/${file.path.slice("catch-up/".length)}`,
              target: "_blank",
              rel: "noopener noreferrer",
            },
            "Open page ↗",
          );
    return [
      pathBar,
      h(
        "div",
        { class: "file-head" },
        backBtn,
        h("h2", { class: "file-title" }, file.path),
        h("span", { class: "file-meta" }, size(file.size)),
        h("span", { class: "file-meta" }, `changed ${ago(file.modified)} ago`),
        previewLink,
      ),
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
          h("a", { href: href({ p: r.p, work: r.work, tab: "files", file: file.path, mode: null }) }, file.path),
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
  if (!body.groups.length) return [h("div", { class: "empty-card" }, "No spawns have run on this work item yet.")];

  let globalIndex = 0;
  const out = [];
  for (const group of body.groups) {
    const head = group.primary_chat_id
      ? h(
          "div",
          { class: "report-group-head" },
          h("a", { class: "sess-id", href: href({ p: r.p, ref: group.primary_chat_id, work: r.work, mode: null }) }, group.primary_chat_id),
          group.primary_agent
            ? h(
                "span",
                { class: "report-group-agent" },
                group.primary_agent,
                group.primary_model ? h("span", { class: "sess-model" }, ` (${shortModel(group.primary_model)})`) : null,
              )
            : null,
          h("span", { class: "sec-count" }, String(group.reports.length)),
        )
      : h(
          "div",
          { class: "report-group-head" },
          h("span", { class: "report-group-agent" }, "Other spawns"),
          h("span", { class: "sec-count" }, String(group.reports.length)),
        );
    out.push(
      head,
      ...group.reports.map((report) => {
        const isFirst = globalIndex++ === 0;
        return h(
          "details",
          { class: "disclosure", open: isFirst },
          h(
            "summary",
            {},
            icon("chev-side"),
            h(
              "div",
              { class: "report-summary-row" },
              h(
                "a",
                { class: "sess-id", href: href({ p: r.p, ref: report.spawn_id, work: r.work, mode: null }), onclick: (e) => e.stopPropagation() },
                report.spawn_id,
              ),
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
        );
      }),
    );
  }
  if (body.omitted) out.push(h("p", { class: "empty" }, `${body.omitted} older spawns omitted.`));
  return out;
}
