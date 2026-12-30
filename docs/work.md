# Organize work: items, checkouts, shared context

A work item groups the spawns, sessions and notes of one effort, so the effort
survives compaction, a restart and a handoff.

```bash
git worktree add ../repo.worktrees/auth-fix -b auth-fix   # --task-dir must already exist
meridian work start auth-fix --task-dir ../repo.worktrees/auth-fix
meridian work path prompts/review.md     # inside a session: absolute path under the item's directory
meridian spawn -a subagent --prompt-file /that/printed/path --bg
meridian work done auth-fix              # archive the item when the effort ends
```

`--task-dir` takes an existing checkout and fails with `task_dir does not exist` otherwise. The
`work path` line works only inside a session; at your own terminal write the brief anywhere and
pass its path. Without a slug, `work done` needs a session's current item (`No current work item`
at a bare terminal), so name the item.

`work start` creates the item or switches to it, and attaches the current session to it.
`--task-dir` records the task directory, where the item's work happens. Every spawn the
session starts joins the item, and so does a spawn started with `--work auth-fix`. A person
at a bare terminal has no session to attach. `work start` and `work switch` warn that the
item is ready but the session links did not move. Use `meridian work show auth-fix`
to inspect the item there, or run `meridian work switch auth-fix` from the session you
want to attach.

Run `meridian work show` to check which item your session is on. If none is attached, it exits
successfully and prints “No work item attached; start one with `meridian work start`”.
With `--json`, it prints `null` instead. An explicit slug that does not exist is still an error.

## What a work item holds

- **A directory** for briefs, plans, reports and notes. It lives under
  `~/.meridian/context/<project id>/work/<slug>` (`meridian work root` prints the parent), or
  wherever `[context.work]` points. Meridian never creates a `.work` directory in your repo.
- **A checkout** (the task directory), when you set one.
- **The sessions and spawns** attached to it: `meridian work` shows active ones,
  `work show [SLUG]` one item, `work sessions [SLUG]` its sessions, and
  `spawn list --work SLUG --view all` its whole history.

| Command | Does |
| --- | --- |
| `work start LABEL [--task-dir PATH]` | Create the item if missing, or switch to it; reopens a done item |
| `work switch SLUG` | Attach this session to another item |
| `work clear` | Detach this session from its item |
| `work current` | Print the active work directory |
| `work path RELPATH` | Print an absolute path under it, creating parent directories |
| `work task-dir [PATH\|--clear]` | Show, set or clear the item's checkout |
| `work update [SLUG] --status/--desc/--goal` | Change the item's fields |
| `work rename [OLD] NEW` | Rename; with one argument, renames this session's item |
| `work done [SLUG]` | Mark done and archive the directory |
| `work reopen SLUG` | Move it back from the archive |
| `work delete [SLUG]` | Delete the item. It fails when the directory holds files unless you add `--force` |
| `work list`, `work show`, `work sessions`, `work root` | Read |

Commands that act on an item default to the session's own, and `current` names it anywhere
a slug is accepted (`spawn --work current`). `current` is reserved: `start` and `rename`
refuse it as a name.

`work done` moves the directory to the archive at once. A spawn still running keeps writing
through the same path, and its writes land in the archive. A primary attached to the item
keeps it, and `work switch` to a done item reopens it. `work rename` moves the directory and
the live executions attached to it onto the new name; an interrupted rename finishes when you
run it again with the same two names. A move never deletes either copy: if the directory
exists in both places, Meridian refuses and names both paths.

## Throwaway files go in the scratch folder

Probes, clones, logs, dumps, builds and test data don't belong in the work directory. It is kept,
and when it [syncs through git](#share-context-through-git) every one of those files goes to every
machine: a few large ones slow each sync down, and a cloned repo inside it can stop the sync. Put
them in the folder `meridian scratch` prints:

```bash
dir=$(meridian scratch) && git clone https://github.com/example/lib "$dir/lib"
echo "$dir"      # /tmp/meridian-1000/my-repo-a1b2c3/auth-fix
```

Keep the `&&`: when the command fails, `$dir` is empty and `"$dir/lib"` would mean `/lib`.

The path is made of your user ID, the project ID and the work item, so a session and its spawns on
one item get the same folder in every harness, even where a harness sets its own `TMPDIR`. A
session with no item gets a folder named for its chat, and a bare terminal gets `no-session`. On
macOS the folder is under your own temp directory in `/var/folders`. Only your user can open it.
If another user already holds the `meridian-<uid>` name, the command refuses instead of using it.

**Everything in it is temporary.** The system deletes temp files that go unused for some days, and
many machines empty temp at a reboot. Meridian keeps no record of the folder and never deletes it;
run the command again if it is gone. `work rename` starts a new folder and leaves the old one where
it was. Move what you want to keep as soon as you have it: findings into the work directory, a
script or research into its repo, large data onto a disk outside git.

A session in a sandbox that can't write there gets an error and exit code 1. Meridian doesn't widen
the sandbox for it.

## Why: stable paths for a moving target

The work directory and the checkout can change under a running agent: you switch items, finish
one, or point the item at a new worktree. Meridian keeps two symlinks per chat under the
runtime root, and puts the literal paths in the environment:

| Variable | Link | Points at |
| --- | --- | --- |
| `MERIDIAN_ACTIVE_WORK_DIR` | `sessions/<chat>/work` | The item's directory (or, with no item, the session's ambient spawn directory) |
| `MERIDIAN_TASK_DIR` | `sessions/<chat>/task` | The checkout: the execution's own pin, else its item's checkout, else the project root |

The link follows `work start`, `switch`, `rename`, `done` and `reopen`, and survives a Claude
`/clear` or `/resume`. An agent can write a prompt file at the literal path and pass it to
`--prompt-file` without resolving anything again. A path saved before a `work switch` still
names the same link, and now reaches the new item, so write a brief after your last switch.
The chat in the path is the execution's own: a primary's entry chat, or a spawn's own chat.

`meridian task-dir` prints the resolved checkout, not the link.

### Siblings share a checkout, one run can have its own

Set the item's checkout once (`work task-dir PATH`, or `work start --task-dir PATH`) and
every spawn in the item edits there. To give one run its own checkout, pass
`--task-dir PATH` to a spawn or primary launch, or run `meridian task-dir set PATH` in the
session; `meridian task-dir clear` removes that pin. A launch from a directory outside the
project counts as `--task-dir`. A child of a run that follows its item inherits no pin, so it
follows `work task-dir` and `work switch`. Use `--task-dir`, not `-C`: `-C` retargets the
whole project and control root.

An item's checkout is a path on the machine that set it. On another machine the item has no
checkout, and commands run as if none were set, with a one-line note naming the machine.

Claude Code matches file-permission rules against literal paths and does not follow these
links. A profile's scoped `Edit` grant on the real work or checkout path does not authorize
a write through the link. Meridian's root projection already covers the runtime root, which
holds both links; a scoped `Edit` rule needs `sessions/<chat>/` instead of the real path.

## Share context through git

`work` and `kb` are named contexts, and you can add more. By default they sit under
`~/.meridian/context/<project id>/`. To put them in a git repo that every machine and teammate
clones, point them at remotes:

```toml
# meridian.toml (or ~/.meridian/config.toml)
[context.work]
source  = "git"
remote  = "git@github.com:team/docs.git"
path    = "project/work"
archive = "project/archive/work"

[context.kb]
source = "git"
remote = "git@github.com:team/kb.git"
path   = "knowledge"
```

`path` is relative to the clone root. `meridian context` prints every resolved path
(`--verbose` adds the source), and `meridian context NAME` prints one. Each context also
becomes a `MERIDIAN_CONTEXT_<NAME>_DIR` variable in sessions. The remaining keys
(`autosync`, the `{user_home}` and `{project}` placeholders, extra `[context.NAME]` tables)
are in [reference/configuration.md](reference/configuration.md).

### Use your own checkout

If you already have a context's repo checked out and want to edit it there, instead of in
Meridian's clone under `~/.meridian/git/`, point the remote at your checkout in your user
config:

```toml
# ~/.meridian/config.toml
[git."git@github.com:team/docs.git"]
path = "~/code/docs"
```

The key is the `remote` exactly as the context writes it (a trailing `.git` or `/` doesn't
matter). Every project that uses that remote now resolves into `~/code/docs`, which
`meridian context --verbose` shows. Sync leaves your checkout alone, so committing and pulling
are yours; to have the daemon do it, set `autosync = true` on the context, and keep the checkout
on the default branch.

### The sync daemon

`meridian-sync`, which ships with meridian-cli, keeps each git context's clone in step with
its remote: it commits local edits, fetches, merges and pushes. It is the only thing that
syncs. The first time a person runs `meridian` in a project with a git context, Meridian
installs it as a user service (a systemd user unit on Linux, a launchd agent on macOS) and
prints one line. It is not installed from an agent session, from a dev install, or when
`MERIDIAN_HOME` is not the default; use `meridian sync service install` or
`meridian sync run` there. Without a service manager (a container, WSL without systemd), run
`meridian sync run` under whatever supervises processes.

| Command | Does |
| --- | --- |
| `meridian sync status` | The service, the daemon, and each clone: `synced`, `retrying`, `stopped`, `pending` or `off`, with the reason and fix when stopped (`--json` for scripts) |
| `meridian sync now [CONTEXT]` | Ask for a pass, wait up to 60 s, print each clone's state. Exits non-zero unless every clone ended `synced` |
| `meridian sync run` | Run the daemon in the foreground |
| `meridian sync service install` / `uninstall` | Add or remove the user service; `uninstall` also stops a later launch from reinstalling it |

`autosync = false` on a context turns sync off for it. A clone syncs when any context that
names it has `autosync` on.

A clone stops when its last pass conflicted, when passes have failed for 15 minutes, or when
it left the default branch. `meridian` prints a line per stopped clone before the harness
starts, and `meridian doctor` shows it. On a merge conflict the daemon writes
`SYNC-CONFLICT.md` into each context directory of the clone (never committed; it goes away
after the next good pass). Say so in each context's `AGENTS.md`, so an agent that finds the
file knows what to do. `meridian sync now` on a conflicted clone prints each conflicting
file with both sides.

### An ssh remote needs an agent the service can see

The service starts outside your shell, so a `SSH_AUTH_SOCK` set only in a login shell is not
there. The symptom is `meridian sync status` showing `fetch_failed` with
`Permission denied (publickey)`, and, after 15 minutes, a stopped clone. This was not run on
a real ssh remote for this page; the commands are the standard systemd and OpenSSH ones.

1. Start an ssh agent in your login session and add your key: `ssh-add`.
2. Make the agent's socket known to the user service manager:
   `systemctl --user import-environment SSH_AUTH_SOCK`. A socket-activated agent
   works too.
3. If `meridian sync status` still shows the failure, run `meridian sync service install`,
   which repairs a stopped daemon so it starts with the variable.
4. Run `meridian sync now`. Every clone should end `synced`.

An https remote with a credential helper avoids the agent altogether.

## Standing orders

A standing order is a rule an agent keeps getting wrong in this project that `AGENTS.md`
and the agent's profile can't hold: `AGENTS.md` loads for every agent, and a profile applies
in every project. "The reviewer here runs the full suite, not the quick gate" is one; "the
GPU on this box is shared, ask before using it" is another. Keep the bar as high as for
`AGENTS.md`: a mistake made twice, or a fact no file shows. Explanations still go in
`.context/` or the knowledge base.

Orders are Markdown files you write by hand, under two roots with one layout:

```text
<root>/project.md          every agent on this project
<root>/agents/<agent>.md   one agent profile on this project
```

The shared root is the context named `standing`, so it syncs to every machine like any
other git context. It can live in the same repo as your work items:

```toml
# meridian.toml
[context.standing]
source = "git"
remote = "git@github.com:team/docs.git"
path   = "project/standing"
```

Set the context up as in [Share context through git](#share-context-through-git). The local
root is `~/.meridian/context/<project id>/standing/`, for orders that hold only on this machine;
`meridian context` prints the ID as `project_id`. Meridian creates neither root: make the
directories and files yourself.

Agents read them with `meridian standing`. Every session Meridian launches, primary or spawned,
is told to run it when it starts and again after a compaction or `meridian work switch`; nothing
puts the text into a prompt. The exception is an agent whose profile sets
[`standing-context: false`](reference/agent-profile.md#standing-context), such as a blind reader
that must judge a draft knowing only its brief: it is never told about standing orders or the
work item's goal.

```console
$ meridian standing
Standing: my-app · agent tech-lead · work auth-fix

--- project (shared): /home/me/.meridian/git/team-docs/project/standing/project.md ---
Run `uv run pytest tests/` before signing off; the quick gate misses the API tests.

--- tech-lead (this machine): /home/me/.meridian/context/<project id>/standing/agents/tech-lead.md ---
The staging database on this box is read-only; use the fixtures.

Work: auth-fix
Status: open
Goal: ...
...
Spawns: 1 active, 4 finished: meridian spawn list --work auth-fix --view all --limit 5

Agents to delegate to, with their models and when to use each: meridian spawn subagents
```

It prints the shared `project.md`, the shared `agents/<agent>.md`, then the local pair, and
then the work item's details as `meridian work show` prints them, without the active-spawn
and session tables; the one `Spawns:` count line stays. The last line appears only for a session whose launch lets it start spawns;
staffing rules for your project ("reviewers run on the strongest model") belong in a standing
file. The agent is the profile the session was launched with; a session with no
profile, or a person at a terminal, gets only the `project.md` files. A file that is missing,
empty or only whitespace is skipped. A file that can't be read is skipped with a warning.
`--json` gives the same content as fields: `project` and `project_id`, `standing` (each
file's `scope`, `store`, `path` and `text`), `agent`, `may_spawn` and `work` (`null` when
unknown or absent), `spawn_id` and `chat_id` (the session answered for, and the chat its work
item was read from; `null` when there is none) and `warnings`.

### Another session's standing orders

Pass a spawn ID or chat ID to see what that session sees. Use it before you judge a spawn's
work, to check which orders and work item it is running under now, or to see what a session in another
project or on another machine is working on.

```console
$ meridian standing p123
Standing for p123 (c45): my-app · agent reviewer · work auth-fix

--- project (shared): /home/me/.meridian/git/team-docs/project/standing/project.md ---
Run `uv run pytest tests/` before signing off; the quick gate misses the API tests.

Work: auth-fix
...
```

The first line names the spawn and its chat. The answer comes from that session's project,
agent and chat, wherever it lives, never from your own environment, so a spawn ID from another
project prints that project's orders and that chat's work item. A command it prints for you to
run carries `-C` with that project, unless your shell is already in it.

- A spawn ID answers for that spawn, with the work item of the chat its record names.
- A chat ID answers for the run live in that chat now, else the spawn that ran it; to ask about
  an earlier run in the chat, pass its spawn ID.
- `@latest`, `@last-failed` and `@last-completed` name a spawn in the current project.
- `<machine>/<id>` runs the command on that machine.

Without an attached work item the line reads `No work item attached`, with no advice to start
one: `meridian work start` would attach your chat, not theirs. The delegation line appears only
for your own session, because only your launch records whether you may spawn. A harness session
ID Meridian has no record of fails with `not found`.

Every agent on the project can read every standing file, so keep secrets out of them. If you
already use a context named `standing` for something else, Meridian reads only `project.md`
and `agents/*.md` from it; rename the context if those names are taken.

## Workspace roots for sibling repos

An agent can only touch the project and the paths Meridian projects into its sandbox. To work
across sibling repos, add workspace roots:

```bash
meridian workspace init       # writes meridian.local.toml with a commented example
```

```toml
# meridian.toml: the layout the team expects
[workspace.prompts]
path = "../prompts"

# meridian.local.toml: this machine only; same name replaces the committed path
[workspace.local-data]
path = "/data/large-dataset"
```

A relative path resolves against the project root. Only roots that exist as directories are
projected: Claude gets them as `permissions.additionalDirectories`, Codex as `--add-dir`,
OpenCode through `OPENCODE_CONFIG_CONTENT`. A committed root missing on your machine is
skipped with a `workspace_missing_root` finding; a stale local root gives
`workspace_local_missing_root`. `meridian config show` reports `workspace.roots.projected`
and `.skipped` (`--json` lists each root).

Workspace roots live only in repo-local files, never in user config, because they widen
what an agent may touch. There is no way to switch off a committed root except to remove its
directory. Skills in a root's `.claude/skills/` are not loaded into a Claude session
Meridian launches (checked on Claude Code 2.1.322). Names match `^[a-z][a-z0-9_-]*$`. The
full schema is in [reference/configuration.md](reference/configuration.md).

## Check the documents agents read and write

Agents find their way through `AGENTS.md`, `.context/` and links between documents, and follow a
broken link to nothing. Run these before committing what a session wrote:

```bash
meridian kg check docs         # broken links and leftover conflict markers
meridian qi check              # .context/ folders without CONTEXT.md, broken links in AGENTS.md
meridian mermaid check docs    # Mermaid diagram syntax
```

`kg check` reports a broken link as a warning and exits 0; add `--strict` to fail a script or CI
on it. `meridian qi list` shows where the guidance files are, `meridian qi graph src/auth` prints
the guidance beside a path, and `meridian kg graph docs/index.md` shows what a page links to.

## Show someone a page or a folder in a browser

When an agent leaves an HTML report you want to read on another device, serve its folder over
[Tailscale](https://tailscale.com/) instead of copying files around. You need `tailscale`
installed and signed in, with Serve enabled for your tailnet.

```bash
meridian artifact serve reports
```

```
https://host.example.ts.net:50947/reports/
pid 1697171 · TTL 2.0h · stop with: meridian artifact stop reports
```

Only your tailnet can open that URL, and it can open everything in the folder, so serve one that
holds only what you mean to share. The serve keeps running after your terminal or session ends,
and stops by itself when its lifetime passes: the URL stops working and its Tailscale route is
removed, even if the machine was asleep at the time. Set the lifetime to how long someone needs
the page:

```bash
meridian artifact serve reports --ttl 30m    # default 2h; also 90s or 1d
```

`--persistent` keeps a serve until you stop it. To see what is being served, or stop it early:

```bash
meridian artifact list            # every serve, with its folder and URL
meridian artifact stop reports    # by name (the folder's, or --slug) or local port
```

A serve doesn't come back after a crash or reboot, but its Tailscale route can stay behind and
publish whatever program uses that port next. `meridian artifact gc`, or your next
`artifact serve`, removes it, except for a `--persistent` serve, which you stop yourself.

`--funnel` publishes to the public internet, where anyone with the URL can read the folder. It
needs Funnel allowed for your tailnet.
