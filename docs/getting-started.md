# Get started

Install Meridian, install some agents, and run one spawn. About ten minutes.

```bash
uv tool install meridian-cli
meridian init --add haowjy/meridian-base --link claude,codex,opencode,pi   # in your repo
meridian spawn -a subagent -p "Review src/ for bugs" --dry-run
```

`uv tool update-shell` and a new shell fix a "meridian: command not found". macOS and Linux
are supported; Windows is not. Meridian coordinates harnesses; it does not replace them, so
install at least one.

## The harnesses

| Harness | Launch a primary | Spawn into it | Notes |
| --- | --- | --- | --- |
| Claude Code | `meridian claude` | yes | |
| Codex CLI | `meridian codex` | yes | |
| OpenCode | `meridian opencode` | yes | |
| Pi | `meridian pi` | yes | |
| Antigravity (`agy`) | `meridian agy` | yes | spawns run headless; the plugin holds interactive sessions |

Meridian routes each model to a harness from the Mars model catalog and the harnesses you have
installed (`meridian mars models list` shows the pairs). `meridian machine name --json`
shows which of them Meridian finds on this machine's `PATH`. Per-harness behavior is in
[harnesses.md](harnesses.md).

## Launch a primary session

`meridian` with no arguments starts a primary session in the default harness. `meridian codex`
(or `claude`, `opencode`, `pi`) picks the harness. Add `-a AGENT` to choose an agent and
`-m MODEL` to choose a model. The primary session is the one you talk to; it spawns the
rest.

A bare directory works: Meridian keeps its state under `~/.meridian/` and writes nothing
into the directory. Run `meridian init` when the project should keep one identity across
clones and worktrees. It writes `meridian.toml` with a machine-managed `[project] id`.

## Install agents and skills

Agents and skills come in packages that Mars (bundled with Meridian) installs. A package
is a folder or a git repo with a `mars.toml` that has `[package]` and `schema = 1`.

### For one project

Mars needs a project root before `meridian mars add` works. Bare `meridian init` creates
`meridian.toml` only, and `meridian mars add` then stops with
`no project Mars root here; run 'meridian init --link <harness,...>'`. Prepare the project
and install a package in one command:

```bash
cd your-repo
meridian init --add haowjy/meridian-base --link claude,codex,opencode,pi
meridian mars list                # the installed agents and skills
```

Name every harness you use after `--link`, separated by commas: `claude`, `codex`, `opencode`,
`pi`, `agy`. A name Mars doesn't know, such as `cluade`, stops the command before it creates or
changes anything. To give the skills to a tool Mars doesn't know, write its directory with the
dot: `--link claude,.mytool`.

Leave `--link` out and a project's first package links the harness folders it already has, such as
a `.claude/` you committed. With no such folder nothing is linked, so name the harnesses yourself.

`--link` also decides which harnesses Meridian will run in this project: a harness whose
directory the project doesn't link is refused (`disabled_target`) even when it is installed.
Adding `grok` copies the package's skills into `.grok/skills/` (Meridian cannot launch Grok). You
can link more later with `meridian mars link codex,pi`.

A package can name the agent its author wants you to start in. Plain `meridian` then starts that
agent, so you don't have to find out which one to pick:

```text
$ meridian init --add ../writing --link claude
...
  Primary:    muse (default of package writing)
$ meridian
Agent: muse (default of package writing)
```

Meridian asks at each launch and saves no copy, so a teammate who clones the project starts `muse`
too, and if a later release of the package names another agent, you get that one when you upgrade.
With several packages, the first one in `mars.toml` that names an agent wins. An agent you set
yourself always beats the package's, and `init` says so. To choose your own, or to start with no
agent, see [Make an agent the default](agents.md#make-an-agent-the-default-for-meridian).

`meridian bootstrap --add PACKAGE --link claude,codex` does the same setup and also launches
a guided first session.
`meridian mars sync` re-installs from `mars.toml`. Files you add to an installed skill in a
linked directory, such as `.claude/skills/<skill>/notes.md`, stay untouched through syncs,
updates and `meridian mars unlink`; when a package version changes, or when you run
`meridian mars sync --force` or `meridian mars repair`, Mars warns and saves any installed
file you edited under `.mars/conflicts/` before replacing it. `meridian mars upgrade` is the
only command that moves a package to a newer release.

A local package works the same way, by path. It fails if its `mars.toml` has no
`schema = 1`:

```toml
# my-package/mars.toml
[package]
name = "mypkg"
version = "0.1.0"
schema = 1
requires-mars = ">=0.56.2"        # [package.primary] needs it

[package.primary]                 # optional: the agent people should start in
agent = "muse"                    # agents/muse.md
```

```bash
meridian mars add ../my-package
```

### Keep packages up to date

Explicit commands — `meridian mars sync`, `meridian mars upgrade`, `meridian init`, or upgrading
Meridian itself — do their job without asking. A launch by hand didn't ask for package changes, so
it asks before changing anything, and only when something is at stake.

By default, starting or continuing a primary session yourself checks whether `meridian mars sync`
would install any pinned changes (`primary.auto_update = "sync"`): edits to `mars.toml`, the locked
versions in `mars.lock`, your own agents and skills under `.mars-src/`, or deleted files in linked
harness directories. It does not move packages to newer versions.

What is at stake during a sync: rewriting skill or agent files on disk invalidates the prompt cache
of already-open Antigravity sessions in the same project (forcing each to re-send its whole
conversation once), and affects OpenCode on some agent changes; Claude Code and Pi keep their cache,
and a session whose cache has already gone cold has nothing to lose. Meridian uses the same
warm/cold estimate `meridian live` shows (and treats an unreadable estimate as warm). When any other
open session in the project is estimated warm (whatever its app) and `sync` has changes to install,
Meridian names the open sessions, says which apps lose their cache and which keep it, and asks
first:

```text
$ meridian -a tech-lead
Package changes in /home/me/my-project: 1 item to install.
Newer version available: meridian-base v0.35.10 → v0.35.11. To upgrade, run `meridian mars upgrade`.
2 other sessions are open here (Antigravity c25938; Claude Code c25940 keeps its cache). Installing now changes skills or agents, so Antigravity re-sends its conversation once.
Install before launching? [Y/n] (no in 15s)
```

Pressing Enter runs `meridian mars sync`. Answering `n`, or giving no answer within 15 seconds,
changes nothing and goes on with the launch. When no other session is open, or every open session is
estimated cold, `sync` installs pinned changes without asking. When nothing would change, a launch
leaves the project's files alone. In `sync` mode, the `Newer version available:` line comes from a
background check refreshed once an hour so it never slows down a launch; until the first check
finishes, the line is omitted.

To change what a launch by hand does, set `primary.auto_update` in a `meridian.toml` beside the
project's `mars.toml` (or run `meridian config set primary.auto_update upgrade`):

```toml
[primary]
auto_update = "upgrade"    # or "sync", "off"
```

- `sync` (the default) keeps launches aligned with pinned edits to `mars.toml`, `mars.lock`, and
  `.mars-src/`, asks before installing whenever any other open session in the project is estimated
  warm, and reports newer versions from an hourly background check without offering to install them.
- `upgrade` learns about newer compatible releases from the same hourly background check as `sync`,
  so launches never wait on the network before asking (`meridian mars upgrade` and
  `meridian mars outdated` run by hand still check remotes live). When the record is missing or
  stale, a launch starts the background refresh and does not ask this time; once a fresh record
  lists newer releases, Meridian asks before moving packages (since that changes `mars.lock`) and
  runs `meridian mars upgrade` only if you agree. Answering `n`, `s`, or letting the prompt time
  out remembers that declined version for 24 hours so later launches don't ask about it again; a
  newer release asks right away, and any upgrade that changes `mars.lock` clears the suppression.
  Commit `mars.lock` after upgrading if the project tracks it.
- `off` never checks, never asks, and never changes packages at launch. Pick `off` (or answer `n`
  to a prompt) when you want to avoid touching files under open Antigravity or OpenCode sessions
  or manage installed files yourself. Even with `off`, any launch
  except `--dry-run`, including spawns, still runs `meridian mars sync` once without asking when a
  project has never been synced, when Meridian itself was upgraded, or when the built-in-agent
  setting (`spawn.builtin_agents`) changed.

The setting holds in the project's subfolders too. To set it for all your projects, put the same
lines in `~/.meridian/config.toml`; a project's own value wins.

With `auto_update = "upgrade"`, once the hourly background check has recorded a newer release that
its constraint in `mars.toml` allows, Meridian lists the updates and asks first:

```text
$ meridian -a tech-lead
Package changes in /home/me/my-project: 1 item to install.
Mars package updates in /home/me/my-project:
  meridian-base v0.35.10 → v0.35.11
1 other session is open here (Antigravity c25938). Installing now changes its skills or agents, so it re-sends its whole conversation once.
Upgrade before launching? [Y/s/n] (s = sync pinned only; no in 15s)
```

- Pressing Enter installs any pinned changes and runs `meridian mars upgrade` to fetch and install
  the listed packages (a session you continue with `--continue` keeps the agent prompt it started
  with).
- Answering `s` (shown when pinned changes are also waiting) installs only the pinned changes with
  `meridian mars sync`, keeps the locked package versions, and suppresses that upgrade offer for
  24 hours.
- Answering `n`, or giving no answer within 15 seconds, changes nothing — not even the pinned sync —
  and suppresses that same upgrade offer for 24 hours.

When only newer releases are waiting (no pinned edits), the prompt is `[Y/n]`. When no fresh
upgrade offer is waiting (the background record is missing, stale, up to date, or already declined
within 24 hours), `upgrade` handles any pinned changes under the same rule as `sync`: it installs
without asking when no other session is open or every open session is cold, and asks `[Y/n]`
otherwise.

The update list shows only newer releases you can refuse. When an edit to `mars.toml` rules out the
locked version of a package, a sync moves it too, so it is part of the pinned changes rather than
listed as an optional upgrade. User-level packages installed with `--user` (see below) are never
upgraded by a project launch — run `meridian mars --user upgrade` for those — though a project sync
still copies their items in.

Ctrl-C skips whichever step is running, and the launch goes on. It also goes on when a step fails,
for example offline. If Ctrl-C stopped an upgrade that was already writing files, that session can
start with some of the new agents and skills; the next launch recovers the interrupted write when
you agree to upgrade or run `meridian mars sync` / `meridian mars repair`.

### Share a project with your team

Commit `mars.toml` and `mars.lock`, and everyone who syncs gets the same package versions. In a
project that `meridian init` set up in 0.46.0 or later, `mars.lock` holds only those versions, so
git shows a change only when a dependency changes. In an older project the file also records what
one machine installed, so it changes with whoever synced last and causes merge conflicts. To
switch, set the line below in `mars.toml`, then run `meridian mars sync` and commit both files:

```toml
[settings]
min_mars_version = "0.57.0"
```

Do it once everyone on the project has Meridian 0.46.0: an older one refuses a switched project. The
[upgrade notes](upgrading.md#mars-057-marslock-can-be-the-same-on-every-machine) list the steps for
a team.

The switch also makes the hook and MCP server entries in `.codex/`, `.opencode/`, `.pi/` and
`.mcp.json` the same on every machine, except on Windows. Commit those too when people without
Meridian should get them from a plain `git clone`; Mars's docs say
[which folders go with them](https://github.com/haowjy/mars-agents/blob/main/docs/README.md#committing-tool-configs).

### For yourself, in every directory

Packages at the Mars user level (`~/.mars/`) work in bare directories and in every project:

```bash
meridian mars --user add haowjy/meridian-base
meridian mars --user list
```

A project installs your user-level items the next time its own `meridian mars sync` runs,
and an item of the same name from the project's packages wins. `meridian mars --user ...`
needs Mars 0.41.0 or newer; Meridian checks before it forwards. The user level has no
`targets`, so it permits every harness. Which root Mars picked shows as `mars_root` and
`mars_scope` in `meridian config show`, and as `mars_roots.primary` and `mars_roots.scope` in
`meridian doctor`.

## Run one spawn

Write the task to a file, start the spawn in the background, wait, read the report:

```bash
meridian spawn -a subagent --prompt-file review-brief.md
meridian spawn wait p12          # use the spawn ID printed above
```

The spawn detaches by default and prints an ID such as `p12`. `spawn wait p12` returns when the spawn finishes, with
its report. (`spawn wait` with no ID is for an agent inside a Meridian session, where it waits
for the spawns that agent started; at your own terminal it refuses.) The report is what the agent wrote at the end; Meridian stores it with the spawn.
`meridian spawn show p12` reads it again later, and `meridian session log p12` reads the
transcript. [spawning.md](spawning.md) covers the rest, including why a file and a separate wait.

To see what a spawn would do without paying for it, add `--dry-run`. It prints the model,
the harness, the command and the permissions the harness will enforce, and runs nothing:

```bash
meridian spawn -a subagent -p "Review src/ for bugs" --dry-run
```

`meridian spawn subagents` lists the [built-in `session-miner`](spawning.md#choose-the-agent-and-model)
at your terminal. Add `--all` to see every agent the project has, or pass an agent's name to see
what it runs on.

## Check the setup

| Command | Shows |
| --- | --- |
| `meridian config show` | The resolved config, each value with its source, and the Mars root |
| `meridian mars models list` | The models Mars knows, per harness; `--live` adds whether each is usable now |
| `meridian machine name --json` | Which harnesses are on this machine's `PATH` |
| `meridian machine status` | The same for each saved remote machine (it prints nothing when you have none) |
| `meridian doctor` | The project, the state directory and stale files. It checks no harness |

## Complete commands with Tab

For bash, zsh or fish, install the completion script once and open a new shell:

```bash
meridian completion install --shell bash --add-to-startup
```

In zsh it loads only if `compinit` runs after the `fpath` line this adds to `~/.zshrc`; put
`autoload -Uz compinit && compinit` below that line. `meridian completion zsh` (or `bash`, `fish`)
prints the script, for a setup you manage yourself.

## Where to go next

- [spawning.md](spawning.md): delegate work and read the results.
- [agents.md](agents.md): choose, change and write agents.
- [work.md](work.md): work items, checkouts and shared context.
- [messaging.md](messaging.md): talk to other sessions, people and machines.
- [notifications.md](notifications.md) and [hooks.md](hooks.md): be told when something needs you,
  or run your own command on it.
- [dashboard.md](dashboard.md) and [statusline.md](statusline.md): see what every session is doing.
- [reference/commands.md](reference/commands.md) and
  [reference/configuration.md](reference/configuration.md): every command and key.
- [troubleshooting.md](troubleshooting.md): when something goes wrong.
