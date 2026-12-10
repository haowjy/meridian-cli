# The dashboard

When you come back to many sessions across several projects, you need to know which ones need
you before you open any terminal. `meridian dashboard` serves a web page that answers that from
the state Meridian already keeps: your open work items, what is waiting or working under each,
what each session was asked and where it ended, and the commands that take you back to it.

The page only reads. Nothing on it types into a terminal or changes a session; every command on
it is a copy button you paste where you want it.

## Start it

```bash
meridian dashboard
```

```text
Meridian dashboard on http://127.0.0.1:42021/  (it only reads; Ctrl+C stops it)
```

Open the URL in a browser. It keeps running until you press Ctrl+C, so start it in a terminal
you leave open. Two useful variants:

```bash
meridian dashboard --port 0 --open                 # a free port, opened in your browser
meridian --project mellow-hollow-brood dashboard   # opens on one project instead of all
```

The server listens on `127.0.0.1` only. Any user on the machine can reach it, and nothing
outside the machine can.

## See what needs you

The landing view opens on live triage across projects: **Needs you** (sessions waiting on you
or holding unread finished spawns) and **Working** (mid-turn sessions or idle sessions whose
spawns are still running), grouped into work-item containers. **Idle / COLD** sessions stay
folded underneath until you open them. On a phone, the same live triage opens first, with
**Work items** behind the top switch.

Click a work-item heading to open its work item (goal, sessions, files and reports); click a
session row to jump straight into that session. Clicking a session's terminal label
(`meridian-cli / 1`, `main:2`) copies its `hc attach` or `tmux` command; hovering a row reveals
**Copy message**.

The left rail lists **Active** work items as one-line rows (hover for the goal). Inactive items
fold under **Recent**, and loose live sessions fold under **No work item**.

**All recent projects** reads the 25 most recently active projects, or as many as it can in
1.5 seconds; projects with a live session always come first. The rail says how many it left
out. Pick a project in the list at the top to see all of its items.

## Decide what to do with a session

Open a work item to see its active sessions upfront and **Recent stopped** folded underneath.
Each live session's state matches what `meridian live` prints, so the page and the CLI never
disagree.

Open a session to decide whether to continue it, hand it off or leave it:

- **Header actions:** **Attach** copies the tmux or herdr attach command (or **Continue** /
  **Fork** when no terminal is recorded). The spend pill (`$0.92 ▾`) opens what the session
  and every spawn under it cost: input, output and cache tokens, main-session prompt-cache
  misses across turns (compactions excluded), and the eight costliest spawns' shares. It counts finished launches only, so a session still on its
  first launch shows what its spawns cost so far. **More ▾** holds **Copy message**, continue/fork/start-from commands, **Copy PR trace**
  (when in a work item), and the harness session ID.
- **Conversation** (opens first): the latest turns upfront (user, assistant, and collapsible tool
  calls), with **Load earlier** at the top to step back a batch at a time and a **Search conversation**
  box that searches the full transcript and jumps between matches (`Enter` / `Shift+Enter` or `↑` / `↓`).
- **Spawns (N)** tab: what the session spawned, one level at a time (`+3 nested` loads the next
  level). Inside a work item the tree shows that item's spawns; **All** shows every spawn of the
  session. A spawn opens the same view for its own conversation.

These are the same facts `meridian session export` puts at the top of its Markdown, so an
agent can read them without the page.

## Explore sessions as a network graph

Switch the top-bar toggle from **List** to **Graph** on a desktop browser to see how work items,
primary sessions, spawned leads, and leaf subagents connect in the current scope (all projects,
one project, a work item, or one session).

- **Time window (`Live | 24h | 7d`)** expands from currently active sessions to recent history
  over the last day or week. In **Live**, finished leaf spawns fold into a per-parent **`+N`**
  pill (hover for the agent breakdown; click to expand **`+5`** or **All** inline).
- **Navigation:** hover any node to see its state and spend. Click a **Work**, **Session**, or
  **Lead** node to open a draggable, resizable preview card beside it (latest turns, goal,
  attach/message copy buttons, and **Open →**; double-click jumps straight to its full page).
  Leaf subagent dots are hover-only.
- **Canvas controls:** type in **Find session or work…** to highlight and jump between nodes,
  drag nodes to untangle a cluster, drag the background to pan, scroll to zoom, or click **Fit**
  to frame everything.

## Copy a work item's PR trace

On a session inside a work item, open **More ▾** and click **Copy PR trace** to copy the
Markdown that `meridian spawn trace --work <item>` prints: the comment you post on the pull
request and edit after each review round. It copies the Markdown itself, not the command, so
you can paste it from a phone.

## Read a work item's files and reports

**Files** lists the work directory's regular files, newest first, and shows a file in place:
Markdown rendered, other text as text. A binary file or one over 2 MB is listed but not shown:
opening it gives its full path to copy, so you can open it in another program. Dot-files,
symlinks and anything else that is not a regular file are left out.

**Reports** lists the item's spawns grouped under each primary session, newest first. Open a row
to read its report in place; the spawn ID opens that spawn's conversation instead.

**Catch-up** appears automatically when the work directory has a `catch-up/index.html` page (as
`/catch-up-page` creates). It renders the page inside a sandboxed frame with links to open it in
its own tab or visit its published artifact when `catch-up/artifact.json` is present.

## Open it from another machine or your phone

The page uses relative URLs and needs no login, so forwarding its port is enough. From the
machine you are on:

```bash
ssh -N -L 42021:127.0.0.1:42021 homebox
```

Then open `http://localhost:42021/`. A different local port works too
(`-L 8080:127.0.0.1:42021`, then `http://localhost:8080/`). Herdr opens a `127.0.0.1` URL
printed on another machine the same way, through an ssh tunnel to `localhost`.

The server answers only requests addressed to `localhost` or `127.0.0.1`, which stops a web page
on another site from reading it through a DNS trick. So open it by one of those names: through
a LAN address or a Tailscale name it answers `400 Invalid host header`.

## When something looks wrong

**`Port 42021 on 127.0.0.1 is taken`.** A dashboard probably runs already: open
`http://127.0.0.1:42021/`, or start another with `--port 0`.

**A notice says a newer Meridian is installed.** The server checks the installed version on each
request. An old server can misread state the new version writes, so stop it and run
`meridian dashboard` again.

**A session shows `, no route`.** Meridian can't reach its message socket, usually because the
session runs in a sandbox or its socket file was removed. Its state still comes from what it
last recorded.

**A session says it has no transcript yet.** It has not finished its first turn; open it again
later. One that says it has no transcript stopped before its first turn finished. Either way the
page still shows its state and the commands that continue it or start fresh from it, as
`meridian session export` does.
