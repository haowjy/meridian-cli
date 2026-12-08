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

The left side lists open work items, each with its goal as the headline (its description when
it has no goal). Beside each name is what its live primary sessions are doing, in the order the
list is sorted:

| Shown | Means |
| --- | --- |
| `waiting` | A session is waiting on you |
| `working` | A session is mid-turn |
| `spawns running` | Its sessions are idle while spawns they started still run; they pick up when those finish |
| `2 unread` | Background spawns finished and their session hasn't seen the results yet |
| `warm` | A session is idle and a message reaches it cheaply |
| `COLD` | A session is idle and its prompt cache has expired: a message needs `--wake` |
| `3d` | Nothing is live; the newest spawn on it started this long ago |

Items quiet for over a week fold under one line at the bottom. Live sessions on no work item
are one row per project, `No work item`, below the items.

**All recent projects** reads the 25 most recently active projects, or as many as it can in
1.5 seconds; projects with a live session always come first. The rail says how many it left
out. Pick a project in the list at the top to see all of its items.

## Decide what to do with a session

Open a work item to see its sessions in three groups: working now, online and idle, and recent
sessions that have stopped. Each live session's state reads as `meridian live` prints it, for
example `idle 12m (warm)` with `2 spawns running under it`, so the page and the CLI never
disagree. A live session shows the command that attaches your terminal to the tmux pane or herdr
terminal it runs in, and a `meridian message` command for it. **All live primaries** at the top
is `meridian live` for every project.

Open a session to decide whether to continue it, hand it off or leave it:

- Its state, and the command that continues it (`meridian --continue c123 -C …`), forks it
  when it is still running, or starts a fresh session from it (`meridian --from c123 -C …`).
- **What it was asked** and **Where it ended**: its first request and its last answer.
- **Spawns**: what it spawned, one level at a time. `+3 nested` loads the next level. Inside a
  work item the tree shows that item's spawns; **All** shows every spawn of the session. A
  spawn opens the same view for its own conversation.
- **Show every turn** loads the whole conversation. Tool calls fold to a one-line preview and
  open to their output; there are no diffs.

These are the same facts `meridian session export` puts at the top of its Markdown, so an
agent can read them without the page.

## Copy a work item's PR trace

On a session inside a work item, **PR trace** copies the Markdown that
`meridian spawn trace --work <item>` prints: the comment you post on the pull request and edit
after each review round. It copies the Markdown itself, not the command, so you can paste it
from a phone.

## Read a work item's files and reports

**Files** lists the work directory's regular files, newest first, and shows a file in place:
Markdown rendered, other text as text. A binary file or one over 2 MB is listed but not shown:
opening it gives its full path to copy, so you can open it in another program. Dot-files,
symlinks and anything else that is not a regular file are left out.

**Reports** lists the item's spawns, newest first. Open a row to read its report in place; the
spawn ID opens that spawn's conversation instead.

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

**A session shows `no route`.** Meridian can't reach its message socket, usually because the
session runs in a sandbox. Its state comes from what it last recorded.

**A session says it has no transcript yet.** It has not finished its first turn; open it again
later. One that says it has no transcript stopped before its first turn finished. Either way the
page still shows its state and the commands that continue it or start fresh from it, as
`meridian session export` does.
