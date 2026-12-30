# Config keys and environment variables

Where Meridian reads settings, what each key does, and which variable overrides it. To change a
setting, edit the file or run `meridian config set KEY VALUE`; to check what took effect, run
`meridian config show`, which prints each value with its source (`builtin`, `file`, `user-config`,
`env var`, or `package` for a `primary.agent` that comes from one of the project's packages).

```toml
# meridian.toml — every table here is valid; run `meridian config show` to see it applied
[defaults]
max_depth = 4

[timeouts]
wait_minutes = 45
resident_poll_seconds = 20

[spawn]
deny_headless_harnesses = ["codex"]

[harness.claude]
wait_yield_seconds = 1800

[harness.claude.spawn_watch]
enabled = true

[harness.claude.idle]
keepwarm = true
keepwarm_pings = 2

[harness.pi]
load_all_pi_extensions = false
background_tasks.enabled = true
spawn_watch.enabled = true

[primary]
autocompact_pct = 70
effort = "high"
timeout = 90                         # TOML only: `config show` does not list it

[state]
retention_days = 30                  # -1 = never prune, 0 = prune immediately

[env]                                # passed to every spawned harness
OPENCODE_ENABLE_EXA = "1"

[workspace.prompts]                  # a root the harness may read and write
path = "../prompts"

[context.kb]                         # a git-backed knowledge base
source = "git"
remote = "git@github.com:team/kb.git"
path = "knowledge"
```

`config show` accepts the file as written, and prints the changed values with `[source: file]`. A
`workspace_missing_root` warning appears when `../prompts` does not exist.

## Files and precedence

| File | Holds | Owner |
| --- | --- | --- |
| `~/.meridian/config.toml` (under `MERIDIAN_HOME` if set) | Your defaults for every project; the only file that may hold command hooks, `[message]` and `[inbox]` | Meridian |
| `meridian.toml` | The project anchor (`[project] id`), committed project settings | Meridian |
| `meridian.local.toml` | This machine's overrides; not committed | Meridian |
| `mars.toml`, `mars.local.toml`, `~/.mars/config.toml` | Packages, targets, model aliases, routing defaults, `[agents.NAME]` overlays | Mars |

Meridian files layer user, then `meridian.toml`, then `meridian.local.toml`, the last winning;
environment variables beat all of them, and a command-line flag beats those. `MERIDIAN_CONFIG`
(or `--config`) names an overlay on the user config; a missing file is an error. Put CLI and runtime behavior
(timeouts, output, state, work, context, workspace, hooks, harness defaults, primary defaults) in
Meridian files, and package, model and agent settings in Mars files. Do not put `[agents.NAME]`,
`default_model` or `default_harness` in `meridian.toml`: Meridian ignores an `[agents]`
section there with an unknown-key warning. Agents themselves live in packages and in a project's `.mars-src/agents/`;
[Agents](../agents.md) teaches editing them, and the fields are in
[Agent profile reference](agent-profile.md).

Harness directories (`.claude/`, `.codex/`, `.opencode/`, `.pi/`) are Mars targets, not places
Meridian looks for configuration.

## Project identity

`meridian.toml` is the committed project anchor. Its machine-managed identity is precedence-exempt:

```toml
# managed by meridian — do not edit
[project]
id = "acme-billing"
name = "Billing service"             # optional display name
```

The ID keys all mutable state outside the repository: `~/.meridian/projects/<id>/` (runtime,
locks, caches) and `~/.meridian/context/<id>/` (default work, archive and KB roots). A directory
with `meridian.toml` or `mars.toml` has a **committed identity**, stable across moves and shared by
clones and worktrees when `meridian.toml` is committed; a `mars.toml`-only project gets its ID
written to `meridian.toml` on the next Meridian write.

When Meridian creates a new `[project] id`, it uses lowercase ASCII letters, digits, and `-` (no
`/`):

- In a git repository with a usable remote (`origin`, or the sole configured remote when there is no
  `origin` — a URL with an owner/repo path, not a local path or remote-helper syntax), the ID comes
  from the remote URL's owner and repository path (`haowjy-meridian-cli`, or all group segments such
  as `org-team-app` for nested groups), stripping `.git` and any URL credentials. A project in a
  subdirectory below the repository root appends its repo-relative path (`acme-monorepo-apps-web` vs
  `acme-monorepo-packages-web`), so two folders with the same name in one repository get distinct
  IDs. If the slug would exceed 64 characters or lose characters outside letters, digits, accents,
  and separators (`bindings/c++`, a Japanese folder name), Meridian shortens it and appends a 7-hex
  hash of the normalized segments, the same in every clone.
- Outside git, when there is no usable remote (no remote, multiple non-`origin` remotes, or a local
  path), or when `git` is unavailable, the ID is `<folder>-<7-hex>` from a lowercase ASCII slug of
  the folder name (or the main checkout's or bare repository's name for a linked git worktree; if
  that name yields no slug, `project` is used) and 7 random hex characters chosen to avoid existing
  local project IDs.

An existing `[project] id` in `meridian.toml` is never rewritten, so renaming or transferring a
repository later does not change it. An ID you set by hand is one or
more components joined by `/` (`team/proj`), each printable, none empty or starting with `.`, at
most 255 characters in all, and not starting with `adhoc.`; any command in a project whose ID
breaks that fails with an error naming the file and the value.

`name` is the display name shown beside the ID (`project_name` in `meridian context --json`, in
every `spawn list --json` row and in inbox output). It need not be unique and resolves nothing
(`--project` takes only the ID); without it the name is the folder's name. Like `id`, it is read
from `meridian.toml` only, and a `[project]` table in `meridian.local.toml` is ignored. A value
that is not a string, is empty, holds a control character or is over 100 characters is ignored
with a warning naming the file. Meridian reads it from the folder `--project <id>` would pick, so a
linked worktree shows its checkout's name.

**Ad-hoc identity.** A directory with neither marker takes an identity derived from its canonical
path, `adhoc.<slug>.<hash>`. Reads create nothing. The first runtime write materializes state
under `~/.meridian/projects/adhoc.<slug>.<hash>/` and context under
`~/.meridian/context/adhoc.<slug>.<hash>/`, and Meridian never writes into the directory itself.
Moving the directory changes its identity. `meridian init` (or `config init`) writes the scaffold
and a committed ID; **spawns, sessions and work items from before init are not carried over**, and
the command names the old ad-hoc root, which stays until retention reclaims it. No state lives in a
repo-local `.meridian/`.

`meridian doctor --global` lists every materialized ad-hoc root with its ID, origin path, reason,
last activity, size and whether it is prunable. A root becomes prunable after 30 days without a
write under its runtime or context root or a later recorded spawn or session; a root whose source
path is gone, or now holds a marker, uses the shorter of that window and 7 days. Set
`state.adhoc_retention_days` in `~/.meridian/config.toml` (project config is ignored for it) or
`MERIDIAN_STATE_ADHOC_RETENTION_DAYS`: `-1` disables ad-hoc pruning and `0` reclaims once the root
is quiescent and its latest activity is over an hour old. `doctor --prune` removes only roots
reported as prunable, runtime and context together.

## `meridian.toml` keys

`config set/get/reset` take the canonical key in the first column; the file spelling is the
table and key (`defaults.max_depth` is `max_depth` under `[defaults]`). Where a variable is shown,
it overrides the file.

| Key | Type | Default | Meaning | Variable |
| --- | --- | --- | --- | --- |
| `defaults.max_depth` | int | 3 | Deepest zero-based spawn nesting. Your session's value holds for every spawn below it; one of them can lower it but not raise it. In a spawn held lower than its config says, `config show` adds the depth in force after the value (`held_to` in `--json`) | `MERIDIAN_MAX_DEPTH` |
| `timeouts.kill_grace_minutes` | float | 0.033 | Grace before force-kill | `MERIDIAN_KILL_GRACE_MINUTES` |
| `timeouts.guardrail_minutes` | float | 0.5 | Guardrail timeout | `MERIDIAN_GUARDRAIL_TIMEOUT_MINUTES` |
| `timeouts.startup_minutes` | float | 5 | Backend boot, connection and session handshake | `MERIDIAN_STARTUP_TIMEOUT_MINUTES` |
| `timeouts.wait_minutes` | float | 30 | Default `spawn wait` timeout | `MERIDIAN_WAIT_TIMEOUT_MINUTES` |
| `timeouts.resident_deadline_seconds` | float | the caller's wait yield | A child's idle limit: seconds without harness activity before one nudge | `MERIDIAN_RESIDENT_DEADLINE_SECONDS` |
| `timeouts.resident_poll_seconds` | float | 10 | How often a resident child is checked | `MERIDIAN_RESIDENT_POLL_SECONDS` |
| `timeouts.resident_rearm_budget` | int | unlimited | Most `spawn rearm` grants (0 or more) | `MERIDIAN_RESIDENT_REARM_BUDGET` |
| `timeouts.pi_child_wave_timeout_seconds` | float | 300 | Pi spawn-watch tracked-child wave | `MERIDIAN_PI_CHILD_WAVE_TIMEOUT_SECONDS` |
| `timeouts.pi_task_ping_interval_seconds` | float | extension default | Pi background-task ping interval | `MERIDIAN_PI_TASK_PING_INTERVAL_SECONDS` |
| `spawn.default_wait_yield_seconds` | float | 3000 | Default yield interval of `spawn wait` | `MERIDIAN_DEFAULT_WAIT_YIELD_SECONDS` |
| `spawn.min_wait_yield_seconds` | float | 30 | Floor for the yield interval | `MERIDIAN_MIN_WAIT_YIELD_SECONDS` |
| `spawn.auto_bg` | bool | `true` | Detach spawns by default; see [below](#run-spawns-in-the-foreground) | `MERIDIAN_SPAWN_AUTO_BG` |
| `spawn.builtin_agents` | bool | `true` | Offer Meridian's `session-miner`; see [below](#built-in-agents) | `MERIDIAN_SPAWN_BUILTIN_AGENTS` |
| `spawn.deny_headless_harnesses` | list | `[]` | Harnesses `meridian spawn` may not launch; see [below](#deny-headless-spawn-harnesses) | |
| `harness.<h>.wait_yield_seconds` | float | Claude, Codex: 3000; others: the spawn default | Wait yield for a caller on that harness (`claude`, `codex`, `opencode`, `pi`) | `MERIDIAN_HARNESS_WAIT_YIELD_SECONDS_<H>` |
| `harness.opencode.version` | `auto`\|`v1`\|`v2` | `auto` | OpenCode backend version | `MERIDIAN_HARNESS_OPENCODE_VERSION` |
| `harness.agy.custom_agent` | bool | `true` | Run the profile as an agy custom agent (`--agent`); turn off if custom-agent billing changes, and the plugin delivers it instead. Spawns without an agent file compose the profile into their first message. Takes effect at the next fresh launch; sync updates native agent files | `MERIDIAN_HARNESS_AGY_CUSTOM_AGENT` |
| `primary.agent` | str | the project's packages choose | Agent a bare `meridian` launches. `""` launches with no agent and doesn't ask the packages; `-a ""` does so for one launch. See [Make an agent the default](../agents.md#make-an-agent-the-default-for-meridian) | `MERIDIAN_AGENT` |
| `primary.autocompact` | int | unset | Compaction threshold in context tokens (1000 or more) | `MERIDIAN_AUTOCOMPACT` |
| `primary.autocompact_pct` | int | unset | Compaction threshold as a percentage of the window (1-100) | `MERIDIAN_AUTOCOMPACT_PCT` |
| `primary.effort` | str | unset | Reasoning effort of the primary (`none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, `auto`) | |
| `primary.sandbox` | str | unset | Sandbox of the primary: `default`, `read-only`, `workspace-write`, `danger-full-access` | |
| `primary.approval` | str | unset | Approval of the primary: `default`, `confirm`, `auto`, `never` | |
| `primary.auto_update` | `sync`\|`upgrade`\|`off` | `sync` | What a launch by hand does to the project's Mars packages before the harness starts; see [below](#package-updates-at-launch) | |
| `output.show`, `output.verbosity`, `output.format` | | | Accepted and listed by `config show`, but no command reads them: choose output with `--format`, `--json` or `--verbose` | |
| `state.retention_days` | int | 30 | Age for pruning stale state (`-1` never, `0` immediately) | `MERIDIAN_STATE_RETENTION_DAYS` |
| `environment.ignore_direnv` | bool | `false` | Undo inherited direnv changes before a harness launch; see [below](#ignoring-direnv-during-harness-launches) | `MERIDIAN_IGNORE_DIRENV` |
| `experimental.skill_delivery` | `inline`\|`named` | `inline` | How a profile's loaded skills reach the prompt; see [below](#skill-delivery-experimental) | `MERIDIAN_EXPERIMENTAL_SKILL_DELIVERY` |
| `notify.*` | | | Push and email backends | `MERIDIAN_NOTIFY_*` |
| `idle.*`, `harness.<h>.idle.*` | | | Idle push, cache warning, keepwarm, state reminder, and whether a message wakes a session (`wake`) | `MERIDIAN_IDLE_*`, `MERIDIAN_HARNESS_IDLE_<KEY>_<H>` |

`notify.*`, `idle.*` and `harness.<h>.idle.*` have a table with defaults and variables in
[Notifications](../notifications.md); this page does not repeat it.

**TOML only** (accepted in the file; `config set/get/reset` do not take them and `config show`
does not list them):

| Key | Type | Meaning |
| --- | --- | --- |
| `primary.timeout` | float | Timeout of the primary, in minutes (above 0) |
| `harness.claude.spawn_watch.enabled` | bool | Load `meridian-spawn-watch` in interactive Claude primaries (default `true`) |
| `harness.pi.load_all_pi_extensions` | bool | Keep ambient extensions in spawned Pi sessions and scan `extra_extension_paths` in both roles (default `false`; a primary always keeps native discovery) |
| `harness.pi.extra_extension_paths` | list | Extension roots scanned only when `load_all_pi_extensions = true` (default: Pi's user extension dir) |
| `harness.pi.background_tasks.enabled` | bool | `managed-bash` in Pi primaries and spawns (`bash`, `bash_manage`, `/ps*`; default `true`) |
| `harness.pi.spawn_watch.enabled` | bool | The `meridian-spawn-watch` extension in Pi (`/spawn`; default `true`) |
| `harness.pi.disable_managed_bash` | bool | Legacy spelling of `background_tasks.enabled = false` |
| `[env]` | table of strings | Variables added to every spawned harness; `meridian.local.toml` overrides `meridian.toml`, and the project overrides the user file. In `meridian-next` those of `meridian.toml` count only after your yes: see [Variables for every agent](#variables-for-every-agent) |
| `work.default_worktree`, `work.worktree_base`, `work.artifacts.sync` | | Accepted, and no command reads them |

`model` under any `[harness.<harness>]` table is removed; it never selected launch models.
Use `-m`, an agent's `models` list or a Mars alias instead.

`primary.model` and `primary.harness` are no longer read; delete them. Pi's `session-boundary`
extension is always loaded in both roles, with `tool-rules` when there is an agent and
`user-append-prompt` when there isn't. None of them has a switch.

**User file only.** Command hooks, `[message]` and `[inbox]` are read from `~/.meridian/config.toml`
alone: a row in a project file is ignored with a warning, because those run outside the sandbox or
read what strangers wrote, and a repository file must not choose them. `state.adhoc_retention_days`
is also user-scope, and `meridian config set` does not write it.

| Table | Key | Meaning |
| --- | --- | --- |
| `[message]` | `people = ["meridian-comms", "deliver"]` | The command (first words, no shell, looked up on `PATH`) that `meridian message @name` runs ([Messaging](../messaging.md)) |
| `[inbox.router]` | `model`, `harness`, `effort` | What the built-in `inbox-router` agent runs on; see [below](#the-inbox-router) |
| `[[hooks]]` | `event`, `command`, `builtin`, `options`, `when`, `interval`, `enabled` | [Hooks](../hooks.md) |

## Per-key notes

### Run spawns in the foreground

`meridian spawn --prompt-file task.md` detaches and returns a spawn ID by default.
Collect the report with `meridian spawn wait <id>`. This works the same in a shell and
through the Meridian MCP tool; it does not change help, dry runs, or spawn subcommands.

For one script that needs the child's output and exit code, pass `--no-bg`:

```bash
meridian spawn --no-bg --prompt-file task.md
```

For multiple calls, set `MERIDIAN_SPAWN_AUTO_BG=false` in that script's environment.
Both override the project default; only set `[spawn] auto_bg = false` in `meridian.toml`
if you want to change the default for the whole project. An explicit `--bg` still detaches.

### Variables for every agent

Put a variable that all agents of a project need in `[env]`, so that nobody has to export it first:

```toml
# meridian.toml, committed: for everyone who works on the project
[env]
API_URL = "https://staging.example.com"
```

```toml
# meridian.local.toml, not committed: for you on this machine, and before the one above
[env]
API_URL = "http://localhost:8080"
```

Keep secrets out of `meridian.toml`, since git shares it with everyone who has the repository.

**In `meridian-next`**, the rewrite that isn't released yet, the variables of `meridian.toml` count once you have said yes to them,
because an agent or a repository that you cloned may have written them. Your first start in the project from a terminal shows them and asks. To look at
them yourself, or to change your answer:

```bash
meridian-next config confirm
```

Your answer, yes or no, holds until one of them changes. Until you have answered, agents start without them and say so.

- **You are asked when you start an agent or a chat from a terminal**, or continue or message one that has ended.
- **Without a terminal, or with `--json`, nothing waits for you.** The agent starts without the variables, and a warning names them
  and `meridian-next config confirm`. The same goes for a start on another machine: each asks its own user, so run the command there.
- **A no is to the project's values.** A variable of the same name in your own `config.toml` or `meridian.local.toml` still counts.
- **After a yes, every agent that starts there gets them**, also one that another agent starts. A variable that is set in the shell
  you start from goes before the project's.
- **In a linked worktree the main checkout's `meridian.toml` counts**, and so does the answer you gave there.
- **Only you are shown the values**, when you are asked and by `config show` and `config get`. An agent that runs those gets the
  names alone, and so do warnings and logs. The agents that get the variables can print their values.

What only you need goes in `meridian.local.toml` or in your own `config.toml`: nobody is asked about those. `meridian-next` ignores
a `meridian.local.toml` that git tracks, since whoever writes the repository would then decide what is in it. If you wrote it
yourself, take it out of git:

```bash
git rm --cached meridian.local.toml
echo meridian.local.toml >> .gitignore
meridian-next config reload
```

### OpenCode versions

OpenCode 2.x is the supported target. `harness.opencode.version = "auto"` probes
`opencode --version`; a 1.x install still works as a frozen fallback with no new features and
push-only idle.

### Skill delivery (experimental)

`experimental.skill_delivery` chooses how the skills an agent profile loads reach the prompt:

- `inline` (default): each skill's full text, after the profile body.
- `named`: the same groups and headers, but one line per skill naming `/name` and the path to its
  `SKILL.md`, telling the agent to read it now. A skill with a `variants/<harness>/SKILL.md` is the
  exception: inline delivers the variant body, but Mars reports only the base file, so `named` points
  at the base `SKILL.md`; do not compare the modes on such a skill.

The `# Available Skills` listing is the same in both. Set `MERIDIAN_EXPERIMENTAL_SKILL_DELIVERY=named`
for one run to compare token use and cost without editing config. `--continue` replays the mode
recorded at the source launch, even with the variable unset (a snapshot from before the mode was
recorded replays as `inline`); a fork is a new launch and uses the current setting. The pointer paths
are absolute, so run the comparison in a project with its own `mars.toml`: outside one, skills come
from the Mars user level (`~/.mars/`), which sits outside the directories a harness is granted, and a
strict permission mode may refuse to read them.

### Package updates at launch

Explicit commands (`meridian mars sync`, `meridian mars upgrade`, `meridian init`, or upgrading
Meridian itself) run without asking; a launch by hand didn't ask for package changes, so it asks
only when something is at stake. `primary.auto_update` applies when you start or continue a session
yourself, in a project with a `mars.toml`:

| Value | Before the harness starts |
| --- | --- |
| `sync` (default) | Check what `meridian mars sync` would install. If nothing would change, run nothing. If changes are waiting and no other open session is estimated warm (none open, or every open session estimated cold), run `meridian mars sync` without asking. Ask `[Y/n]` whenever any other live session in the project is estimated warm (using the same warm/cold estimate `meridian live` shows; unreadable estimates count as warm), whatever its app; the prompt still says which apps lose their cache (Antigravity and OpenCode re-send their conversation once on changed skills or agents) and which keep it (Claude Code and Pi). `n` or no answer changes nothing. Also reports newer versions from an hourly background `mars outdated` check (once one has finished) without offering to install them |
| `upgrade` | Read newer compatible versions from the same hourly background `mars outdated` check as `sync` — never waiting on the network before asking. When the record is missing or stale, start the background refresh and do not ask on this launch. When the record is fresh and lists newer versions not declined within 24 hours for the current `mars.lock`, always ask first: `[Y/s/n]` when pinned sync changes are also waiting (Enter runs `meridian mars upgrade`, `s` runs `meridian mars sync` only, `n` or no answer changes nothing), or `[Y/n]` when only upgrades are waiting. Declining (`n`, `s`, or timeout) suppresses that same version for 24 hours; a newer version asks right away, and any upgrade that changes `mars.lock` clears it. When no fresh upgrade offer is waiting (or it was already declined), pinned changes follow `sync`'s warm-session rule |
| `off` | No check, no prompt, and no package sync (except the automatic sync on a fresh clone, after a Meridian upgrade, or after a `spawn.builtin_agents` change, described below) |

```toml
# ~/.meridian/config.toml for every project, or meridian.toml for one
[primary]
auto_update = "upgrade"
```

[Keep packages up to date](../getting-started.md#keep-packages-up-to-date) shows the prompts and
says when to pick each value. The value comes from the project whose `mars.toml` is used (following
[Files and precedence](#files-and-precedence)), so it also holds in that project's subfolders.
This check and sync step is skipped for spawns, launches an agent makes, `--dry-run`, and launches
without a terminal (`--no-input` included); `--yes` answers yes to any prompt, and no answer in
15 seconds means no (changing nothing). Launches in `sync` and `upgrade` both read newer versions
from the hourly background check rather than querying remotes live, so a slow or offline remote
never stalls a launch (`meridian mars upgrade` and `meridian mars outdated` run by hand still query
remotes live). The `mars sync` check only contacts a remote when a locked package is not yet cached
locally; because that package is required, a download failure or 10-second timeout prints
`mars sync did not finish (...). The launch goes on.` before continuing. In every mode, any
launch except `--dry-run`, including spawns, still runs `meridian mars sync` once without asking on
a fresh clone, after a Meridian upgrade, or after a change to `spawn.builtin_agents` (when
`<project>/.mars/machine.lock` is missing or its recorded Meridian host row disagrees).

### Ignoring direnv during harness launches

```toml
[environment]
ignore_direnv = true
```

Meridian asks direnv to undo its recorded changes before it builds the harness environment: added
variables are removed, overwritten or deleted ones (`PATH` included) are restored, and the working
directory stays. Explicit launch overrides apply afterward, and the resolved setting is passed to
descendants. Override it with `MERIDIAN_IGNORE_DIRENV=true|false`, or `--ignore-direnv` and
`--no-ignore-direnv` on `meridian` and `meridian spawn`: CLI beats environment, then local, project
and user config. With no `DIRENV_DIFF` the restore does nothing; with it, direnv must be installed
and its recorded diff valid, or the launch stops. The restore target is `/`, which must hold neither
`.envrc` nor `.env`, and a shell hook or tool that loads `.env` again can bring the values back.

### Built-in agents

Meridian ships `session-miner` for delegation. It has no pinned
model and uses `default_model` or the harness's default, unless you set a model for that agent. See
[choosing the agent and model](../spawning.md#choose-the-agent-and-model) for a per-agent overlay
example.

When several sources define an agent of the same name, the first of these wins, both in spawn
lookup and in the native agent files `meridian mars sync` writes (`.agy/agents/`, and
`.claude/agents/` and the like when [agent copies](#native-agent-copies) are on):

1. the project's own `.mars-src/agents/`
2. your own `~/.mars/.mars-src/agents/`
3. Meridian's built-in agents
4. the project's installed packages
5. your user-level (`~/.mars`) packages

When two packages at one of those levels ship the same name, Mars installs one and warns about the
other. The package in your `mars.toml` beats one only another package needs, then the first listed
wins. To keep both, `rename` one: see
[when two packages ship the same name](https://github.com/haowjy/mars-agents/blob/main/docs/packages.md#when-two-packages-ship-the-same-name).

A file you committed in a target folder
(`.claude/agents/session-miner.md`) is left alone by sync, but `meridian spawn` never reads target
folders: it runs the first match in the list above. To make Claude's agent tool and
`meridian spawn` run your file, move it into `.mars-src/` with
`meridian mars adopt .claude/agents/session-miner.md`.

To turn it off, because you want a package's or your own `~/.mars` copy instead or don't want
sessions offered it, set `builtin_agents = false`:

```toml
# ~/.meridian/config.toml for every project, or meridian.toml for one
[spawn]
builtin_agents = false
```

Or run `meridian config set spawn.builtin_agents false`, which also runs `meridian mars sync`
so the change reaches the project's agent files at once, or set
`MERIDIAN_SPAWN_BUILTIN_AGENTS=false` for one shell. With it off, the profile is
excluded everywhere: if no package or user-level agent has that name, `meridian spawn subagents --all`
doesn't list it, `meridian spawn -a session-miner` fails with "agent `session-miner` not found", and
`meridian mars sync` removes it from the target agent folders it wrote it to.
If a package or `~/.mars` defines an agent of that name, turning `builtin_agents` off brings that
copy back in lookup, `meridian spawn subagents`, and the target folders on `meridian mars sync`.
When you edit either file by hand or set the variable, the next `meridian` launch notices the
change and syncs once before it starts; run `meridian mars sync` yourself to update the target
folders before then, for a harness session you start without Meridian. If
the sync `config set` runs fails, the setting is still saved and a warning names the command to
run again.
A session with no `subagents:` list is told to run `meridian spawn subagents --all` instead of being
offered it by name. A project's own `.mars-src/agents/` agent of the same name still lists, spawns
and syncs, with the setting on or off.

The setting leaves `inbox-router` alone, since meridian-comms routes the inbox through it by name,
and it leaves Meridian's skills alone. It is unrelated to `[harness.<h>] allow_builtin_agents`,
which is about a harness's own subagent feature. Mars remembers the setting from the last
`meridian mars sync`, so a plain `mars sync` run without Meridian keeps `session-miner` excluded
until a `meridian mars sync` with the setting on brings it back.

### The inbox router

`inbox-router` is an agent built into Meridian; its profile runs on OpenCode with
`opencode-go/hy4-flash-free`. To run it elsewhere, set any of `model`, `harness` and `effort` in the
user file:

```toml
# ~/.meridian/config.toml
[inbox.router]
model = "gpt-5.4-mini"
harness = "codex"
effort = "low"
```

They apply to every launch of an agent named `inbox-router`, including a project's own agent
of that name that replaces the built-in one, and they rank below `--model`, `--harness`, `--effort`
and their `MERIDIAN_*` variables and above the profile and a Mars `[agents.inbox-router]` overlay.
A `--model` or `MERIDIAN_MODEL` drops the `harness` set here, since it was chosen for another model.
An effort the model doesn't take moves to the nearest level it does, without the warning a typed
`--effort` gets. Set `model` along with `harness` unless the profile's model runs on that harness;
Mars refuses the pair otherwise. `harness` is `claude`, `codex`, `opencode` or `pi`; `effort` is one
of `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, `auto`. Any other value fails the
launch and names the file. The router reads messages strangers wrote, which is why a file a sandboxed
session can write must not pick its model.

## Context

Context tables locate active work, the knowledge base and the work archive. The built-in defaults
are user-scoped (`{user_home}/context/{project}/...`), so work and KB live outside the repo; there is
no repo-local fallback. Read `meridian context` to see where each resolved. How to set up a shared,
synced KB is in [Organizing work](../work.md). Put the tables in `meridian.toml` or
`~/.meridian/config.toml`:

```toml
[context.work]
source  = "git"
remote  = "git@github.com:team/docs.git"
path    = "project/work"
archive = "project/archive/work"

[context.strategy]                  # any other name is an arbitrary context
source = "git"
remote = "git@github.com:team/docs.git"
path   = "project/strategy"
```

| Key | Tables | Default | Meaning |
| --- | --- | --- | --- |
| `source` | all | `"local"` | `"local"` or `"git"` |
| `remote` | all | | Git remote URL; required for `source = "git"` |
| `autosync` | all | see below | Keep the clone in sync with its remote |
| `path` | all | `work`: `{user_home}/context/{project}/work`; `kb`: `.../kb`; others: none | The directory; for `git`, relative to the clone root; for `local`, an absolute path as given, or relative to the project root |
| `archive` | `work` | `{user_home}/context/{project}/archive/work` | The work archive directory |

`standing` is the one extra name with a meaning: `meridian standing` reads its `project.md` and
`agents/<agent>.md`. See [Standing orders](../work.md#standing-orders).

`path` takes two placeholders: `{user_home}` (the Meridian user home, `~/.meridian`) and `{project}`
(the project ID in `meridian.toml`). Meridian clones a git remote into a cache and resolves paths
inside the clone. Each context also becomes `MERIDIAN_CONTEXT_<NAME>_DIR` in the environment.

**`autosync`.** The `meridian-sync` daemon commits edits in the clone, fetches, merges and pushes
(`meridian sync` rows: [Command reference](commands.md#work-items-and-context)). It defaults on for
a clone Meridian manages under `~/.meridian/git/`, and off when a `[git."<url>"].path` override points
the clone at a checkout you manage; `autosync = true` on an override opts that checkout in, and the
daemon then keeps it on the remote's default branch. A clone syncs when any context naming it has
`autosync` on, and contexts in several projects can share one clone: to stop it on this machine, set
`autosync = false` in `meridian.local.toml` for each project that names it. `autosync = true` with
`source = "local"` or with no `remote` is a config error. To turn the daemon off for the machine, run
`meridian sync service uninstall`.

## Workspace

Workspace entries widen the filesystem a harness may touch. They can be declared in
`~/.meridian/config.toml` (shared across projects on this machine), `meridian.toml`
(committed layout the team expects), and `meridian.local.toml` (local overrides for this repo),
merging in that order by entry name. If `~/.meridian/ref` exists, Meridian also projects it
automatically for every harness. Workspace entries are separate from context: they create no
environment variables and are not listed in the system prompt.

```toml
# ~/.meridian/config.toml — shared across every project on this machine
[workspace.ref]
path = "~/.meridian/ref"

# meridian.toml — committed convention
[workspace.prompts]
path = "../prompts/meridian-base"

# meridian.local.toml — this machine; the same name replaces the committed or user path
[workspace.prompts]
path = "/home/user/src/prompts/meridian-base"

[workspace.local-data]
path = "/data/large-dataset"
```

`path` is the only field (required). Relative paths resolve against the project root (or against
the user config directory for `~/.meridian/config.toml`), `~` expands,
and only paths that exist as directories are projected. A name matches `^[a-z][a-z0-9_-]*$`, and
names are merge keys, not environment variables. Unknown keys in an entry give a
`workspace_unknown_key` finding and are ignored; scalars directly under `[workspace]` are invalid.
Teaching: [Organizing work](../work.md).

A committed entry that does not exist on this machine is skipped with a `workspace_missing_root`
finding (partial checkouts are fine, drift is shown); a missing user or local entry gives
`workspace_local_missing_root`, since it is likely stale. A later layer with the same name replaces
the earlier path, and new entries append in file order. There is no `enabled` field and no
subtractive override.

| Harness | How roots are projected |
| --- | --- |
| Claude Code | `permissions.additionalDirectories` in the launch's settings file (`claude-settings.json`) |
| Codex (subprocess) | `--add-dir <path>` per root |
| Codex (managed primary) | `-c sandbox_workspace_write.writable_roots=[...]` at app-server launch; `codex resume --remote` attaches without a permission override |
| OpenCode | `OPENCODE_CONFIG_CONTENT` with `permission.external_directory` entries, merged into any parent config |
| Other harnesses | Not projected (`unsupported:requires_config_generation`) |

Claude Code loads `.claude/skills/` from `--add-dir` paths but not from `additionalDirectories`, so a
skill in a workspace root is not loaded into a Meridian-launched session (checked on Claude Code
2.1.322); your own passthrough `--add-dir` still loads skills.

`config show` prints `workspace.status` (`none`, `present`, `invalid`), `workspace.sources`,
`workspace.roots.count`, `.projected`, `.skipped` and `workspace.applicability.<harness>`; `--json`
(`workspace.roots_detail`) adds each root's `name`, `source` (`committed`, `local`, `merged`), `declared_path`,
`resolved_path` and `status` (`projected`, or `skipped (path not found)`). Findings render as
`warning:` lines.

## Model catalog

`meridian mars models list` is a human display of curated harness-model pairs; `--all` includes
hidden rows and `--live` adds current eligibility, which is not a launch decision. It is not a machine
API. `meridian mars models aliases --json` is the static alias inventory (an alias's `harness` is an
authored preference, not proof of a route); `meridian mars models resolve ALIAS --json` resolves one
alias, and the launch bundle makes the final routing decision. `meridian mars models catalog --json`
is the raw models.dev cache (model IDs, provider, release date, description, context and output
limits, costs; no routes, matched aliases or availability), and `meridian mars models refresh`
forces a cache refresh. The `meridian.models.list` extension accepts only `project_root` and returns
the same catalog fields with a derived cost tier ([Extension commands](extensions-and-mcp.md)).
`meridian machine status` lists the harnesses on this machine's `PATH`. Choosing and annotating the
models an agent runs on: [Agents](../agents.md).

## Mars-owned config

Mars chooses the root: the nearest project `mars.toml`, else your user level (`~/.mars/`). A project's
sync installs your user-level packages beside its own, the project's winning a name both have; the
copies built into Meridian answer only names neither holds. Targets, aliases, routing config and the
models cache all come from the root Mars chose, which `config show`, `context` and `doctor` report as
`mars`. Mars's own pages (for example `config/mcp-and-hooks.md`, `config/choosing-models.md` and
`cli/user-level.md`) are in the docs folder `meridian mars -h` prints. The sections below are the
Mars settings Meridian's behavior depends on.

### What a package installs

A Mars package can install agents, skills, hooks and MCP servers. `meridian mars sync` renders a
package's hooks into each enabled harness's own config (for example `.claude/settings.local.json`,
`.codex/hooks.json`, `.opencode/plugins/`, `.pi/extensions/`). These are harness hooks, separate from
Meridian's event [hooks](../hooks.md). The author declares them in `hooks/<name>/hook.toml`; Mars's
`config/mcp-and-hooks.md` has the format.

### Project routing defaults

```toml
[settings]
targets = [".claude", ".codex", ".opencode", ".pi"]
default_model = "gptmini"
default_harness = "codex"
models_cache_ttl_hours = 24
```

`targets` is also launch permission: Mars may only try those harnesses, whether or not other CLIs are
installed or logged in, and an empty `targets = []` is closed. `default_model` and `default_harness`
are the project's routing defaults when no stronger CLI, environment or profile setting is present;
`default_harness` cannot revive a rejected route.

`disabled-models`, also under `[settings]`, keeps a model, a lab or a provider from running for any
agent: [Turn a model off for every agent](../agents.md#turn-a-model-off-for-every-agent).

### Native agent copies

Meridian delegates through `meridian spawn` and reads agents from `.mars/agents/`, so under Meridian
Mars writes no harness-native agent copies (`.claude/agents/` and the like) by default. To keep copies
for one harness anyway:

```toml
[settings]
targets = [".claude", ".codex"]

[settings.native_agents]
harnesses = ["claude"]
```

Each listed harness must also be an effective managed target (for Claude, `.claude` in
`settings.targets`). An explicit `harnesses` list applies outside Meridian too. Mars then writes only
the qualifying agents for it, and `.mars/agents/` stays the source for spawns. Add `every_agent = true`
under `[settings.native_agents]` to write every agent regardless of routing. Plugin-hosted harnesses
whose agents Meridian does not deliver (`.agy`) always get native copies. In Claude launches, generic
native `Agent()` is allowed only when the last sync installed at least one agent into Claude's native
directory (`mars agents list` reports it); otherwise use `meridian spawn`.

### Fan-out agent routing

```toml
[settings.meridian.fanout]
agents = ["reviewer", "browser-prober", "prober"]
```

Each listed agent is
launched only through Meridian (`meridian spawn subagents` lists it without the native marker, and the
caller uses `meridian spawn -a <name>`), and Mars writes no native copy of it, so the harness's own
agent tool does not offer it and one agent name means one model and one route.

### Deny headless spawn harnesses

The key is Meridian's (`spawn.deny_headless_harnesses`), but it acts on Mars routing, so it sits
with the Mars settings. Headless spawns are allowed on every harness, including agy.
To exclude agy, set `deny_headless_harnesses = ["agy"]`. To keep `meridian spawn`
(including `-a <agent>`) off one, name it:

```toml
[spawn]
deny_headless_harnesses = ["claude"]
```

Exclusions reach Mars before route selection, so excluded harnesses are not auth-probed; a spawn
tries the permitted routes and the agent's declared backups instead of selecting Claude and
rejecting it afterward. An explicit harness pin on an excluded harness fails. A Claude primary still
runs. `meridian spawn subagents` honors the setting. To avoid Claude-side delegation fully, also set
`harnesses = []` under `[settings.native_agents]` and sync through `meridian mars sync`.

## Environment variables

`MERIDIAN_*` is the public contract: users, agents, hook scripts and companion tools may set or read
these names as described, and they are stable. `_MERIDIAN_*` is internal plumbing, not documented and
not for callers. `src/meridian/env_registry.py` is the registry of both. Every config variable
(`MERIDIAN_MODEL` and the per-key variables in the tables above) wins over files and loses to a flag.

**Project and session handles.** Meridian sets these for the session; read them, do not rely on
setting them (except `MERIDIAN_PROJECT_DIR`, `MERIDIAN_HOME` and `MERIDIAN_CONFIG`).

| Variable | Meaning |
| --- | --- |
| `MERIDIAN_PROJECT_DIR` | The project (control) root, inherited across spawns; wins over the working directory, loses to `-C`. `meridian mars` commands use the working directory's Mars project first ([Mars](commands.md#which-project-a-mars-command-uses)). With neither, the literal working directory is used (no walk-up) as an ad-hoc project |
| `MERIDIAN_PROJECT_ID` | The project ID `meridian context --json` prints, a launch snapshot: a session keeps it even if `meridian init` later gives the directory a committed ID. `-C` into another project sets that one's |
| `MERIDIAN_MACHINE_ID` | This machine's ID (`id` in `$MERIDIAN_HOME/machine.json`); unset when that file can't be read or created |
| `MERIDIAN_HOME` | The user state root (default `~/.meridian/`) |
| `MERIDIAN_CONFIG` | Explicit user config file |
| `MERIDIAN_SESSION_ROLE`, `MERIDIAN_SESSION_AGENT` | The launch role (`primary` or `spawn`) and the resolved agent profile |
| `MERIDIAN_SPAWN_ID` | This run's ID, primary or spawn |
| `MERIDIAN_CHAT_ID` | The chat of the session that launched this run; a launch snapshot (commands read the run's own chat row, which follows `/clear` and `/resume`) |
| `MERIDIAN_ACTIVE_WORK_ID` | The attached work item's slug, informational (commands read the item from the chat row) |
| `MERIDIAN_ACTIVE_WORK_DIR` | A stable per-chat symlink (`sessions/<chat>/work`) to the work directory; follows `work start`, `switch`, `rename`, the archive on `done` and back on `reopen` |
| `MERIDIAN_TASK_DIR` | A stable per-chat symlink (`sessions/<chat>/task`) to the task directory, where the work happens; follows `meridian task-dir`, `work task-dir` and `work switch`. Outside a managed run an exported value is an explicit checkout, like `--task-dir` |
| `MERIDIAN_CONTEXT_<NAME>_DIR` | The directory of each named context (`work`, `kb`, `[context.NAME]`) |

Every session points `MERIDIAN_ACTIVE_WORK_DIR` and `MERIDIAN_TASK_DIR` at those symlinks. A harness
that matches file-permission rules against literal paths (Claude Code) does not follow them: a
profile's scoped `Edit` grant on the real path does not authorize a write through the link, so a
scoped rule needs the link's parent (`sessions/<chat>/`). Meridian's own grant covers the runtime
root, which holds both links. Precedence for the task directory and how work items use these links:
[Organizing work](../work.md).

**Runtime policy.** These override the profile for one spawn; they sit above project config and below
flags: `MERIDIAN_MODEL` (alias or canonical ID), `MERIDIAN_EFFORT`, `MERIDIAN_APPROVAL` (`yolo` is read
as `never`), `MERIDIAN_SANDBOX`, `MERIDIAN_AUTOCOMPACT`, `MERIDIAN_AUTOCOMPACT_PCT`, `MERIDIAN_TIMEOUT`
(minutes, above 0) and `MERIDIAN_RESIDENT_REARM_BUDGET`. Values: [Agent profile reference](agent-profile.md).

**Other config inputs.** `MERIDIAN_HOOKS_ENABLED` (`false` turns off every hook, notifications
included), `MERIDIAN_DEBUG` (debug telemetry output), and the Pi settings
`MERIDIAN_PI_BINARY` (executable), `MERIDIAN_PI_EXTENSION_INSTALL_ROOT`,
`MERIDIAN_PI_EXTENSION_SOURCE_ROOT`, `MERIDIAN_PI_LOAD_ALL_EXTENSIONS`, `MERIDIAN_PI_MANAGED_BASH`
and `MERIDIAN_PI_DISABLE_MANAGED_BASH`. The variable of each `meridian.toml` key is in the table above.

**Secrets.** `MERIDIAN_SECRET_<KEY>` is an explicit secret input, removed at child boundaries by
default. `MERIDIAN_NOTIFY_SMTP_PASSWORD` is read only when no password file is set, and is not a TOML
key because every spawned agent inherits it ([Notifications](../notifications.md)).

**Hook payload.** `MERIDIAN_HOOK_EVENT`, `MERIDIAN_HOOK_EVENT_ID`, `MERIDIAN_HOOK_SCHEMA_VERSION`,
`MERIDIAN_HOOK_TIMESTAMP`; for spawn events `MERIDIAN_SPAWN_STATUS`, `MERIDIAN_SPAWN_AGENT`,
`MERIDIAN_SPAWN_KIND`, `MERIDIAN_SPAWN_MODEL`, `MERIDIAN_SPAWN_DURATION_SECS`, `MERIDIAN_SPAWN_COST_USD`,
`MERIDIAN_SPAWN_ERROR`; for notifications `MERIDIAN_NOTIFICATION_TITLE`, `MERIDIAN_NOTIFICATION_BODY`,
`MERIDIAN_NOTIFICATION_PRIORITY`; for `inbox.received` `MERIDIAN_INBOX_MESSAGE_ID` and
`MERIDIAN_INBOX_MESSAGE_PATH` ([Hooks](../hooks.md)).

**Signals to Mars.** `MERIDIAN_MANAGED`, `MERIDIAN_DELIVERS_AGENTS` and `MERIDIAN_VERSION` are set by
`meridian mars` for the Mars it runs; you do not set them.
