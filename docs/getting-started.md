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

By default, starting or continuing a primary session yourself runs `meridian mars sync` first
(`primary.auto_update = "sync"`). That installs what `mars.toml`, `mars.lock`, and your own agents
and skills in `.mars-src/` already say and restores deleted files in linked harness directories,
without moving packages to newer versions or asking. A sync or upgrade that changes skill or agent
text costs already-open Antigravity sessions one uncached turn (and OpenCode on agent changes; Pi
and Claude Code keep their cache). Rewriting unchanged files keeps the cache, whereas pulling newer
releases on every launch would pay that cost repeatedly, so moving packages to newer versions is
opt-in. Run `meridian mars upgrade` when you want newer versions, or choose `off` if you want
launches to leave installed files alone.

To change what a launch by hand does, set `primary.auto_update` in a `meridian.toml` beside the
project's `mars.toml` (or run `meridian config set primary.auto_update upgrade`):

```toml
[primary]
auto_update = "upgrade"    # or "sync", "off"
```

- `sync` (the default) suits a project where you decide when versions move, while keeping every
  terminal launch aligned with edits to `mars.toml` or `.mars-src/` and restoring deleted files in
  linked harness directories. Each primary launch you make at a terminal runs `meridian mars sync`
  and shows what it prints, without asking.
- `upgrade` suits a project where you want new releases as they come out without running
  `meridian mars upgrade` yourself. An upgrade updates `mars.lock` beside `mars.toml`; commit it if
  the project tracks it.
- `off` suits a project where you want no package changes at launch — to protect the prompt cache of
  other open Antigravity or OpenCode sessions from any sync edits, manage installed files yourself,
  or skip sync work on a slow connection. Run `meridian mars sync` or `meridian mars upgrade` when
  you want them. Even with `off`, any launch except `--dry-run`, including spawns, still runs
  `meridian mars sync` once when a project has not been synced yet, or when its `.mars/machine.lock`
  host row no longer matches the current Meridian version or `spawn.builtin_agents` setting.

The setting holds in the project's subfolders too. To set it for all your projects, put the same
lines in `~/.meridian/config.toml`; a project's own value wins. Launch-time `upgrade` checks skip
packages you installed with `--user` (see below); run `meridian mars --user upgrade` for those. A
launch sync still installs your user-level items.

With `auto_update = "upgrade"`, when you launch a session in a project and a package has a newer
release that its constraint in `mars.toml` allows, Meridian asks first:

```text
$ meridian -a tech-lead
Mars package updates in /home/me/my-project:
  meridian-base v0.35.10 → v0.35.11
Upgrade before launching? [Y/n] (no in 15s)
```

Enter upgrades: you see what `meridian mars upgrade` prints, and the session starts with the new
agents and skills (one you continue keeps the agent prompt it started with). `n` keeps the locked
versions, and the next launch asks again. With no answer in 15 seconds, the launch goes on as if you
had said `n`, so a session you started and walked away from still starts.

In `upgrade` mode, a launch also runs `meridian mars sync` when there is something else to install:
a package someone added to `mars.toml`, an agent or skill you edited in `.mars-src/`, or a missing
file in `.mars/` or a harness folder. If newer releases are waiting too, it asks about them first.
Pressing Enter upgrades and installs the rest; `n` installs the rest and keeps the versions it
listed. When nothing changed, the launch leaves nothing on screen.

The question lists only versions you can refuse. When an edit to `mars.toml` rules out the locked
version of a package, or you upgraded one of your user-level packages (`~/.mars/`), any sync moves
it, so the launch moves it whatever you answer and doesn't list it.

Ctrl-C skips whichever step is running, and the launch goes on. It also goes on when a step fails,
for example offline. If Ctrl-C stopped an upgrade that was already writing files, that session can
start with some of the new agents and skills. The next launch asks again: Enter finishes the upgrade,
and `n` removes the agents and skills the interrupted upgrade had added. An item the upgrade had
already updated stays on the new version until you upgrade or run `meridian mars repair`.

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
