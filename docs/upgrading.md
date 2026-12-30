# Upgrade notes

One section per Meridian release, newest first. Each topic under a release says what changed, what to do and why, and links to the page that teaches the feature as it is now. Find your version, then read every release between it and the current one.

## 0.46.2

### `upgrade` mode reads the hourly background check instead of waiting on remotes

- **What changed.** With `primary.auto_update = "upgrade"`, a launch by hand now learns about newer
  compatible package versions from the same hourly per-project background record that `sync` mode
  uses (`~/.meridian/projects/<id>/mars-outdated-cache.json`) instead of running a live
  `mars upgrade --diff` before asking.
  - When the record is missing, stale (older than an hour), or for an older `mars.lock`, the launch
    starts the background refresh and does not ask about upgrades on that launch; pinned changes
    still follow the warm-session rule.
  - When the record is fresh and lists newer versions not declined within 24 hours, Meridian asks
    as before (`[Y/n]` or `[Y/s/n]`) and runs `meridian mars upgrade` (which contacts remotes) only
    when you agree.
  - `meridian mars upgrade` and `meridian mars outdated` run by hand still check remotes live.
- **What to do.** Nothing is required. To check for or apply newer releases immediately without
  waiting for the background refresh, run `meridian mars outdated` or `meridian mars upgrade`.
- **Going back.** Downgrading to 0.46.0 or 0.46.1 restores live `mars upgrade --diff` checks at
  launch; no config or state changes are needed.

See [Keep packages up to date](getting-started.md#keep-packages-up-to-date) and
[Package updates at launch](reference/configuration.md#package-updates-at-launch).

## 0.46.0

### Launching a session asks before changing packages when something is at stake

- **What changed.** `primary.auto_update` now defaults to `"sync"` instead of `"upgrade"`, and a
  launch by hand asks before changing packages only when something is at stake (explicit commands
  like `meridian mars sync`, `meridian mars upgrade`, `meridian init`, and upgrading Meridian still
  run without asking).
  - Rewriting skill or agent files invalidates the prompt cache of already-open Antigravity
    sessions (forcing each to re-send its whole conversation once) and affects OpenCode on some
    agent changes; Claude Code and Pi keep their cache. Using the same warm/cold estimate
    `meridian live` shows (treating unreadable estimates as warm), `sync` asks `[Y/n]` (15-second
    timeout) whenever any other live session in the same project is estimated warm, whatever its
    app, and says which apps lose their cache and which keep it. When no other session is open, or
    every open session is estimated cold, `sync` installs pinned changes without asking.
  - In `sync` mode, a launch does not offer to upgrade to newer versions; once an hourly background
    check has finished (so launch speed is unaffected), it reports newer versions and points to
    `meridian mars upgrade`. Until the first check finishes, that line is omitted.
  - In `upgrade` mode, declining (`n` or 15-second timeout) no longer runs `meridian mars sync`.
    When both pinned changes and newer versions are waiting, the prompt offers `[Y/s/n]` (`Enter`
    upgrades and syncs, `s` installs only pinned changes, `n` or timeout changes nothing). A
    declined version (`n`, `s`, or timeout) is remembered for 24 hours so later launches don't ask
    about that same version again; a newer release asks right away, and any upgrade that changes
    `mars.lock` clears it.
- **What to do.**
  - Run `meridian mars upgrade` when you want newer package releases.
  - To opt a project back into upgrade checks at launch, run
    `meridian config set primary.auto_update upgrade`. To skip launch-time checks and syncs
    entirely, run `meridian config set primary.auto_update off`. To set either for all projects,
    put `auto_update = "upgrade"` (or `"off"`) under `[primary]` in `~/.meridian/config.toml`.
  - Even with `off`, any launch except `--dry-run`, including spawns, still runs
    `meridian mars sync` once without asking on a fresh clone, after a Meridian upgrade, or after a
    change to `spawn.builtin_agents` (when `.mars/machine.lock` is missing or its host row
    disagrees).
- **If you already set `primary.auto_update` explicitly.** Your configured mode stays as set, with
  the updated prompt rules above: `sync` now asks when another warm session is open in the same
  project, and `upgrade` adds the `s` answer, leaves files untouched on `n` or timeout, and
  remembers declined versions for 24 hours.
- **Going back.** Builds from 0.43.12 through 0.45.x accept `"sync"`, `"upgrade"`, and `"off"` and
  default to `"upgrade"` when unset, so downgrading restores the previous `0.45.x` behavior for
  that mode without a config change.

See [Keep packages up to date](getting-started.md#keep-packages-up-to-date).

### Mars 0.57: `mars.lock` can be the same on every machine

Meridian requires `mars-agents==0.57.0`, installed automatically with Meridian.

- **What changed.** `mars.lock` used to record each package's version and also the files the last
  machine to sync had installed, so teammates kept changing it and got merge conflicts. A project
  can now switch to a `mars.lock` that holds only versions. The switch also makes the hook and MCP
  server entries Mars writes for Codex, OpenCode and Pi, and in `.mcp.json`, the same on every
  machine (not on Windows), so a team can commit them.
- **Who is affected.** A project that has a `mars.toml` stays as it is until someone writes
  `min_mars_version = "0.57.0"` in it. A project that `meridian init` creates a `mars.toml` for
  starts switched.
- **This breaks older versions.** In a switched project, everyone who shares it needs Meridian
  0.46.0 or newer, and Mars 0.57.0 or newer if they run `mars` on its own. An older Meridian can't
  sync the project or start a session in it, and changes nothing. The error is one of these, and the
  fix for each is to update Meridian:
  - `this project requires mars >=0.57.0`, on a launch without an agent name.
  - `mars.lock is lock version 4, written by a newer Mars`, on `meridian mars sync`.
  - ``agent `<name>` not found``, on a launch or spawn that names an agent the project has.
- **To switch a project.**
  1. Everyone updates to Meridian 0.46.0.
  2. Everyone runs `meridian mars sync` once in the project, before pulling the switch. It is needed
     only by people whose last sync was with a Mars older than 0.56.12, and does no harm otherwise.
  3. One person sets the line in `mars.toml`, runs `meridian mars sync`, and commits `mars.toml` and
     `mars.lock`:

     ```toml
     [settings]
     min_mars_version = "0.57.0"
     ```
  4. If the project has Codex hooks, each person opens Codex once and runs `/hooks` to review and
     trust them. Their commands changed, and Codex skips them until then.
- **Going back.** An older Meridian works in every project that hasn't switched. In a switched one,
  put the old `min_mars_version` back (or take the line out if there was none), delete `mars.lock`,
  and run `meridian mars sync`; every package version is then picked again.

See [Share a project with your team](getting-started.md#share-a-project-with-your-team).

## 0.45.1

### A refused message names who continued the work

- **What changed.** `meridian message` to a session that ended, or is idle with its prompt cache expired, names the
  sessions that continued its work, with a ready command for each running one. `--json` adds
  `error.successors`. Nothing is sent to them for you.
- **What to do.** Nothing. The history index rebuilds itself once per project, on the first command
  that reads it (about 10 seconds for 2,400 spawns).
- **Older sessions.** For sessions started before this version, three links are missing because they
  weren't recorded: spawns started with `--from`, sources after the first when a session was given
  several `--from`, and the new chat after a `/clear` once that session has ended.
- **If you use `error.command`.** When exactly one running session continued the work, it now
  messages that session, as it already did after a `/clear`. The `spawn --from` command it used to
  hold is in `error.alternative_command`.
- **Going back.** Older versions read the new session records and use their own index. They ignore
  the added links.

See [Another session continued the work](messaging.md#another-session-continued-the-work).

## 0.45.0

### A package can choose the agent plain `meridian` starts

- **What changed.** A Mars package can name the agent people should start in. When you haven't set
  one, plain `meridian` now looks it up in your packages at every launch and starts it. Before,
  `meridian init --add` copied the name into `meridian.toml` once, so a clone or a later package
  release could start the wrong agent, or none.
- **What to do.**
  - To start with no agent, as before: `meridian config set primary.agent ""`. Upgrade everyone on
    the project before you commit that line, because Meridian 0.44 stops with an error on it.
  - If `meridian init --add` wrote an agent into your `meridian.toml`, that line still wins. To
    follow the package from now on: `meridian config reset primary.agent`.
  - If you add a package that needs Meridian 0.45, everyone on the project upgrades first. A package
    that names its agent in the new way asks for it with `requires-mars = ">=0.56.2"`, and Meridian
    0.44 then stops every sync in the project with an error.
  - A script that reads `meridian init --json` should move to the new `default_agent` object: `agent`
    is the default your settings or packages name, installed or not, with its `source`, `package` and
    `file`, and `overridden` is the package's agent when a setting of yours beats it. `primary_agent` still has 0.44's fields and
    goes away in 0.46. Nothing is copied any more, so its `action` is `set` when `meridian` starts the
    added package's agent because the package says so. Both are there only with `--add` or `--link`.
- **Nothing to do** if you set `primary.agent` yourself, or none of your packages names an agent.
  `meridian config get primary.agent` shows which agent you get and where it comes from.

See [make an agent the default](agents.md#make-an-agent-the-default-for-meridian).

### `MERIDIAN_AGENT` no longer changes the agent of a fork

- **What changed.** `MERIDIAN_AGENT` is now a setting everywhere, like `primary.agent`. `--fork` keeps
  the source session's agent, or none, whatever the variable says; before, the variable replaced it.
  `--from` and `--fork-fresh` use the variable's value today, not the one the source started with,
  unless the source was started with `-a`. A variable that names an agent that isn't installed
  still stops the launch.
- **What to do.** To fork a session into another agent, name it: `meridian --fork-fresh c12 -a NAME`.
- **Nothing to do** if you don't set `MERIDIAN_AGENT`.

See [make an agent the default](agents.md#make-an-agent-the-default-for-meridian).

### `--link` checks the names you give it

- **What changed.** `meridian init --link claude,codex` links several harnesses at once. A name Mars
  doesn't know is refused, and nothing is written. Before, `--link cluade` made a `.cluade/` folder,
  and `--link claude,codex` made one folder with that whole name. `meridian mars link`
  checks names the same way. `meridian mars unlink` doesn't refuse any: it removes the names the
  project links and says which ones it doesn't.
- **With `--add`,** the harnesses are linked before the package is installed. If the package can't be
  added, they stay linked: correct the package and run the same command again.
- **What to do.**
  - To link a folder of your own, write its dot: `--link .mytool`. Folders a project already links
    keep working under either spelling.
  - To set up a folder that doesn't exist yet, put it before the flag, or write `./`:
    `meridian init newrepo --link claude`. A name right after a `--link` is always a harness, so
    `--link claude --link newrepo` is refused.
  - If you ran `--link claude,codex` on an older version, `targets` in `mars.toml` holds
    `".claude,codex"` and there is a folder with that name. Before you upgrade, run
    `meridian mars unlink .claude,codex`. After you upgrade that command means two harnesses and
    can't reach the folder, so delete `".claude,codex"` from `targets` by hand, then run
    `meridian init --link claude,codex`. It links both harnesses and removes what Mars put in the old
    folder. Files of your own keep the folder there; an empty one you can delete.
- **Nothing to do** if you link `claude`, `codex`, `opencode`, `pi`, `agy`, `grok` or `agents`, with
  or without the dot.

See [get started](getting-started.md#for-one-project).

## 0.44.0

### Mars 0.55: one name installs one item

Meridian requires `mars-agents==0.55.0`, installed automatically with Meridian. This brings Mars 0.54
and 0.55 together; an older `mars` on `PATH` than 0.54.0 is refused with an upgrade error.

- **What changed.**
  - **Two packages with the same agent or skill.** Mars installs one under its plain name and warns
    about the other. Before, it installed both as `<name>__<package>`. Yours in `.mars-src/` wins, then
    a package in your `mars.toml` over one only another package needs, then the one listed first.
  - **An agent's name is its filename.** `reviewer.md` is `reviewer` for `meridian spawn -a` and in
    every harness, whatever its `name:` says.
  - **A package can rename what it depends on.** A `rename` in a package's own `mars.toml` now takes
    effect in your project; Mars used to ignore it. Your project's own `rename` wins.
  - **Two old settings stop working.** `settings.agent_emission` and
    `[settings.meridian.agent_copy]` are no longer read; `[settings.native_agents]` replaces them.
- **What to do.**
  1. Replace names like `reviewer__base` with the plain name, and an agent's `name:` with its
     filename, wherever you name an agent or skill: `mars.toml`, `mars.local.toml`,
     `~/.mars/config.toml`, `meridian.toml`, `~/.meridian/config.toml` and your agents. Settings
     under a name that no longer exists stop applying.
  2. Run `meridian mars sync` once per project and read its warnings: they name each copy left out,
     and give the line to write for an old setting. The copies left out are named only once; if you
     launch Meridian first, that launch shows them. Commit `mars.lock`. A `mars sync --frozen` in CI
     can fail until you do.
  3. To keep both of two same-named items, `rename` one:

     ```toml
     # mars.toml
     [dependencies.base.rename]
     "skills/planning" = "skills/base-planning"
     ```
  4. Update Meridian for everyone who shares the project. Older versions write a different `mars.lock`
     and name some agent files differently, so the files change back and forth.
- **Sessions from before the upgrade** resume as usual with `--continue`, except in two cases, where
  Meridian no longer finds the agent. Start a new session with the current name instead:
  - The agent existed only as `<name>__<package>`: its own tool and spawn limits no longer apply.
  - An `agy` conversation started with `custom_agent = false`, with an agent whose `name:` differs
    from its filename: Meridian can't give it the agent's instructions again, and it can't start other agents.

  `--fork` of a session whose agent name changed stops and gives the command to use.
- **Nothing to do** if no two of your packages share a name, each agent's `name:` matches its filename,
  and neither you nor your packages use `rename` or the old settings.
- **Why.** Generated names broke every agent that asked for the plain one. One winner, with a
  warning, keeps those references working.

See [when two packages ship the same name](https://github.com/haowjy/mars-agents/blob/main/docs/packages.md#when-two-packages-ship-the-same-name).

## 0.43.20

### Failed spawns can name an account limit

- **What changed.** A launch that failed on a recognized limit gets a separate
  `usage-limit.json` file. Meridian reads it when showing or sending the failure.
- **What to do.** Nothing. There is no migration, and failures recorded before
  the upgrade keep their original output. Older releases ignore the new file
  and still show the failed spawn if you roll back.

See [Out of quota or credit](troubleshooting.md#out-of-quota-or-credit).

## 0.43.17

### A message wakes a finished spawn

- **What changed.** `meridian message` to a spawn that finished while its prompt cache is still
  warm now starts it again in the background with your text, as `spawn --continue` does. Before,
  it failed with `not_running` and printed that command. Cancelled spawns and ended primary
  sessions are never started automatically.
- **What to do.** Nothing, unless you want the old behavior everywhere:

  ```toml
  # ~/.meridian/config.toml
  [idle]
  wake = "never"
  ```

- **Scripts.** The success object has `"woken": true` and a `wait_command`. A script that treated
  `not_running` as "finished" should check `woken` too.
- **`--wake`** now also wakes a finished or cancelled spawn, whatever the age of its cache.
- **Ownership stays put.** The woken spawn keeps its parent. If you aren't the parent, you can finish
  without cancelling it, and you get the answer by running the printed `meridian spawn wait`.
  `spawn --continue` still makes the session that runs it the parent.

See [Choose when a message wakes a session](messaging.md#choose-when-a-message-wakes-a-session).

### `[harness.claude.idle] ttl_seconds` no longer overrides the transcript

- **What changed.** When a Claude transcript records how long its cache lasts, or Meridian set the
  lifetime at launch, that is used and `ttl_seconds` is not. The same holds for the long retention
  Meridian sets on interactive Pi sessions using `anthropic`.
- **What to do.** Remove the key if you set it to correct a wrong lifetime. To get an earlier
  warning, raise `warn_minutes` instead.

See [How long a cache is assumed to last](notifications.md#how-long-a-cache-is-assumed-to-last).

### Antigravity's prompt cache is assumed to last 10 minutes, not 60

- **What changed.** Meridian counts a Gemini conversation in `agy` as warm for 10 minutes after its
  last turn (was 60), and one on an unknown model for 5 (was 30). A message to it after that is held
  as cold. `agy` now defaults `warn_minutes` to `3` (instead of the global `10`), so the cache
  warning, state reminder and keepwarm still run out of the box (7 minutes into a Gemini window,
  2 minutes into a 5-minute one).
- **What to do.** Nothing, unless you set `[idle] warn_minutes` globally to `10` or higher, which
  still overrides `agy`'s default. To keep warnings on `agy` alongside a higher global setting:

  ```toml
  # ~/.meridian/config.toml
  [harness.agy.idle]
  warn_minutes = 3
  ```

  If you set `ttl_seconds` for `agy`, your value still applies.

See [How long a cache is assumed to last](notifications.md#how-long-a-cache-is-assumed-to-last).

## 0.43.9

### Artifact serves started before the upgrade

- **What changed.** `meridian artifact serve` now stops by itself when its `--ttl` passes. A serve
  started by 0.43.8 or older has no such deadline: it keeps serving its folder, publicly if you used
  `--funnel`, until something removes it.
- **What to do.** With Tailscale running, run `meridian artifact gc` once after upgrading. It stops
  the serves that are already past their lifetime. If `meridian artifact list` still shows one from
  before the upgrade, run `gc` again after its TTL passes, or end it now with
  `meridian artifact stop <slug>`.
- **If `gc` prints "Failed to remove",** Tailscale couldn't be reached and those folders are still
  being served. Start Tailscale and run it again.

See [Show someone a page or a folder in a browser](work.md#show-someone-a-page-or-a-folder-in-a-browser).

## 0.43.0

### `explorer` and `web-researcher` come from packages

- **What changed.** Meridian no longer ships `explorer` or `web-researcher`. `session-miner` is the
  one built-in subagent left.
- **What to do.** Run `meridian mars upgrade`: [meridian-base](https://github.com/haowjy/meridian-base)
  0.34 ships both. In a project where nothing installs them, `meridian spawn -a explorer` fails with
  "agent `explorer` not found": run `meridian mars add haowjy/meridian-base`, write your own in
  `.mars-src/agents/`, or omit `-a` for a general spawn.
- **If `web-researcher` is still missing,** another package you installed accepts only an older
  meridian-base, as creative-writing-skills 0.14.0 does (`mars.lock` shows the version you got).
  Run `meridian mars upgrade` again once that package has a release that accepts 0.34.
- **Why.** Built-in agents outrank packages, so each one hides every package's agent of that name.
  The short built-in prompts for these two hid the packages' fuller ones. `session-miner` stays for
  installs with no packages.

The built-in `session-miner` now has the same prompt and permissions as meridian-base's: its shell is
allowed, apart from commands that move a git checkout, and it never stops to ask for approval.

See [Built-in agents](reference/configuration.md#built-in-agents).

### Mars 0.51.0: skills only some agents get

Meridian requires `mars-agents==0.51.0`, installed automatically with Meridian.

- **What changed.** A skill with `model-invocable: false` can be loaded by the agents that list it.
  Before, the harness hid it from them too: Claude Code dropped it from an agent's `skills` without
  saying so. Codex ignored the setting; it now hides such a skill when no agent there needs it.
- **What to do.** Run `meridian mars sync` once per project. It rewrites the affected copies in
  `.claude/`, `.codex/` and the rest, and their checksums in `mars.lock`; commit that file. Update
  Meridian for everyone who shares the project: an older one rewrites those copies its own way, and
  the lock changes back and forth.
- **New warning.** Sync says when a project's agent uses a skill that only your own `~/.mars`
  supplies, because it is missing for everyone else. Add the skill to the project to clear it. See
  [Skills only you have](https://github.com/haowjy/mars-agents/blob/main/docs/cli/user-level.md#skills-only-you-have).
- **Package authors.** A package whose agents list a `model-invocable: false` skill sets
  `requires-mars = ">=0.51.0"`. See
  [`model-invocable`](https://github.com/haowjy/mars-agents/blob/main/docs/config/skill-compilation.md#model-invocable).

## 0.42.0

### Mars 0.50.0: `[settings.native_agents]`, unified layer order, and first-launch sync

Meridian requires `mars-agents==0.50.0` (installed automatically with Meridian; an older `mars` on
`PATH` is refused with an upgrade error).

- **What changed.**
  - **`[settings.native_agents]` replaces `agent_emission` and `[settings.meridian.agent_copy]`:**
    `meridian init --link .claude` now writes `[settings.native_agents]` with
    `harnesses = ["claude"]` instead of `[settings.meridian.agent_copy]`. If `mars.toml` already
    has `[settings.meridian.agent_copy]`, re-running `meridian init --link .claude` rewrites it
    into `[settings.native_agents]`, preserving its `harnesses` list and dropping the emptied old
    table. Mars 0.50 still accepts the old keys with a deprecation warning (removed in Mars 0.53).
  - **First launch re-syncs stale host records:** Mars 0.50 launch lookups read the winner the last
    `mars sync` recorded (reading host winners from Meridian's bundle in place). On the first real
    launch in a project whose `.mars/machine.lock` is missing or has a stale
    `[dependencies._provided-meridian]` row (for example after upgrading from Mars 0.49 or changing
    `spawn.builtin_agents`), Meridian runs `meridian mars sync` once before launching so built-in
    agents and targets match. Subsequent launches do not re-sync.
  - **One layer order for every kind:** when two layers ship an item of the same name, the first
    of these wins: the project's own items (`.mars-src/`), your user level's own items
    (`~/.mars/.mars-src/`), Meridian's built-ins, project packages, user-level packages. Skills,
    hooks and MCP servers used to put packages ahead of Meridian's built-ins. `*__meridian` item
    names are reserved for Meridian.
  - **`.mars/.gitignore` is written by Mars:** Mars writes `.mars/.gitignore` (`*`) automatically
    when opening a project store.
- **What to do.**
  - Upgrade Meridian normally; no manual sync is required before your next launch (the first launch
    syncs automatically).
  - Replace `[settings.meridian.agent_copy]` and `settings.agent_emission` in `mars.toml` or
    `~/.mars/config.toml` with `[settings.native_agents]`; the warning `meridian mars sync` prints
    for each old key gives its exact replacement. In a project that links `.claude`, re-running
    `meridian init --link .claude` migrates `[settings.meridian.agent_copy]` for you.
- **Why.** Mars 0.50 removes duplicate layer-ranking at launch and consolidates native agent copy
  controls into one setting.

See [Native agent copies](reference/configuration.md#native-agent-copies).

## 0.41.0

### Built-in agents outrank package and user-level agents (Mars 0.49.0)

Meridian requires `mars-agents==0.49.0`. No action is needed unless you want a package's or your
own `~/.mars` copy of `explorer`, `session-miner`, or `web-researcher` to win over Meridian's
built-in copy.

- **What changed.**
  - **Built-in agents win over packages and `~/.mars`:** Meridian's built-in `explorer`,
    `session-miner`, `web-researcher`, and `inbox-router` now outrank installed package agents
    (such as `meridian-base`'s `explorer`, `session-miner`, and `web-researcher`) and user-level
    (`~/.mars`) agents of the same name, both in spawn lookup and in what `meridian mars sync`
    writes to targets. The precedence order for agents is now: the project's own
    `.mars-src/agents/`, then Meridian's built-ins, then project packages, then `~/.mars`. Skills,
    hooks, and MCP servers keep packages first.
  - **Model-less built-in runs by default:** a project whose packages ship `explorer`,
    `session-miner`, or `web-researcher` now runs Meridian's model-less built-in instead (using
    the model your config gives it, or the harness default), unless `spawn.builtin_agents = false`.
  - **Native agent copies get the built-ins too:** where `meridian mars sync` writes native
    agent files (`.agy/agents/`, and `.claude/agents/` and the like when
    `[settings.meridian.agent_copy]` or `agent_emission = "always"` asks for copies), it now
    writes Meridian's built-ins there, not only to `.agy/agents/`, so Claude's own agent tool runs
    the copy `meridian spawn` runs. `mars.lock` stays identical with and without Meridian.
  - **User-level and committed files:** a user-level (`~/.mars`) agent with one of those names
    loses to the built-in. A project that committed `.claude/agents/<name>.md` keeps its file and
    `meridian mars sync` warns about it, but `meridian spawn` never reads target folders: it runs
    the package's copy, else the built-in, so Claude's agent tool and Meridian run different
    agents under that name.
- **What to do.**
  - To bring back a package's or your own `~/.mars` copy of `explorer`, `session-miner`, or
    `web-researcher` everywhere, run `meridian config set spawn.builtin_agents false` (or set
    `[spawn] builtin_agents = false` in `meridian.toml` or `~/.meridian/config.toml` and run
    `meridian mars sync`).
  - If you committed `.claude/agents/<name>.md` for one of those names, run
    `meridian mars adopt .claude/agents/<name>.md` to move it into `.mars-src/agents/`, so
    `meridian spawn` and Claude's agent tool both run it.
- **Why.** Meridian's built-in agents match the commands and flags of the installed Meridian
  version, whereas a package copy could go stale and previously shadowed the built-in. Writing the
  built-ins to every native agent folder keeps what Claude's own subagent tool reads aligned with what
  `meridian spawn` launches.

See [Built-in agents](reference/configuration.md#built-in-agents).

### Deprecated `session log` flags and JSON fields removed

No action is needed unless a script or saved note passes `--tail`, `--segment`, or `--full`
to `meridian session log`, or reads `entries[].messages` or the null segment fields from
`session log --format json`.

- **What changed.**
  - **Deprecated flags removed:** `--tail`, `--segment`, and `--full` (deprecated in 0.40.0)
    are removed from `meridian session log` and now fail as unknown flags:
    - Replace `--tail N` (or bare `--tail`) with `--limit N` (or omit for the default page).
    - Replace `--segment S` with `--from A --before B` (the header's `Compactions:` line lists
      the turn numbers where segments start).
    - Replace `--full` with `meridian session export REF` for the whole transcript, or
      `--no-truncate` with a range.
  - **JSON fields removed:** `session log --format json` removes `entries[].messages`
    (`SessionLogEntryMessage`) and the null segment fields on the output (`segment_index`,
    `segment_entries`, `segment_label`, `previous_segment_command`, `next_segment_command`).
    Read `entries[].items` and `compactions` instead.
- **What to do.** Update any remaining scripts or saved commands to use `--limit`, `--from` /
  `--before`, `meridian session export`, and `entries[].items`.
- **Why.** These flags and fields were kept for one minor release after 0.40.0 switched
  `session log` to turn-based paging and `entries[].items`.

See [Read a transcript](spawning.md#read-a-transcript).

### Deprecated surfaces removed in 0.41

These removals complete deprecations whose one-minor warning window has passed:

- **Command hooks outside `~/.meridian/config.toml` are now config errors.**
  - **What was removed:** the warning window from 0.29.14 that ignored `[[hooks]]` rows
    containing `command` in project `meridian.toml`, `meridian.local.toml`, or a file selected
    by `--config` or `MERIDIAN_CONFIG`.
  - **What to use:** move wanted `command` rows into `~/.meridian/config.toml` (under
    `MERIDIAN_HOME` if set) and delete them from project, local, and override config files.
  - **What you see if you still use the old form:** `meridian hooks list`, `meridian hooks check`,
    and `meridian hooks run` exit 1 with
    `hook '<name>': Invalid hook config '<source>': command hooks load only from user config; move this row to '<path>'.`
    Spawns and sessions still start: runtime dispatch skips those rows, runs the valid ones, and
    prints the same message as a warning on stderr. See [Hooks](hooks.md).
- **`meridian spawn rearm` requires `--reason` or `--reason-file`.**
  - **What was removed:** bare `meridian spawn rearm` without a reason (deprecated in 0.20.0).
  - **What to use:** pass `--reason "..."` or `--reason-file PATH` (or `-` for stdin).
  - **What you see if you still use the old form:** `meridian spawn rearm` exits 1 with
    `error: reason required: pass --reason "..." or --reason-file PATH`.
    See [Delegating work](spawning.md).
- **`tmux_target` and `tmux_session` removed from output and new session records.**
  - **What was removed:** writing `tmux_target` into new `sessions.jsonl` records, emitting
    `tmux_target` on `meridian session browse --json` rows, and emitting `tmux_session` on
    notification labels (all deprecated in 0.35.1). Pre-0.35.1 session records carrying only
    `tmux_target` remain readable as tmux terminals.
  - **What to use:** read `mux_terminal` (`kind`, `id`, `socket`, `name`) on `session browse --json`,
    and read `terminal_kind` and `terminal_name` on notification labels.
  - **What you see if you still use the old form:** `tmux_target` is absent from `session browse --json`
    and new `sessions.jsonl` start events, and `tmux_session` is absent from notification
    `label` payloads. See [Notifications](notifications.md) and [Delegating work](spawning.md).
- **`tool_rules_set_aside` removed from `meridian spawn --dry-run --format json`.**
  - **What was removed:** the always-empty `tool_rules_set_aside` JSON field on spawn action
    output (deprecated in 0.21.0; already removed from primary-launch output in 0.31.0).
  - **What to use:** read `permission_report` for resolved tool rules.
  - **What you see if you still use the old form:** `tool_rules_set_aside` is absent from
    `meridian spawn --dry-run --format json` output.
- **agy legacy launcher and turn-queue compatibility shims removed.**
  - **What was removed:** reading `_MERIDIAN_AGY_CONTINUE` / `continue_spawn_id` in the agy
    plugin (superseded by `_MERIDIAN_AGY_ADOPT` in 0.37.3) and skipping legacy `quiet_process`
    entries in the agy turn queue (quiet end-notices were removed in 0.39.7).
  - **What to use:** run `meridian agy --continue` from a current Meridian build.
  - **What you see if you still use the old form:** an older `meridian agy --continue` launcher
    relying on `_MERIDIAN_AGY_CONTINUE` can no longer move a spawn row through the plugin, and
    any pre-0.39.7 `quiet_process` entry left in an agy turn queue is no longer skipped.

**Why.** Meridian keeps a deprecated flag, config key, hook name or JSON field working for one
minor release after it warns. Each of these warned in 0.39 or earlier, so 0.41.0 removes the
compatibility code instead of carrying it further.

## 0.40.0

### `session log` reads by turns, adds `--expand`, and changes `--tools`

No action is needed unless a script or saved note relies on entry numbers from 0.39, parses
`session log --format json` expecting per-step `entries`, passes bare `--tools` expecting
inline messages and tool output, or passes `--tail`, `--segment`, `--full` or `--raw` without
`--expand`.

- **What changed.**
  - **Turn numbering:** `meridian session log` now numbers **turns** instead of agent steps:
    each user prompt, each idle injected message, each setup/compaction summary, and all of the
    assistant's work until the next input is one turn. Old `--around N` numbers in notes and
    briefs refer to the old step numbering and will open a different place.
  - **Whole last messages, header navigation:** each turn (including compaction summaries)
    prints its last text message whole with a one-line count of hidden items and its
    `--expand N` command. Pages stay within the 8 KB budget (default 8 turns for every mode,
    including `--around`) by selecting fewer turns rather than cutting text, navigation
    (`Earlier:`, `Later:`) moves to the header, and out-of-range numbers clamp to the nearest
    turn or item with a note. The header lists compaction turns as `Compactions: [54] · [102]`.
  - **`--expand N` and `--expand N.K`:** `--expand N` pages through turn N's numbered items
    (`N.K`) within 8 KB; `--expand N.K` prints one item in full (whole tool input and output).
    `--raw` now works only with `--expand N` or `--expand N.K`.
  - **`--tools` pages by item (`N.K`):** `--tools` now lists only tool calls (across the whole
    session by default, or the given range), paged by item within 8 KB, one line each
    (`N.K verb target`), with no messages. It accepts either a turn (`N`) or an item (`N.K`)
    on `--from`, `--before`, and `--around`. Use `--expand N` to read messages, tool calls and
    mid-turn injected messages together.
  - **Narrowed flags (deprecated until 0.41):** `--limit N` is now the only page-size flag
    (alone, the newest N; with `--from`, `--before` or `--around`, the page size). `--tail`,
    `--segment` and `--full` are hidden from `-h` and still work until 0.41, each printing a
    warning on stderr that names its replacement:
    - `--tail N` reads as `--limit N`; bare `--tail` as `--limit 8`.
    - `--segment S` (a number, `current` or `previous`) reads as `--from <start of S> --before
      <start of S+1>`, with `--tail N` as `--before <start of S+1> --limit N`, and with `--limit
      N` as `--from <start of S> --limit N`. With `--from`, `--before` or `--around` it is
      ignored. `Earlier:` and `Later:` no longer stay inside the segment, and the `Previous
      segment` / `Next segment` commands are gone.
    - `--full` reads as `--no-truncate` from the first turn to the last. It prints each turn's
      last message, not every item of every turn; for the whole transcript use `meridian
      session export`.
    - `--raw` without `--expand` (the raw item stream across turns) is removed and fails with a
      message: use `--expand N --raw` for one turn's items, or `--tools` for tool calls.
  - **Deprecated flags removed:** `--last` / `-n` (use `--limit`), `--context` (use `--around N
    --limit M`), and `session log --global` (drop it) — all deprecated in 0.34 — are removed.
  - **JSON output:** `session log --format json` keeps `entries` (now one per turn, with
    `index` as the turn number) and adds `entries[].items` (`{number, role, content,
    tool_call, tool_input, tool_result}`). `tool_call` keeps its 2-element `[name, body]`
    shape; `tool_input` is populated only under `--expand N.K`. Each budgeted view's JSON
    carries only what its text page exposes (default and `--user` carry only the visible
    summary items); `entries[].messages` and the removed segment fields (`segment_index`,
    `segment_entries`, `segment_label`, `previous_segment_command`, `next_segment_command`, now
    `null`) stay, deprecated, until 0.41.
    `session search --format json` keeps `entry_ordinal` as the turn number and adds `item`
    (`"N.K"` for an item hit, `null` for a turn hit); its `Open:` command uses `--around N`
    or `--expand N.K`.
  - **Search index:** the native search index bumps to schema v3 (`native-search-v3.sqlite3`).
    The old file stays for older builds and is cleaned up by `meridian doctor` (and primary
    launches) once no build has used it for a week.
- **What to do.** Use `--expand N` / `--expand N.K` instead of `--tools --no-truncate` to
  inspect a turn's tool traffic and mid-turn injected messages. Update scripts that read
  `session log --format json` to read `entries[].items` before 0.41 removes `entries[].messages`
  and the segment fields. Before 0.41, replace `--tail N` with `--limit N`; replace
  `--segment S` with the `--from A --before B` its warning prints (the header's `Compactions:`
  line gives the turn numbers); replace `--full` with `meridian session export REF`; and replace
  `--raw` without `--expand` with `--expand N --raw`.
- **Why.** One agent reply previously spanned dozens of step entries and hid tool-only steps
  as gaps, while per-entry previews cut answers mid-sentence. Numbering turns lets a reader
  understand what happened from one default page and drill into a specific turn or tool call
  on demand.

See [Read a transcript](spawning.md#read-a-transcript).

## 0.39.0

### `--from` inheritance follows the project, and `-a ""` carries

No action is needed unless a script relies on `--from` carrying the source's `--skills`, on
cross-project `--from` carrying the other project's agent or model, or on `--from`/`--fork` of a
profile-less session picking up your configured default agent.

- **What changed.**
  - **`--from` no longer carries `--skills`:** `meridian --from REF` and
    `meridian spawn --from REF` load the new session's agent profile skills plus any `--skills`
    passed now, instead of carrying the source's `--skills`. `--fork` and `--fork-fresh` with the
    same agent still keep the source's resolved skills; `--fork-fresh -a OTHER` uses the new
    agent's skills only.
  - **Project-based `--from` inheritance:** `--from` now carries launch settings (the agent,
    and the model, harness, effort, approval and sandbox it chose) whenever the source belongs to the same
    project — locally or on a saved remote machine (`--from <machine>/<id>`) with the same
    committed project ID — and carries only the prompt reference when the source is in a
    different project (locally or remotely). Previously, local cross-project `--from` still
    inherited launch settings while remote `--from` carried none.
  - **`-a ""` carries:** a session started with `-a ""` (no agent profile) now keeps that
    choice on `--from`, `--fork` and `--fork-fresh` instead of picking up `[primary] agent` or
    another configured default agent. Passing `-a <name>` still overrides it.
- **What to do.** Pass `--skills` explicitly on `--from` when you want the same ad-hoc skills as
  the source, pass `-a`, `-m` or other launch flags explicitly when starting from another
  project's session, or pass `-a <name>` when branching from a `-a ""` session and you want an
  agent profile.
- **Why.** `--from` starts a new task, and skills chosen for the old task don't belong to it; a
  fork continues the same conversation, which was built with those skills loaded. Inheritance also depends on whether two
  sessions are in the same project, not which machine ran them, and an explicit `-a ""` is a
  launch choice like any other agent selection.

See [Pick up earlier work](spawning.md#pick-up-earlier-work).

## 0.38.0

### `--from` and forks inherit the source's launch settings

No action is needed unless a script or habit relies on `--from`, `--fork` or `--fork-fresh`
starting with your configured defaults instead of the source's choices.

- **What changed.** `meridian --from REF`, `meridian spawn --from REF`, `--fork` and
  `--fork-fresh` now default each setting you leave unset to what the source session chose
  explicitly: its agent, its explicit model, its requested `--skills`, and its explicit effort,
  approval and sandbox. Settings the source took from a profile or config default are resolved
  fresh. Before, `--from` carried only references to the source, and the new session took your
  config defaults.
- **What to do.** Pass the setting you want (`-a`, `-m`, `--effort`, `--approval`, `--sandbox`,
  `--skills`): a typed flag always wins. With `-a` naming a different agent, that agent's
  profile wins over the inherited values for every field it sets. `-a ""` launches with no
  agent profile.
- **Why.** A session started from earlier work usually continues it, so it should keep running
  the way its source ran. The launch prints `Inherited from <ref>:` with what it carried over.

See [Pick up earlier work](spawning.md#pick-up-earlier-work).

## 0.37.0

### Legacy `/tmp` control-socket compatibility removed

No action is needed when upgrading from 0.36.x: 0.36 and 0.37 both use `~/.meridian/s/` and
message each other in both directions. If you still have running sessions started by 0.35 or
older, relaunch them after upgrading.

- **What changed.** The one-minor compatibility layer added in 0.36.0 is gone: runners no longer
  create a symlink at `/tmp/meridian-<uid>/control-<32 hex>.sock`, senders no longer check that
  path, and sandboxes no longer project `/tmp/meridian-<uid>/` unless `MERIDIAN_HOME` is long
  enough to trigger the 96-byte path-length fallback.
- **Sessions from 0.35 or older.** `meridian message` from 0.37 cannot reach a session started by
  0.35 or older (it fails with `no_route` because no socket exists under `~/.meridian/s/`, and
  `meridian live` shows it with `, no route`), and a 0.35 build cannot message a session started
  by 0.37. Exit any interactive 0.35 harness or cancel a 0.35 spawn (`meridian spawn cancel <id>`),
  then relaunch it with `--continue`, which keeps its ID and binds under `~/.meridian/s/`.

Rollback to 0.36 works for live messaging when no v5 spawn state exists; see the state changes
below before rolling back. Rollback to 0.35 does not preserve live messaging for sessions started
on 0.37. See [Messaging](messaging.md).

### Built-in session archiving and native transcript snapshots removed

No action is needed unless your configuration enables `[history.archive]` or your workflows invoke
`meridian session archive`, `session import`, or `session restore`.

- **What changed.** Meridian no longer captures `native-transcript.jsonl` snapshots on primary
  exit or during `meridian doctor`, and removes the built-in ZIP retention commands
  (`meridian session archive`, `session import`, `session restore`), `session browse --status
  archived`, and the `[history.archive]` config keys (`MERIDIAN_HISTORY_ARCHIVE_*`).
  `meridian session export` is unchanged and continues to export live native transcripts to
  markdown or JSON.
- **Existing config and files.** Unknown `[history.archive]` sections in `meridian.toml` or
  `~/.meridian/config.toml` are ignored with a warning; remove them when convenient. Existing
  `native-transcript.jsonl` files, archive ZIPs, and `history-archives/` directories are left on
  disk and can be deleted once you no longer need them. Restored historical spawn rows
  (`record_mode = "historical"`) are no longer supported: they stay on disk, are skipped by
  normal spawn listings and history indexing, are reported as quarantined by `meridian doctor`,
  and are refused by continue/inspect commands. Delete those spawn directories once you no longer
  need them.
- **History index.** Removing archive tables and adding `state_stamp` tracking moves the SQLite
  history index to schema v18 (`history-v18-sessions-v1.sqlite3`). The first indexed command
  (such as `meridian spawn list` or `meridian session browse`) rebuilds it automatically (about
  6 seconds on a 2,500-spawn project); the old v16 file stays for older builds and is cleaned up
  by `meridian doctor` once no build has used that namespace for a week.

### Launch policy snapshots move to `policies/<sha256>.json` (state v5)

Run `meridian doctor` in each active project after upgrading if you want to shrink existing
`sessions.jsonl` and `spawns/*/state.json` files. New launches use the new layout automatically.

- **What changed.** Resolved `LaunchPolicySnapshot` payloads (agent profile, inline skills,
  execution policy) are now stored once by SHA-256 under `<runtime_root>/policies/<sha256>.json`.
  New spawn rows (`spawns/<id>/state.json`, bumped to state `v5`) and session events
  (`sessions.jsonl`) record only the 64-character `launch_policy_hash` instead of repeating ~22 KB
  of policy JSON on every turn.
- **One-time compaction.** `meridian doctor` extracts legacy inline `launch_policy_snapshot` blobs
  from stopped `sessions.jsonl` rows and terminal, uncontended `spawns/*/state.json` files into
  `policies/<sha256>.json` and rewrites those files to reference them by hash (reported as
  `inline_policy_snapshots` under `repaired`). Running spawns and open sessions are deferred until
  they finish so an older runner is never upgraded underneath itself. On a 2,500-spawn project
  (`137.5 MB` `sessions.jsonl`, `70.2 MB` `state.json`), compaction takes about 70 seconds once
  and shrinks `sessions.jsonl` to `27.6 MB`, `state.json` to `8.1 MB`, and the SQLite index from
  `353.8 MB` to `63.3 MB` (`20.1 MB` in `policies/`); subsequent `doctor` runs skip
  already-compacted files in under 100 ms.
- **Rollback.** Rollback to 0.36.x is **not** supported once 0.37.0 writes a spawn or `meridian
  doctor` compacts a project: 0.36.x refuses `state v5` rows with `SpawnStateNewer` (`written by a
  newer Meridian (state v5)`), and ignores `launch_policy_hash` in compacted `sessions.jsonl`
  rows. Native harness transcripts and spawn reports remain readable directly on disk.

## 0.36.0

### Control sockets move under `~/.meridian/s/`

No action is needed. Running sessions keep their message route across the upgrade, and sessions
started on 0.35 remain reachable from 0.36.

- **Socket location.** POSIX control sockets move from
  `/tmp/meridian-<uid>/control-<32 hex>.sock` to `~/.meridian/s/<16 hex>.sock` (under
  `$MERIDIAN_HOME`, mode `0700`), so `/tmp` cleaners and private-`/tmp` sandboxes do not break
  running sessions. When `MERIDIAN_HOME` is long enough that the socket path would exceed 96
  bytes, both runners and senders fall back to `/tmp/meridian-<uid>/control-<32 hex>.sock`.
- **Filesystems without Unix sockets.** If `MERIDIAN_HOME` sits on a FUSE or network filesystem
  that refuses Unix domain sockets, background spawns fail at launch with the socket path and the
  remedy: set `MERIDIAN_HOME` to a local filesystem. Interactive primaries keep running without a
  message route (Pi shows a warning with the remedy; Claude, Codex and OpenCode log it).
- **One-minor compatibility.** During 0.36.x, new runners maintain a best-effort symlink at the
  legacy `/tmp/meridian-<uid>/control-<32 hex>.sock` path for 0.35 senders, and 0.36 senders
  check the legacy path for 0.35 runners. Relaunching a session moves it to the new path; the
  legacy symlink and fallback lookup will be removed in 0.37.0.

Rollback to 0.35 works while the compatibility window lasts: sessions started by 0.36 remain
reachable from 0.35 (`meridian live` and `meridian message`) through the legacy symlink, and no
stored session files changed format. See [Messaging](messaging.md).

## 0.35.1

### Sessions record the tmux pane or herdr terminal they ran in

No action is needed. A primary started inside tmux or herdr now records that terminal, so
`meridian session browse` can show it under herdr too and print the command that attaches to
it.

- **Session records.** A primary's start event in `sessions.jsonl` gains `mux_terminal`:
  `kind` (`tmux` or `herdr`), `id` (the pane or terminal ID), `socket` (tmux only) and `name`.
  `tmux_target` is still written beside it for tmux. Records from 0.35.0 and older read as a
  tmux terminal with a name and no ID, so they show their name but have no attach command.
- **`session browse`.** The TMUX column is now TERM and shows herdr terminals as well. The
  session view gains an `attach` line.
- **JSON.** `session browse --json` rows gain `mux_terminal`. `tmux_target` is deprecated and
  still printed until 0.36.0. Notification labels sent to `command` hooks gain `terminal_kind`
  and `terminal_name`; `tmux_session` is deprecated and still filled under tmux until 0.36.0.
- **Search index.** The history index moves to a new file (`history-v16-…`), because 0.35.0
  would drop `mux_terminal` from rows it indexes. The first command that reads it after
  upgrading rebuilds it once: about 8 seconds on a project with 1,000 primary sessions. The
  old file stays for 0.35.0 and can be deleted once nothing runs that build.

Rollback works: 0.35.0 ignores `mux_terminal`, shows the tmux name from `tmux_target`, and
keeps using its own index file. See
[Go back to the terminal a session ran in](spawning.md#go-back-to-the-terminal-a-session-ran-in).

## 0.34.0

### `session log` pages are sized in bytes and numbered once per session

No action is needed to read sessions. Scripts that parse `session log --format json` or
`session search --format json`, and commands written down with positions, may need a change.

- **The default page is about 8 KB.** It holds the last 8 entries (5 before); a larger window
  such as `--tail 40` can pass 10 KB. The entry the page is about gets most of the room and the
  others are previews, user messages included: up to 600 bytes each on a page of up to 11
  entries, less on a larger page, down to 120 bytes. Each cut preview prints the command that
  opens it. `--no-truncate` and `--full` still
  print entries whole, and `--full` now implies `--no-truncate`. JSON `content` stays whole.
- **Entry numbers run across the whole session.** Before, a number counted from the start of
  its segment, and a compaction started a new segment. Now entry 640 is entry 640 on every page.
  On a session with no compaction, which includes nearly every spawn, the numbers are the same
  as before. On a compacted session, a bare `--from N` or `--around N` now means entry N of the
  session, not of the current segment.
- **Positions written with `--segment` still open the same entry.** `--segment 2 --around 23`
  counts from segment 2's start as before, and prints a deprecation note: pass the number the
  page prints, without `--segment`. Bare `--segment N` now opens the segment at its start, where
  before it showed the segment's last 5 entries; use `--segment N --tail 5` for those.
- **JSON fields.** In `session log`, `index` and `showing` use the session-wide numbers, and
  `total_entries` counts the whole session. `segment_index`, `segment_entries` and
  `segment_label` are set only when you pass `--segment`. New: `compactions`, the entry
  numbers where each compaction starts (an empty array when there is none), and the nullable
  `focus_index`, `spawn_agent`, `spawn_status` and `report_command`. `hints` now holds only
  warnings about reading the transcript; the two fixed hint lines are gone. `truncate` is
  `false` when you pass `--full`. In `session search`, a match's `entry_ordinal` is
  session-wide and its `Open:` command is `--around N`.
- **Deprecated, still working until 0.35.0:** `--last N` and `-n N` (use `--tail N`),
  `--context K` (use `--around N --limit M`, where M is 2K+1) and `--global` (drop it). Each
  prints one line on stderr naming its replacement.
- **New:** `--user` shows only the user's messages, with the same entry numbers. `--from A
  --before B` reads the range A to B-1, and `--from`, `--around` and bare `--limit` work without
  a size.

The search index stores the new numbers, so `session search` re-reads your sessions after
upgrading, newest first. The first search spends up to a minute on it. On a large project it
stops at that limit, says so, and prints a `meridian session index rebuild` command that re-reads
the rest in one go; until you run it, each later search re-reads a little more. Rollback works: 0.33 reads the newer index rows as stale and re-reads them
with its own numbering, and switching back re-reads them again. Nothing is lost either way.
See [Read a transcript](spawning.md#read-a-transcript).

## 0.33.13

### Claude Code's statusline no longer repeats the agent profile

No action is needed. Claude Code already shows the agent name on the prompt's
top border, so Meridian's statusline leaves the `agent` segment out there, even
when your segment list includes it. Antigravity CLI and Pi still show it. See
[Edit the layout in TOML](statusline.md#edit-the-layout-in-toml).

## 0.33.12

### Antigravity's watcher no longer causes 30-minute check-ins

Restart open agy sessions after upgrading. A watcher already running as a
non-daemon task won't change modes, and the running Meridian MCP server still
has the old state-reminder text. The next turn can start a daemon watcher.
If you're using current project hooks, no `meridian mars sync` is needed for
this fix: the hook script runs the installed Meridian to get the watcher command.
See [Antigravity idle notices and keepwarm](harnesses.md#idle-notices-and-keepwarm).

## 0.33.11

### Statuslines show the Meridian agent profile

No migration is needed. Claude Code and Antigravity CLI show the agent profile
next to the session ID in the default layout. If you saved a custom layout,
add `agent` to your [segment list](statusline.md#edit-the-layout-in-toml).
Open agy sessions keep showing only the ID until reopened: their old
per-process rows don't record the profile. In agy, the statusline now prefers
the session's own row over Meridian variables inherited from an outer session. No sessions or transcripts are changed.

If you installed the Pi extension earlier, run
`meridian statusline uninstall --harness pi` and then
`meridian statusline install --harness pi` to update it. Restart Pi to load it.

Meridian 0.33.10 ignores the new field in agy's rows. On rollback, uninstall and
reinstall the Pi extension with 0.33.10 if you want the ID-only footer back.

## 0.33.1

### Antigravity loads the Meridian tool from user config

The Meridian MCP server moved from each project's agy plugin to
`~/.gemini/config/mcp_config.json`. agy 1.5.22 adds plugin tools on turn two,
invalidating the prompt cache. With the user-wide registration, the tool is
available from turn one as `mcp_meridian_meridian`.

After installing, run `meridian mars sync` in every project where you synced an
agy plugin with the previous release. This removes the old Meridian server from
`.agy/mcp_config.json` and keeps the project hooks. Without the sync, agy can show
both tools and still miss the cache on turn two, but calls to either tool use
the same Meridian session. Mars only prunes entries it wrote. If you copied the
old `meridian` server into `.agy/mcp_config.json` yourself, remove that entry
by hand and leave any other servers in the file.

Restart open agy sessions after syncing. Meridian adds the user-wide entry before
any agy launch, including background spawns. If you start plain `agy` in a synced
project and the entry is missing, the registration hook adds it for the next restart. Update any agy permissions that name the old tool to
use `mcp_meridian_meridian`. No session or transcript data changes.
See [Antigravity setup](harnesses.md#agy-antigravity).

To roll back to 0.33.0, close agy, run `agy mcp remove meridian` to remove the
entry added by Meridian, and run `meridian mars sync` again with 0.33.0 in each
affected project before restarting agy. That restores the plugin registration.

### Antigravity goes quiet after a failed idle compaction

After upgrading, restart running agy sessions. When the idle reminder's
`compact-now` can't compact, Meridian asks the model to tell you why and stops
starting the watcher until you type. No session or transcript data needs migrating:
only the agy process that attempted the compaction goes quiet. To go back to the
earlier behavior, close agy before installing the previous version, then reopen
the conversation.
See [idle notices and compaction](harnesses.md#idle-notices-and-keepwarm).

## 0.33.0

### An omitted agent mode follows the launch

A profile with no `mode:` now runs in primary mode with `meridian -a NAME` and in subagent mode
with `meridian spawn -a NAME`. The same rule applies with no profile. To keep a profile in subagent
mode when run directly, set `mode: subagent`. Explicit `mode:` and `capabilities.spawn:` settings
still take precedence over their defaults.

If you continue a session started before the upgrade with a profile that had no `mode:`, it keeps
its recorded subagent mode. A fresh launch follows the new rule.
You can roll back to 0.32.1 and continue a session started with no `mode:` on 0.33.0: 0.32.1
reads the saved profile and runs it in subagent mode.

`meridian spawn subagents` now offers built-ins when a session can spawn but has no
`subagents:` list. Scripts can read `source` (`declared`, `builtin` or `null`); the default list
returns `empty: "cannot_spawn"` when the launch cannot spawn. Use `--all` to inspect installed
agents regardless of spawn capability. See [delegating work](spawning.md#choose-the-agent-and-model).

Restart open agy windows to pick up the shared `meridian` tool's spawn check. The
tool checks the named profile when agy opens or resumes a conversation. Use
`meridian agy --continue REF` to reopen one from the terminal.

### Mars 0.45.1 is required

Meridian requires `mars-agents==0.45.1`. Meridian's built-in `explorer`, `session-miner` and
`web-researcher` give way to an installed package's agent of the same name, as
`meridian-base` and `meridian-dev-workflow` provide. Mars 0.45.1 reports that as an `info` line
in `meridian mars validate` and `meridian mars sync --verbose` instead of a warning on every sync.

## 0.32.0

### Claude Code and Codex run Meridian through MCP

New `meridian claude`, `meridian codex` and spawn launches register the `meridian` MCP
tool automatically. Restart running sessions to get it. Pass the words after
`meridian` as `args`: for example, `{"args":["work","show"]}`.

- **Claude Code:** use `mcp__meridian__meridian` to launch and cancel spawns, send
  messages, use the inbox, change work items and notify. Keep reads, `spawn wait`,
  `spawn done` and `spawn rearm` in Bash. Run `spawn wait` in background Bash if you
  need to keep working while it waits.
- **Codex:** use the tool for all Meridian commands, including waits and completion
  signals. A wait tool call blocks the turn, so launch your spawns first and wait
  when you need a result. If the wait would run past Codex's tool timeout, Meridian
  returns a checkpoint early. Re-run the wait to collect the result.

If you start plain `claude` or `codex`, run `meridian doctor` from a terminal and follow
its one-time registration instructions. It gives a Claude command or a Codex
`config.toml` snippet that runs `meridian` from your PATH. In Codex, add the names
of any additional variables the server needs to `env_vars`, not their values. Do not
add `MERIDIAN_SECRET_*`. Meridian writes neither registration file.

No state migration is needed. Upgrades leave existing Codex `meridian*.rules` and
Claude `sandbox.excludedCommands` and Bash allows alone; only new ones are no longer
added. To use the tool as the only escape, review `meridian*.rules` in Codex's
`rules/` directory and the Meridian entries in Claude's `sandbox.excludedCommands`;
remove the old grants you no longer want. If you added user-level MCP registration
and roll back, remove that registration
or point it at an installed build with `harness-mcp stdio`. The previous release still
writes its own shell grants.

The tool also accepts `[]` for help, `task-dir set` / `clear`, plain `doctor`
(without `--prune`, `--kill-orphans` or `--global`), and `mars list`,
`mars models list` and `mars check`. A session need not be allowed to spawn
to send messages, list/read/offer inbox messages, cancel spawns, use `work path`
or preview a launch with `spawn --dry-run`. See
[platform rules](reference/agent-profile.md#platform-rules).

### Interactive agy wakes for child results

Run `meridian mars sync` and restart interactive agy sessions to get the updated
watcher. It starts in the default sandbox, where earlier versions could not run
Meridian to wake for inbox messages. Launch a child with `--bg`, start the watcher
when asked, and end the turn. The next turn gets finished results, including
bounded reports, and instructions to acknowledge them. No spawn rows or observation
records change. To roll back, restart with the previous build, sync again, and
collect results with `spawn wait`.

### agy tool waits return before the client times out

Prefer the watcher in interactive agy. If you need to wait on a specific spawn through
the tool, for example with `["spawn", "wait", "p12"]`, a long wait returns a checkpoint
after about 2 minutes and 45 seconds. The child keeps running; re-run the wait to check
for its result. Checkpoints work with already-synced plugins and do not require a longer
agy timeout. See [waiting for results](spawning.md#read-the-result).

### Spawns detach by default

A `meridian spawn` launch now returns the spawn ID without waiting for the child.
Use `meridian spawn wait <id>` to collect the result. Scripts that depend on the child's
exit code or report on stdout should pass `--no-bg` or set
`MERIDIAN_SPAWN_AUTO_BG=false` in the script's environment. An explicit `--bg` still detaches.
See [how to run in the foreground](reference/configuration.md#run-spawns-in-the-foreground).

### Spawn cancellation follows ownership

Run `meridian spawn cancel-all --include-others` from a terminal with no session
context. From inside a spawn, `meridian spawn cancel-all` stops its running
descendants without stopping the caller. Use `meridian spawn cancel <id>` to stop
the calling spawn itself or one of its descendants. To stop a sibling, message its
owner instead. See [End a spawn](spawning.md#end-a-spawn).

### Unattached work show is a successful read

If a script uses a failed `meridian --json work show` to detect an unattached
session, check for `null` on stdout instead. Looking up an explicit unknown
slug still fails. See [Work items](work.md).

## 0.31.0

### `meridian agy` starts agy in your terminal

Run `meridian agy ...` directly instead of `eval "$(meridian agy ...)"`. Meridian starts
agy; the plugin still registers and holds the conversation.
`--continue` resumes the same way, and `--machine` uses the bridged terminal.
Meridian does not print a launch script. agy runs with Meridian's child environment
(no `MERIDIAN_SECRET_*`, no caller session variables), and `meridian agy` refuses when
stdin or stdout is not a terminal. Use `meridian spawn` for headless work.

`--dry-run` remains a preview. `--sandbox workspace-write` and `--sandbox read-only`
now pass agy's `--sandbox`; the shell is confined, but the project and `/tmp` remain writable.
See [agy](harnesses.md#agy-antigravity).


agy primaries follow the same startup path regardless of whether you choose `meridian agy`,
`--harness agy` or an unpinned model route: autosync, repairs, telemetry and explicit work
materialization run as for other primaries. The plugin still owns the row and does not
attach it to the work item. The expired `tool_rules_set_aside` field is removed from
primary-launch output.

### Remove per-harness `model` keys

Delete `model` from every `[harness.<harness>]` table. It never selected a launch
model and is now an unknown key, ignored with the ordinary config warning.
The string shorthand and `MERIDIAN_HARNESS_MODEL_<H>` aliases are removed too.
Set models with `-m`, the agent's `models` list or a Mars alias.
Plain `meridian agy` with no profile or `-m` uses agy's own default model.
`[harness.agy] custom_agent` and plugin profile delivery when it is false are unchanged.

### agy supports headless spawns

`meridian spawn -m neon -p "reply OK"` now routes to agy. Mars 0.44.0 adds agy last in
its default harness order; existing routes to earlier harnesses keep their preference.
Projects without a `targets` key need no `.agy/` plugin. To exclude agy, set
`spawn.deny_headless_harnesses = ["agy"]`; it is no longer excluded implicitly.

Run `meridian mars sync` in projects with an agy plugin to update its cheap hook guard.
An older guard still stands down through Python. Runner-owned spawns use stdin messages,
not the plugin, and can be resumed with agy's own CLI without Meridian.
Rows and native conversations keep the existing formats; no migration is needed.
Older Meridian builds read them but cannot launch or continue agy spawns.
See [headless spawns](harnesses.md#headless-spawns).

### Mars 0.44.0 is required

Meridian requires `mars-agents==0.44.0`, which enables agy routing and keeps Mars's
installed docs and model-probe cache fixes. `meridian mars -h` points to those docs.

### agy profiles use custom agents by default

Run `meridian mars sync` after upgrading so `.agy/agents/` is written again. Fresh
`meridian agy -a <profile>` launches use `--agent <profile>`. Set `[harness.agy]
custom_agent = false` and sync to keep the plugin-delivered behavior if custom-agent
billing changes. Existing conversations keep their delivery mode when continued.
See [the profile without `--agent`](harnesses.md#the-profile-without---agent).

### Deprecated surfaces removed in 0.31

These removals complete the deprecations carried through 0.29:

- Use `meridian message ADDRESS "text"`, not `meridian spawn message`. The old
  spelling now gets the ordinary unknown-subcommand error.
- Delete `model` and `harness` from `[primary]`. They were already ignored;
  they now receive the ordinary unknown-config-key warning, regardless of value.
  Model and harness selection through agents and CLI flags is unchanged.
- Before upgrading, run `uvx --from meridian-cli==0.29.15 meridian doctor`
  in each project that needs repair; doctor repairs only the current project.
  Finish or cancel old active launches there. This build no longer upgrades v2
  spawn rows or dogfood boundary fields. Unrepaired rows stay on disk and are
  skipped by listings with a line naming the 0.29 repair; a direct read refuses
  the row with the same remedy. Doctor also reports their count and remedy.
  Neither 0.29 nor 0.31 upgrades obsolete rows inside archives.
  Rows without launch locks remain readable as stored; missing locks never
  authorize finalization from PID evidence.
  If you already tried 0.31 before repairing in 0.29, run
  `meridian session index rebuild --metadata-only` after upgrading again so discovery
  includes the repaired rows. The empty historical `harness_session_ids` arrays are
  no longer read.
- Automatic native-session import, late binding and old Pi recovery have been
  removed. Run 0.29 on untouched projects before upgrading to import their native
  bindings. Existing bindings are unchanged; `meridian session repair` remains
  available for explicit binding of an unbound chat.
- Move packages from `~/.meridian/mars` to the Mars user level before upgrading,
  using the [migration script](#mars-chooses-the-root-meridianmars-retires).
  Meridian no longer reads that directory, passes `--fallback-root`, or reports
  `legacy_user_mars_root`. The directory is left untouched. Read the `mars` object
  in JSON instead of `mars_fallback` (`config show` and `context`), `mars_user_root`
  (`context`) or `mars_roots` (`doctor`); those deprecated fields are gone.

The disposable history projection rebuilds in its own version-15 namespace, so a
cached 0.29 projection cannot hide an obsolete row behind an upgraded copy. Authority
files and older builds' index namespaces are untouched. Rollback to 0.29.13 was checked
on a scratch copy; it can still read the supported and old rows there.

No authoritative on-disk migration is performed by these removals. The earlier notes below describe
behavior in their named releases, not compatibility still offered by 0.31.

### Machine calls in 0.31

Update saved machines to Meridian 0.31 before calling them from a 0.31 caller. The caller
checks request-version support before sending any request bytes and refuses 0.29 and 0.30.x
machines with `kind: version`: a 0.31 caller needs request v3 on the receiving machine.
0.29 and 0.30.x callers use request v2 and can still call a 0.31 machine until 0.32.
Request v1 is no longer accepted. No saved machines, session records or harness transcripts
change; rolling back restores the older call protocol without a state migration.

Foreground commands now stream output, without an hour limit or an output cap. A dropped
connection cancels a foreground spawn once the machine notices; use `--bg` and `spawn wait`
for work that must survive a drop. After a silent network loss, use `spawn list --machine M`
and `spawn cancel M/<id>` if it is still running; `--continue M/<id>` resumes a stopped
session. A command whose own exit status is 255 now returns 254 to keep SSH failures distinct.

### Caller-authored files

`--prompt-file` and `spawn rearm --reason-file` now read files on the calling machine.
Beside a remote `-C` or `--project`, use absolute paths for them. `--prompt-var KEY=@file`
is refused when forwarding: put the text in the prompt file instead. Other paths still
name places on the receiving machine.

Absolute `-f` references prefer the receiving machine's own file, then its corresponding
kb or named-context file, then a labelled copy sent from the caller. Relative `-f` values
are looked up only there. No named transport files are created. Work-context lookup
uses the receiving machine's joined item only after the join is proved and only for paths
inside that item. Without a join, it falls back to the labelled copy.

No migration or setup is needed. Spawn requests may now contain `reference_copies` beside
`reference_files`, so background recomposition can use the copied text without the
transport descriptor. Requests without it keep working. An older build ignores that
field and cannot reconstruct a reference that exists only in the copy: finish those
background spawns before rolling back. Stored prompts and native harness sessions remain
readable; rollback does not remove them.

## 0.30.0

### Mars 0.42.1 is required

See [Agents](agents.md), [Agent profile reference](reference/agent-profile.md).

Meridian 0.30.0 bundles and requires Mars 0.42.1 (`mars-agents==0.42.1`) and reads Mars's
warnings from Mars's JSON output. The Mars 0.42 profile fields (`models`, `requires-mars`) and
the way a default model, its backups and on-request models are listed are in the
[agent profile reference](reference/agent-profile.md); `meridian spawn subagents NAME` shows what
an agent resolves to.

### `spawn subagents` takes an agent name, and shows what each agent runs on

See [Agents](agents.md), [Delegating work](spawning.md).

- **The positional names an agent.** `meridian spawn subagents NAME` shows what that agent runs on
  and which file decided it, every other model on its list with its role, effort and when to use
  it (or why it can't run), and how to brief the selected model. `--json` carries `default`,
  `selected` and `models` as Mars reports them, including `fell_back_from` and `error`.
- **`--all` is a flag only.** `meridian spawn subagents --all` lists every installed agent,
  including `model-invocable: false` ones and those outside the caller's `subagents:` list. Passing
  `--all` and a `NAME` is an error.
- **The list shows what each agent runs on**, as `[model · harness · effort]`; a default that was
  replaced reads `[neon → terra · claude · medium]`, and one nothing can run reads
  `[opus · can't run]`. A leaf agent with a native copy is marked `native copy available`, and the
  footer states the launch rule.
- Both views honor `[spawn] deny_headless_harnesses` and name it when it excludes a harness. Mars's
  warnings (an agent file skipped for bad frontmatter, say) print from `spawn subagents` only; a
  launch prints only Mars's route warnings, such as a model that fell back to the next one on the
  agent's list.

### Failed spawns point at `spawn subagents`

See [Delegating work](spawning.md).

A failed or timed-out spawn that ran an agent ends its failure text with a line pointing to
`meridian spawn subagents <agent>`, in `spawn show`, `spawn wait`, the foreground spawn, the wake,
`spawn collect` and the Pi notification. `--json` carries it as `failure_pointer`, apart from
`failure_reason`.

### `meridian init` no longer writes `include_fanout`

See [Configuration](reference/configuration.md#fan-out-agent-routing).

`include_fanout` is deprecated: Mars loads it with a warning and ignores it for one minor release,
and `meridian init` no longer writes it. The profile `fanout` key is gone from schema v1;
`[settings.meridian.fanout]` names fan-out agents instead. Delete the key from a `mars.toml` you
wrote.

## 0.29.15

### Work lifecycle and notifications outside sandboxes

See [Organizing work](work.md), [Notifications](notifications.md).

Sandboxed sessions can run `meridian work start`, `switch`,
`done`, `rename`, `task-dir`, `update`, `delete`, `reopen`, `clear`, `path` and
`meridian notify` outside the harness sandbox. `work path` still requires spawn
capability. Root harness launches and Mars sync/check gain no escape grant.

Start a new Meridian launch to install the added Codex rules files or Claude user
settings entries. Existing sessions may need restarting to load them. agy uses the
updated MCP tool after its server restarts. No work-store migration is needed.

Codex rules files and Claude user settings entries are additive: installing an
older Meridian build does not remove these grants. To revoke them after rollback,
remove the added `meridian-work-*.rules` and `meridian-notify.rules` files from
`$CODEX_HOME/rules/` and their matching Claude `permissions.allow` and
`sandbox.excludedCommands` entries. Do not remove unrelated user rules.

Command hooks load only from user config. The known ability for project config
to redirect the work store to any directory remains unchanged
([#1168](https://github.com/haowjy/meridian-cli/issues/1168)).

## 0.29.14

### Command hooks load only from user config

See [Hooks](hooks.md).

Security fix. A `[[hooks]]` row containing `command` in
project `meridian.toml`, `meridian.local.toml`, or an alternate file selected by
`--config` or `MERIDIAN_CONFIG` no longer runs. This closes a
sandbox escape: a sandboxed session could write a project hook and invoke a
Meridian command that runs outside its sandbox. It also stops a hook arriving
by `git pull` from executing without your choosing it.

1. Run `meridian hooks list` or `meridian hooks check` in each project. Ignored
   rows show the reason; the stderr warning names your user config path.
2. Review each command and any script it calls. Move wanted rows, including
   their `when` and `options`, into `~/.meridian/config.toml` (under
   `MERIDIAN_HOME` if set). `--config` and `MERIDIAN_CONFIG` cannot supply command
   hooks or machine-event rows: they may point at repository content. Remove migrated rows
   from project, local and alternate config files. Do not copy commands from an
   untrusted repository.
3. Run `meridian hooks check` again. User hooks apply across projects; account
   for that when moving a project-specific command: check `$MERIDIAN_PROJECT_DIR`
   in the script and exit without doing work for other projects. Project-event
   commands still run in the triggering project, so a relative script path refers to
   that project. Machine-event commands (`inbox.received`) run in your home directory
   instead.

Builtin rows and their options stay in project config. Ignored command rows
cannot override user rows. Warnings appear once per invocation on stderr,
not in `--json` stdout. This warning period lasts one minor release; after
that, command rows outside canonical user config become errors.

No state migration is needed. Rolling back restores project command execution
and the vulnerability; do not roll back to regain project hooks.

## 0.29.12

### `streaming serve` is deprecated

See [Command reference](reference/commands.md).

`meridian streaming serve` warns on stderr and will be removed in 0.31.0. Use
`meridian spawn` instead. Caller checks still apply until removal.

## 0.29.11

### Meridian's commands are allowed in Claude's and OpenCode's user settings

See [Harnesses](harnesses.md).

A Claude or OpenCode session you start yourself, not through Meridian,
can now run `meridian spawn`, `meridian message`, `meridian inbox` and Meridian's read
commands (`meridian spawn list`, `meridian work show`, …) without asking. Every Claude or
OpenCode launch adds the allows to the harness's user settings if they are missing:

- **Claude:** `permissions.allow` (`Bash(meridian spawn *)` and the rest) and
  `sandbox.excludedCommands` (`meridian spawn *`, `meridian message *`, `meridian inbox *`)
  in `settings.json` in the config root: `$CLAUDE_CONFIG_DIR`, else `~/.claude`.
- **OpenCode V2:** allow rules for the `shell` action appended to `permissions` in the user
  config: `opencode.jsonc` if it exists, else `opencode.json`, in `$OPENCODE_CONFIG_DIR`,
  else `$XDG_CONFIG_HOME/opencode` or `~/.config/opencode`. OpenCode 1.x gets none.
- **Pi:** nothing. Pi asks before no tool call and has no permission file.

What to know:

- **The file is only added to.** No entry of yours is removed or reordered and the rest of
  the file keeps its bytes, comments, line endings and byte-order mark included; an empty
  file gets `{}` plus the entries. A file Meridian can't parse is left alone, and every
  launch, `--bg` and `--dry-run` included, prints a warning naming it. Meridian's own
  launches keep working then: they carry their own grants. Nothing removes Meridian's
  entries: delete them by hand to withdraw them ([Uninstalling Meridian](uninstalling.md) lists them).
- **They reach every session of that harness**, Meridian's own launches included, so the
  command decides what a Meridian-launched session may do. One whose profile may not spawn
  is refused `meridian spawn`, `meridian spawn cancel`, `meridian work path`, and, unless it
  is a primary, `meridian message` and `meridian inbox`, on every harness and with or
  without a sandbox. A sandboxed Claude session's standalone `meridian spawn`, `message` and
  `inbox` run outside the sandbox whatever its profile. The profile decides for a primary
  too; one started with no profile may spawn. Sessions Meridian didn't start are not
  checked. A record from an older build without `primary` is refused only with a sandbox
  floor and `spawn: false`, and only for `spawn` and `work path`; it keeps `message` and
  `inbox`. Older builds refused only spawn creation and also withheld `work path` in their
  launch rules. A primary whose profile may not spawn (for example `meridian -a reviewer`)
  is now refused `meridian spawn` even if the person would approve it.
- **Your own OpenCode rule for a command wins.** An entry is added only where your
  `permissions` list has no rule for that exact resource, so a `deny` you wrote for, say,
  `meridian spawn *` stays in force. Meridian's entries go after the rest, so they win over
  your broader `shell` rules. A file named by `OPENCODE_CONFIG` is not edited: OpenCode reads
  it in addition to the user config, and its rules, read later, still decide.
- **Rollback:** an older build neither reads nor removes the entries, and doesn't check
  spawn capability in the command. The entries still reach its launches, so an older
  build's Claude launch whose profile may not spawn can run `meridian spawn`,
  `meridian spawn cancel`, `meridian message` and `meridian inbox` when unsandboxed; delete
  the entries to undo that.

## 0.29.9

### `session relocate` links a Pi session into the moved project's folder

See [Troubleshooting](troubleshooting.md).

Relocating a Pi chat whose session is in Pi's folder for the old
project (`<agent dir>/sessions/--<old path>--/`) now also creates a symlink to the file
in Pi's folder for the new project and records that folder, so plain `pi -r` in the
moved project lists the session. Before, only the header `cwd` changed and the session
stayed listed under the old project.

- **Nothing to do.** A chat an earlier build already relocated keeps its session where
  it was, listed under the original project; relocating it again rewrites only the
  header, because its records no longer name the folder its store is in.
- **The file is not moved**, because fork headers name its path. `pi -r` in the old
  project, if that folder still exists, and Pi's all-projects view list it too.
- **A file already at the link's path** that isn't the session refuses Pi's part of the
  relocate (Meridian's own paths still move). Move that file aside, then rerun relocate
  with the same `--from` and `--to`, as the message says: Meridian's own paths have
  already moved, so the bare `meridian session relocate <chat>` can't tell where from.
- **After several relocates** the session is listed under each project folder it passed
  through: each keeps its link.
- **Interrupted:** rerun the same `meridian session relocate` command; it finishes the
  header, the link and the record from wherever it stopped.
- **Claude chats launched from a task folder** no longer get a false "directory is
  gone" relocate prompt after a correct relocate: Meridian now matches a harness store
  against the chat's launch folders as well as its project root.
- **Rollback works.** An older build resumes the chat from the recorded link; the link
  stays.

## 0.29.8

### Pi sessions Meridian starts go in Pi's own store

See [Harnesses](harnesses.md).

Meridian used to put every Pi session it started under
`~/.meridian/meridian-pi/sessions/`, flat for primaries and in a folder per spawn for
spawns, so plain `pi -r` never listed them and deleting `~/.meridian` lost them. Now a new
Pi session, primary or spawn, goes where Pi keeps the sessions for that folder:
`~/.pi/agent/sessions/--<folder>--/`, under `PI_CODING_AGENT_DIR` when that is set, or
`PI_CODING_AGENT_SESSION_DIR` when that is set. Meridian finds each session by the ID it
gave Pi, not by its folder.

- **Nothing to do before or after installing.** Sessions older builds wrote stay where
  they are: Meridian recorded each one's folder, so `meridian session log`, `--continue`
  and `meridian session repair` keep finding them there. They are not moved into Pi's
  store, because Meridian's records and Pi's fork headers name their current paths.
- **Pi's `sessionDir` setting is not followed.** Meridian passes the folder to Pi as
  `--session-dir`, which wins over Pi's setting; set `PI_CODING_AGENT_SESSION_DIR`
  instead to send Meridian's Pi sessions elsewhere. Sessions older builds wrote are
  still looked for under `~/.meridian/meridian-pi/sessions/` either way.
- **A Pi session still running from an older build** has `PI_CODING_AGENT_SESSION_DIR`
  set in its tools' environment. A spawn started from inside it after upgrading takes
  that as your own setting and writes its session flat into that session's old folder.
  Restart such sessions to stop this; the spawn still resumes and shows in the log.
- **After `meridian session relocate`**, plain `pi -r` still lists a Pi session under
  its original project's folder, not the moved one, until relocate learns to link it
  there. Meridian resumes it either way.
- **Before deleting `~/.meridian`**, check `~/.meridian/meridian-pi/sessions/`: the
  sessions older builds started live only there.
- **Rollback works.** An older build resumes a session this build started from the
  folder it recorded; new sessions it starts go back under `~/.meridian/meridian-pi/`.

## 0.29.6

### agy's message watcher runs in its sandbox

See [Harnesses](harnesses.md).

The plugin's `Stop` hook used to ask the model to start
`meridian harness-watch agy` with `BypassSandbox true`, and models refused it as a sandbox
bypass, so an idle `agy` session never woke for a Meridian message. The watcher now runs
inside `agy`'s terminal sandbox and the ask no longer mentions the sandbox.

- **Meridian writes one rule into `agy`'s own settings.** Before `meridian agy` prints its
  command, and when a conversation registers in any session the plugin runs in, Meridian adds
  `"read_file(<home>/.meridian/agy/watch)"` (under `MERIDIAN_HOME` when set) to
  `permissions.allow` in `~/.gemini/antigravity-cli/settings.json`, if it is missing. It
  lets every `agy` sandbox, and `agy`'s file tools, read that one folder, which holds only
  the watcher's locks, busy marks and per-conversation inbox stamps: no message text. Every
  other key and rule is kept; a file that doesn't parse is left alone. Meridian adds the
  rule again whenever it is missing and never removes it.
- **Run `meridian mars sync` in each project that uses `agy`.** The plugin's hook script
  now marks a running turn under `~/.meridian/agy/watch/`. Until a sync rewrites it, the
  watcher can't see that a turn is running and may wake the session mid-turn; the rest of
  Meridian reads both places until 0.31.0. Then restart every running `agy` session: its
  plugin server still runs the old build, whose idle notices read only the old place, so
  after the sync it sees every turn as idle.
- **An `agy` started by hand may need one restart.** `agy` reads the file only when it
  starts. A session started with the command `meridian agy` prints has the rule from its
  first turn. One you start by hand before the rule is there gets a watcher that says it
  can't see Meridian's state; from the next `agy` start it works.
- **`--agy-pid` is deprecated.** `meridian harness-watch agy` takes `--process
  <pid>-<birth>`. A session started before the upgrade may still start the watcher with
  `--agy-pid`, which works, warns, and is removed in 0.31.0.
- **Rollback:** an older build ignores the rule and asks for the bypass again. To remove
  the rule, delete that one entry from `permissions.allow` ([Uninstalling Meridian](uninstalling.md)).

## 0.29.5

### Every Codex launch writes the same three rules files

See [Harnesses](harnesses.md).

It replaces the per-sandbox choice of rules files in
[Codex children can run `spawn done` and `rearm` in their sandbox](#codex-children-can-run-spawn-done-and-rearm-in-their-sandbox).

- **Every Codex launch writes `$CODEX_HOME/rules/meridian.rules`, `meridian-message.rules`
  and `meridian-inbox.rules`** if they are missing or differ, whatever its sandbox (unset
  and `danger-full-access` included), profile or spawn capability. On a Codex home with no
  Meridian rules yet, the first Codex launch of any kind adds them, and from then on every
  Codex session using that home can run `meridian spawn …`, `meridian message …` and
  `meridian inbox …` outside its sandbox. The command still refuses what the session may not
  do: a session with a floor (below) whose profile may not spawn can't start a child, and
  `spawn done` and `rearm` take only the caller's own spawns.
- **A Codex spawn with `sandbox` unset is held to a `read-only`, offline floor**, and can
  spawn again if its profile may. Codex chooses its sandbox from its own config and the
  project's trust, so Meridian assumes the narrowest it may choose; every shipped profile
  sets a sandbox anyway. Its child must be `read-only` (`sandbox: read-only`, or
  `--sandbox read-only`); one with no sandbox set, or a wider one, is refused. Set
  `sandbox:` in the spawn's profile to give it a wider floor. A spawn whose profile may not
  spawn is refused, as one with a sandbox set already was.
- **A Codex primary with `sandbox` unset has no floor**, like Claude's: it is the person's
  session. One started with no profile, or a profile that sets no sandbox, can spawn
  children of any sandbox, as a plain `codex` session can through `meridian.rules`. A
  primary whose profile sets `read-only` or `workspace-write` keeps that floor.
- **`meridian-spawn-done.rules` and `meridian-spawn-rearm.rules` are no longer written**:
  `meridian.rules` already covers both commands. Copies that 0.29.3 wrote are left in place;
  Meridian never removes a rules file. Delete them by hand if you like.
- **Codex spawns an older build started keep no floor.** One started with `sandbox` unset
  recorded no floor, so wherever `meridian.rules` exists its `meridian spawn` leaves the
  sandbox and can start a child of any sandbox. Restart such spawns after upgrading.
- **Rollback:** the three files stay, and 0.29.3 writes `meridian.rules` itself for every
  spawn-capable `read-only` or `workspace-write` Codex launch, so deleting it doesn't last.
  In 0.29.3 a Codex spawn with `sandbox` unset has no floor wherever that file exists; to
  keep a floor after rolling back, set `sandbox:` in every profile Codex spawns.
- **On macOS, Meridian tells whether a command runs inside the session's sandbox** by asking
  whether Seatbelt confines it, as it compares PID namespaces on Linux. A `meridian spawn`
  that stayed inside (`cd … && meridian spawn …`) is refused up front with what lets it out,
  and an unrelated permission error in `meridian message`, `inbox` or a machine call is no
  longer blamed on the sandbox.

## 0.29.3

### Codex children can run `spawn done` and `rearm` in their sandbox

See [Delegating work](spawning.md), [Harnesses](harnesses.md).

A Codex spawn left with `sandbox` unset runs in Codex's own default,
read-only, which cannot write the spawn's runtime state: its `meridian spawn done` and
`meridian spawn rearm` failed (`Read-only file system` on Linux, `Operation not permitted`
on macOS), so it could not keep itself open or confirm it was done. An explicit
`sandbox: read-only` failed the same way unless its profile could spawn.

- **`meridian spawn done` and `rearm` take a spawn only from itself or from a spawn or
  session above it**: the caller's own `MERIDIAN_SPAWN_ID` or a spawn below it, or, for a
  caller with no spawn ID, a spawn of its `MERIDIAN_CHAT_ID`, in the caller's own project.
  Before, any session could close or rearm any
  running spawn on the machine. A shell with neither variable set (a terminal Meridian did
  not start) is now refused; use `meridian spawn cancel` there, or run the command from a
  session above the spawn.
- **Codex gets two more rules files**, `$CODEX_HOME/rules/meridian-spawn-done.rules` and
  `meridian-spawn-rearm.rules`, written before every `read-only` Codex launch and every one
  with `sandbox` unset (`workspace-write` can already write runtime state). Like the other
  three, each applies to every Codex session using that `$CODEX_HOME`, sessions Meridian
  did not start included: once written, any of them runs `meridian spawn done` and
  `meridian spawn rearm` outside its sandbox, limited to the spawns above.
- **A Codex launch with `sandbox` unset writes only those two files**, never
  `meridian.rules`, `meridian-message.rules` or `meridian-inbox.rules`. So on a machine
  whose Codex home has no Meridian rules yet, a spawn-capable Codex child with no sandbox
  set still can't run `meridian spawn`, `message` or `inbox` from inside Codex's sandbox:
  set `sandbox:` in its profile. Its error says so on Linux and macOS alike. Existing files
  in `$CODEX_HOME/rules/` are left as they are.
- **Rollback:** an older build ignores the two new files and never rewrites them. Delete
  them by hand to withdraw the grant. It also drops the caller check on `spawn done` and
  `rearm`.

## 0.29.0

### `meridian agy` runs agy's default agent

See [Harnesses](harnesses.md).

Google bills a conversation an `agy` custom agent runs at about 4x the
Gemini quota of the default agent (since `agy` 1.5.17), so the command `meridian agy -a
<profile>` prints no longer passes `--agent`: the plugin's hook gives the default agent the
profile. See [the profile without `--agent`](harnesses.md#the-profile-without---agent).

- **The first `meridian mars sync` after upgrading removes `.agy/agents/`**, so `agy` has no Meridian custom agent to run or to start as
  a native subagent. An `agy --agent <profile>` you run by hand then fails: turn the
  [custom-agent setting](harnesses.md#the-profile-without---agent) on and sync again to keep
  the files and the `--agent` launch.
- **Whole-tool denies are not enforced** in the default mode: the default agent has all of
  `agy`'s tools. Scoped `deny` and `ask` rules still are.
- **Existing conversations keep what they had.** A conversation started with `--agent` keeps
  its custom agent (and its rate) when continued; `agy` cannot change it.

### `--machine` runs any command, and every machine needs this release

See [Messaging](messaging.md).

`--machine <name>`, or a `<name>/<id>` reference that says where a command runs, now runs any
command on that saved machine as if you had typed it there, and passes back what it printed
and its exit status. See [Machines](messaging.md#reach-another-machine).

- **Upgrade every saved machine.** A command now carries its caller's limits (the session's
  kind, its spawn depth and maximum depth, its sandbox floor) as request version 2. A machine
  running 0.28 refuses it before anything runs, reads included: `spawn list --machine pi`
  answers "Meridian on pi reads request versions [1] and this build sends 2: update Meridian
  on pi (`uv tool install --upgrade meridian-cli`)". Run that command on each machine.
  Upgrading in the other order works: a 0.29 machine still accepts a 0.28 caller's
  version-1 request, under 0.28's rules, until 0.30.0.
- **Type `meridian` once in a terminal on each machine.** SSH gives a command the system
  `PATH`, which often lacks the harnesses a login shell adds (`~/.local/bin`, nvm, Homebrew).
  When you type `meridian` at a terminal there, it records that `PATH` in
  `~/.meridian/machine/path`, and commands from other machines run with it. `meridian machine
  status` shows which harnesses each machine's `PATH` has.
- **Name a project, or a spawn or chat ID.** A command that runs on another machine starts in
  your home directory there, which is no project. `spawn cancel pi/p12`, `message pi/c2041`
  and `spawn --continue pi/p12` find their project through the ID. A command with no ID
  (`spawn`, `work list`, `work start`) needs `-C <a path on that machine>` or `--project <id>`,
  and says so.
- **What needs a terminal there is refused,** with a pointer: a primary launch,
  `session browse`, `serve`, `sync run`, `telemetry tail`, and `spawn` without `--bg`. Run
  those in a terminal on that machine. A `--bg` spawn prints the `spawn wait … --machine`
  that waits for it, because nothing tells you when it finishes.
- **A work item's task folder counts only on the machine that set it.** `work task-dir` and
  `work start --task-dir` record the machine beside the path in `__status.json`
  (`task_dir_machine`). On another machine, a spawn, `meridian task-dir`, `work task-dir`
  and `work show` act as if no folder were set and print a note ("task folder is on
  homebox"). Before, they ran in whatever happened to exist at that path there, even
  another checkout; with nothing there they warned "task_dir no longer exists" and ran in
  the project root. A folder set before this release has no machine and behaves
  as before; run `work task-dir <path>` on its machine to record it. Meridian 0.28 reading a
  synced item warns `Keeping unknown work item metadata fields` and otherwise works as
  before.
- **`-C` to a directory that doesn't exist is an error,** on every machine, as with `git -C`.
  `meridian -C newdir init` no longer creates the directory; `meridian init --path newdir`
  does.

Rollback: install 0.28 again. The `PATH` record is ignored, and 0.28 machines talk to each
other as before.

### Mars chooses the root; `~/.meridian/mars` retires

See [Agents](agents.md), [Configuration](reference/configuration.md#mars-owned-config).

Meridian 0.28.1 already runs Mars 0.41.0, which has a user level: your own packages live in
`~/.mars/mars.toml`, with its `config.toml` and store in the same folder (`MARS_HOME` moves
it). This release is Meridian's side of it. Mars's user `config.toml` moves there from where
Mars 0.40 kept it (`~/.config/mars/`, or `$XDG_CONFIG_HOME/mars/`, on Linux;
`~/Library/Application Support/mars/` on macOS); Mars reads the old file for one minor and
warns with the move. Mars now chooses the root itself: Meridian runs it in your working
directory and names its project only as where Mars's walk-up starts. Mars takes the nearest
project `mars.toml`, else the user level for a lookup. Your home
directory's `mars.toml` is never a project any more; Mars warns where it finds one and its
guide (Mars's `cli/user-level.md`, in the docs folder `meridian mars -h` prints)
says how to move it. The migration script below does those steps for you.

- **`meridian mars --user …` addresses the Mars user level**, forwarded as `mars --user …`,
  instead of Meridian's own project at `~/.meridian/mars`. A Mars older than 0.41.0 on `PATH`
  gets an upgrade message instead of a usage error.
- **User packages reach projects through the project's sync.** `meridian mars sync` in a
  project installs your user-level items beside the project's packages (the project wins a name
  both have) and keeps them out of its commits. Run it once in each project after moving your
  packages. Outside any project, launches read the user level's store; it never restricts which
  harness a launch uses.
- **Move what `~/.meridian/mars` holds with the migration script.** Meridian never deletes or
  writes that folder. While it exists, this release still reads it (as Mars's deprecated
  `--fallback-root`), and every command that asks Mars for agents or skills (launches,
  `config show`, `context`, `doctor`, `meridian mars agents`), and every `meridian mars --user`
  command, warns once that the next minor release stops reading it; the `meridian mars` lookups also print Mars's own line that
  `--fallback-root` is deprecated. Run the script that moves an old setup into the Mars user
  level:

  ```bash
  uv run https://raw.githubusercontent.com/haowjy/meridian-cli/main/scripts/migrate-to-dot-mars.py
  ```

  It needs Mars 0.41.0 or later (Meridian 0.29.0 or later bundles it). On its own it is a dry
  run: it prints each step with its real paths and changes nothing. Add `--apply` to run the
  steps; it stops at the first one that fails and says what to fix, and a re-run skips what is
  already done. Before it changes anything, it copies every path it will move, rewrite or
  delete, including the harness config files whose hook and MCP entries it unlinks, into a new
  folder, `~/.mars-migration-backup/<UTC time>/`. A folder still named `….partial` belongs to a
  run that stopped while copying and changed nothing. It moves:
  - an old Mars home project (`~/mars.toml`, `~/mars.local.toml`, `~/mars.lock`, and its store
    in `~/.mars`): it runs `mars --root ~ unlink` for each target the project's locks record,
    carries both manifests (without `targets`, relative paths made absolute) into the user
    level's `mars.toml` and `mars.local.toml` and `~/.mars-src` into the user level's
    `.mars-src/`, then deletes the old files;
  - Mars 0.40's `config.toml` and `curated.toml` into the user level, from where Mars 0.40 read
    them: `$MARS_CONFIG_DIR`, else `$XDG_CONFIG_HOME/mars/` or `~/.config/mars/` on Linux and
    `~/Library/Application Support/mars/` on macOS (Mars 0.40 ignored `XDG_CONFIG_HOME` there).
    A macOS `~/.config/mars/` file, which Mars never read, moves only into a user level that has
    none, with a note that its settings never applied;
  - `~/.meridian/mars`: its dependencies into the user level's `mars.toml`, its `.mars-src/`
    into the user level's, and its `[settings]`, `[models]`, `[agents]` and `[skills]` into
    Mars's user `config.toml`; then it deletes the folder, which the backup keeps.

  It honors `MARS_HOME`. Before changing anything it has Mars validate the files it would
  write, and it stops when both sides hold one name (a dependency, a `.mars-src/` item, a
  config key, `curated.toml`) with different content; the same content on both sides is kept
  once. It then runs `mars --user sync` and ends with what to do next: `meridian mars sync` in
  each project, and any symlink under `~/.local/bin` whose target is gone, with the
  `ln -sfn` that points it at the user level's copy.
- **Meridian's skills are read in place.** `meridian skills` reads the installed Meridian
  package only and no longer asks Mars to copy skills into `.mars/skills/`; launches read the
  bundle directly. Every passthrough command that syncs (`sync`, `add`, `link`, `upgrade`, …)
  hands the bundle to the sync for `.agy`, and none runs `mars provide` any more. Old copies Mars made
  are no longer read; the next Mars minor removes them.
- **JSON.** `meridian config show`, `meridian context` and `meridian doctor` add `mars`, the
  root Mars chose (`kind` and `path`; the user level's store and `config.toml` are in its `path`).
  `mars_fallback`, `mars_user_root` and doctor's `mars_roots` are deprecated and go in the
  next minor release: `mars_fallback`, `mars_user_root` and `mars_roots.user` describe only
  `~/.meridian/mars`, and `mars_roots.primary` and `.scope` repeat the root Mars chose.
  `mars_root` and `mars_scope` stay; with Mars unavailable they, `mars`, and doctor's
  `agents_dir`/`skills_dir` are `null`.
  Doctor no longer reports `missing_skills_directories` or
  `missing_agent_profile_directories`; it reports `legacy_user_mars_root` (payload `path`, with
  the same message as the lookup warning), and `mars_unavailable` with Mars's own error when Mars can't say which root it uses
  (`config show` adds that error as `mars_error`).
- **Rollback.** Both rollbacks go back to `~/.meridian/mars` for your own packages. After the
  migration script ran, first restore everything it moved from its backup: the commands it
  prints at the end, which are

  ```bash
  rm -rf ~/.mars                                    # or $MARS_HOME
  cp -a ~/.mars-migration-backup/<UTC time>/home/. ~/
  cp -a ~/.mars-migration-backup/<UTC time>/root/. /    # only if it has root/
  ```

  using the oldest complete backup when a run was cut short and run again; it holds the setup
  as it was before the first run. That brings back `~/mars.toml`, `~/mars.lock`, `~/.mars-src`,
  the old `~/.mars` store, the Mars 0.40 config files, what was unlinked from the harness
  folders and `~/.meridian/mars`.
  - *To 0.28.1*, which runs Mars 0.41.0: user-level items a project sync installed stay in
    that project. Outside a project, lookups read `~/.meridian/mars` again, so user-level items
    are not found there, and `meridian mars --user …` addresses `~/.meridian/mars` instead of
    `~/.mars`. Its commands run `mars provide` again, which writes copies of Meridian's skills
    into a project's `.mars/skills/`; nothing reads them, and this release leaves them alone.
    Its lookups print Mars's `--fallback-root` deprecation line.
  - *To 0.28.0 or older*, which runs Mars 0.40: that Mars ignores the user level. Its first
    sync in a project removes the user-level items the new Mars installed there (they are
    Mars's own records); this release puts them back on its next sync.

### `git-autosync` rows are skipped and `meridian sync conflict` is gone

See [Organizing work](work.md), [Hooks](hooks.md).

0.24.0 replaced the `git-autosync` hook with the sync daemon and kept what it removed
working, unused, until the next minor (see
[Git contexts sync through a daemon](#git-contexts-sync-through-a-daemon-not-the-git-autosync-hook)).
This release removes it:

- **A `[[hooks]] builtin = "git-autosync"` row is skipped.** Delete it; the sync daemon
  syncs git contexts now (`meridian sync status` shows them). The other rows load and run,
  and `meridian hooks list`, `hooks check`, `hooks run <other hook>` and `meridian doctor`
  exit 0. Each command prints once on stderr:

  ```
  Skipping 'project.hooks[1]' in '/path/to/meridian.toml': builtin `git-autosync` was removed; the sync daemon syncs git contexts now (see `meridian sync status`); delete this row.
  ```

  Running the row itself (`meridian hooks run git-autosync`, or the name 0.28 generated
  for it) exits 1 with `Hook 'git-autosync' not found`, since the row no longer loads.
  Hooks fired during a spawn or session log the same line and run the other rows. The
  `inbox.received` hook process has no stderr, so a skipped row in its user config leaves
  no trace there.
- **`remote` and `exclude` on a `[[hooks]]` row are ignored.** The row still loads and runs;
  delete the key. Each prints:

  ```
  Ignoring 'project.hooks[1].remote' in '/path/to/meridian.toml': it belonged to the removed `git-autosync` hook; delete it.
  ```

  A `git-autosync` row carrying them gets only the skip warning.
- **`meridian sync conflict list|show|resolve` are gone** and fail with
  `Unknown command "conflict"`, exit 1. `meridian sync status` shows a stopped clone, and
  `meridian sync now <context>` shows both sides of each conflicting file.
- **`Hook.remote` and `Hook.exclude` are gone from `meridian.plugin_api`.** A plugin reads
  `Hook.options`.
- **`meridian doctor --prune` no longer removes the old hook's files.** Delete any
  `~/.meridian/locks/clone-*.lock` and `~/.meridian/projects/*/autosync/` that are left.

### `primary.model` and `primary.harness` warn

See [Configuration](reference/configuration.md).

Meridian stopped reading `[primary] model` and `[primary] harness` in 2026-05 and ignored
them without a word; a value that wasn't a string stopped every command. Now each one,
whatever its value, is still ignored and prints once per command, naming the file:

```
Ignoring 'primary.model' in '/path/to/meridian.toml': Meridian no longer reads it; delete it.
```

Delete the key. To choose a model or harness, set `primary.agent`, pass `--model` or
`--harness`, or set `default_model` / `default_harness` under `[settings]` in `mars.toml`.

### Old spawn rows are rewritten in the current format

See [Troubleshooting](troubleshooting.md).

Each spawn's `state.json` stays in the format the build that last wrote it used, and a
finished row is never written again. So a row from months ago still carries an old format,
and every command converts it in memory on each read. This release rewrites such rows on
disk once, per project. It changes nothing a command shows. You need do nothing; run
`meridian doctor` once in a project to finish it now and see what it left.

- **What it rewrites.** Rows from 0.3.42 and older (state `v2`) become `v3`. Rows with
  `entry_chat_id`, `exit_chat_id`, `exit_identity` or `trampoline_successor_id` fields (from
  unreleased development builds) are migrated as `meridian doctor` already did; this pass
  replaces that migration. Finished rows without the `spawns/<id>/launch.lock` file every
  newer launch creates (mostly from before 0.10.18) get one. A rewritten row keeps every
  field it had, including ones this build no longer reads.
- **What it leaves.** A row a newer Meridian wrote, and history restored from an archive.
  A row whose runner from the older build may still be running waits until that runner
  exits. A row without a launch lock that is still `running` although its runner is gone
  gets no lock: Meridian never records an outcome for such a row on its own, and the
  lock would let it. `meridian spawn cancel <id>` records the outcome; the next
  `meridian doctor` finishes the row. A row this build cannot read stays as it is.
- **When it runs.** In the background when you launch a primary session, until one pass
  leaves only rows it can never change (the only thing it waits for is an old runner that
  may be alive); it then writes `~/.meridian/projects/<project>/legacy-spawn-rows-v1.json`
  and stops running at launch. `meridian doctor` runs it every time. A pass that is killed
  resumes on the next one. If an older Meridian still runs against the same home, it can
  write an old-format row after that; this build reads it as before, and `meridian doctor`
  rewrites it.
- **What you see.** Until a project's rows are rewritten, the first command that reads one
  warns once:

  ```
  …/spawns/p12/state.json is a spawn row in an older format (v2, or without a launch lock: mostly from before 0.10.18); `meridian doctor` rewrites such rows, or says why it can't.
  ```

  `meridian doctor` lists `legacy_spawn_rows` under `repaired` (and `dogfood_spawn_rows` for
  the development-build rows, as before), with a `legacy_spawn_rows` line naming each row it
  rewrote and what changed, e.g. `p1 (v2 to v3, launch lock)`. What it left comes as warnings: `legacy_spawn_rows_failed` (could not convert,
  with the reason), `legacy_spawn_rows_deferred` (old runner may be alive),
  `legacy_spawn_rows_unsettled` (still running with no runner; cancel it, so these rows are
  no longer listed under `dead_spawns_unfinalized`, whose `--kill-orphans` does not settle
  them), and, unchanged,
  `dogfood_spawn_rows_failed` and `dogfood_index_rearm_failed`. In `--json`,
  `legacy_spawn_rows` is a new field beside `legacy_pi_sessions`.
- **The one-time native session import says what it found.** When it finds chats an older
  Meridian recorded without their native session store, its summary line becomes a warning:
  `warning: found N chat(s) an older Meridian recorded without their native session store in
  …/sessions.jsonl; imported native sessions for X of Y existing chats; …`.
- **The chat journal is not rewritten.** The `harness_session_ids` arrays old releases left in
  `sessions.jsonl` (0.5.0 to 0.6.7, inside restored history records) are all empty.

Rolling back works to 0.3.43 or later: 0.10.17, 0.17.5, 0.18.0 and 0.28.3 read every
rewritten row and show what they showed before, and the development-build rows they used
to quarantine now read. 0.10.17 ignores `launch.lock`. 0.3.42 and older cannot read a
rewritten row (`Input should be 2 [type=literal_error, input_value=3, input_type=int]`), as
they already cannot read any row a later build wrote.

### `~/.meridian/mars` and the migration script

See [Configuration](reference/configuration.md#mars-owned-config).

Before the Mars user level, Meridian kept user packages in its own Mars project at
`~/.meridian/mars`. Meridian never deletes or writes it. For one minor release, while the folder
exists, lookups still read it (as Mars's deprecated `--fallback-root`), each command warns once,
and `meridian doctor` reports it as `legacy_user_mars_root`. The next minor release stops reading
it. To move it, and any older Mars layout, into the user level, run the
[migration script](#mars-chooses-the-root-meridianmars-retires): a dry run on its own, `--apply`
to move.

## 0.28.0

### `meridian message` replaces `meridian spawn message`

See [Messaging](messaging.md).

`meridian message <address> "..."` sends to a running session by its
spawn ID or chat ID, or to a person by `@name`. `meridian spawn message <ref> --message "..."`
still works through 0.30.x through the same code, prints one line on stderr naming the new
command, and is gone from `meridian spawn -h`. From 0.31.0 it fails with one line that names
`meridian message`. (The 0.28.0 release notes said 0.29.0, then 0.30.0; a deprecated command keeps working
for one minor release after the one that deprecates it.)

- **`--json` works and has a shape.** One line on stdout for every outcome: `{"ok": true,
  "delivery": ...}` or `{"ok": false, "error": {"kind": ..., "text": ...}}`, exit 0 exactly
  when `ok` is true. Only the kind `maybe_delivered` means the message may have arrived, so a
  script resends on any other kind. An error raised before the command runs prints the same
  object with kind `usage`. Plain text output is unchanged.
- **A new ID needs no `-C`.** `meridian message c20417 "..."` reaches the session from any
  project, by spawn ID or chat ID; see [IDs are unique on the machine](#spawn-and-chat-ids-are-unique-on-the-machine).
  A `--json` result also carries `machine`, this machine's name, and the address may be
  written `<this machine's name>/<id>`; another saved machine's name sends it there (see
  [Machines](#machines-can-reach-each-other-over-ssh)). Any other name fails as `not_found`
  ("unknown machine"). An ID that names a session in
  two projects fails as `ambiguous`; one issued before machine-wide IDs that is not in the
  current project fails as `not_found`, with its text saying so.
- **A message to a cold session is held.** A session that is idle with its prompt cache
  expired (`idle.warm_until` in `spawn list --json` has passed) gets nothing: the command
  exits 1 with kind `cold`, and the text gives the idle time, the model and the cost so far.
  Waking it re-reads the whole conversation. Send again with `--wake` to deliver anyway, or
  start a new session with `--from <session>`. This changes messages that are delivered
  today, through `meridian spawn message` too. **`meridian-comms`' wake must pass
  `--wake`.** A session that reports no idle state is delivered to as before, so the hold is
  best effort. `--wake` with an `@` address is a `usage` error. Nothing was sent when the kind
  is `cold`, so a script may send again.
- **A text of `-` reads stdin.** Without it the text is the second argument, as before.
- **`@person` addresses go to a program you name.** Set `[message] people = ["meridian-comms",
  "deliver"]` in `~/.meridian/config.toml`. Meridian reads `[message]` from that file only: it
  ignores it, with a warning, in a project's `meridian.toml`, `meridian.local.toml` or a file
  named by `--config` or `MERIDIAN_CONFIG`. `@latest`, `@last-failed` and `@last-completed`
  still fail. **After a rollback, remove `[message]`:** 0.27.11
  doesn't know the table and prints `Ignoring unknown Meridian config key 'message'.` on
  stderr, twice, on every command. Nothing else changes.
- **Reply lines print `meridian message`, with `-C` after the address.** Every message a
  session receives names this form, to receivers of every build. A session that a build before
  0.28 started and that runs in a sandbox has no grant for it: it fails with kind `sandboxed`
  and a text that says to restart the session, or to use `meridian spawn message` meanwhile.
  Restart sandboxed sessions started before 0.28.
- **Codex gets a second rules file**, `$CODEX_HOME/rules/meridian-message.rules`, beside the
  unchanged `meridian.rules`, and a third for [the inbox](#the-machine-has-an-inbox). Each
  build rewrites only the files it knows, so a 0.27 and a 0.28 process starting Codex
  sessions never undo each other. Like the first, each applies to every Codex session of
  the user.
- **A session's control server says whether a refused message arrived.** Its failure reply
  gains `kind`. A session that an older build started still answers without one, which
  reads as `maybe_delivered` until the session restarts.

### The machine has an inbox

See [Messaging](messaging.md).

`meridian message inbox "..."` leaves a message that names no session.
It waits until someone runs `meridian inbox take` for it: you, or a primary session.
Nothing takes a message automatically and no session is woken. A primary learns of a
waiting message in two ways: a line in its prompt when it starts fresh, or an
`inbox.received` hook row of yours that runs `meridian inbox offer`. See
[The machine inbox](messaging.md#the-machine-inbox).

- **`inbox` is an address now.** Before this release it was not one, and failed.
- **A new directory, `~/.meridian/machine/inbox/`,** holds the messages, claims and offers as
  files, one inbox per machine. 0.27 never reads it, so after a rollback the messages stay
  there, untaken, until you upgrade again.
- **A primary's first prompt may gain one line**, such as "3 messages are waiting in this
  machine's inbox", when messages of the last 7 days are waiting for its project or for
  none.
- **A new hook event, `inbox.received`,** fires when a message is filed. Meridian reads its
  rows from the user config only (`~/.meridian/config.toml`, or the file `MERIDIAN_CONFIG`
  names), and runs them with no project: see [Machine events](hooks.md#the-machine-event-inboxreceived).
  **After a rollback, remove those rows:** 0.27 doesn't know the event, and while one is in
  the user config its `meridian hooks list`, `hooks check` and `hooks run` exit 1. Its other
  commands drop the row with a warning and carry on.
- **Hook commands now get `schema_version` 4 on stdin**, for every event. The fields of the
  events 0.27 had are unchanged. `project_root` and `runtime_root` may now be `null`, and
  are for `inbox.received`, which adds `inbox_message`. A hook that checks the version for
  an exact 3 needs updating.
- **Another machine's inbox is reached by its saved name.** Once `meridian machine add
  <ssh target>` has saved a machine ([below](#machines-can-reach-each-other-over-ssh)),
  `meridian message <machine>/inbox "..."` files there, and each `meridian inbox` command
  takes `--machine <machine>`; see
  [Another machine's inbox](messaging.md#another-machines-inbox). Both
  machines need this release: an older one refuses the call with a kind (`refused`,
  `usage` or `version`) and nothing is changed there.
- **A message and a claim record the machine's ID** as `machine_id`, beside its name, in
  the files and in `--json`. The ID decides whose a claim is, so renaming a machine keeps
  the messages a session on it already took.
- **A primary session can run `meridian inbox` and `meridian message` from inside its
  sandbox, whatever its profile.** Every primary is told of waiting messages and offers,
  so every primary may take them; before, only a session launched with a profile that lists
  subagents could, and a primary with no profile was blocked (or, in Claude's auto mode,
  refused) from running the `meridian inbox take` its offer printed. A spawn still gets
  them only when its profile may spawn, and `meridian spawn` stays behind that rule for
  every session, except on Codex (next item).
- **Codex gets a third rules file**, `$CODEX_HOME/rules/meridian-inbox.rules`. A sandboxed
  Codex launch writes the rules files for the commands it was granted: a primary whose
  profile may not spawn writes `meridian-message.rules` and `meridian-inbox.rules`, not
  `meridian.rules`. Like the first, each applies to every Codex session of the user once
  written, children included: after any sandboxed Codex primary has run, every Codex
  session using that `$CODEX_HOME`, whatever its profile, runs `meridian message` and
  `meridian inbox` outside its sandbox (and `meridian spawn`, once a spawn-capable launch
  has run). A child is still refused `inbox take`, `release` and `offer` by the inbox's own
  role check.

### Machines can reach each other over SSH

See [Messaging](messaging.md).

`meridian machine add <ssh target>` saves another computer;
`--machine <name>` or a `<name>/<id>` reference then runs `spawn list|show|status|children`,
`spawn report show`, `session log|search` and `message` there. See
[Machines](messaging.md#reach-another-machine).

- **Plain SSH, your keys.** Meridian opens no port and stores no password or key. Every call
  is a new `ssh -T` with `BatchMode`, so a host key must be known first: `machine add` is
  where you accept it, in a terminal.
- **The other machine needs this release.** `machine add` finds Meridian there (`command -v
  meridian`, then `~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin`, `~/.cargo/bin`), and in a
  terminal offers to install it with `uv`, or to upgrade an older one (default No: sessions
  running there keep the old build until restarted, and a sandboxed one can't run `meridian
  message` until it is). Without a terminal it prints the command and asks nothing.
- **Names, not IDs, are what you type.** Rename this machine first if the default
  (`<login>-<hostname>`) is not what you want: `meridian machine rename jimyao-homebox`.
  Machines that saved it follow the rename on their next call; the machine's ID, in
  `~/.meridian/machine.json`, never changes. If that file is deleted the machine gets a new ID
  and peers refuse it until you `machine remove` and `machine add` it again. A later
  Meridian may change the file's format: 0.28 then says it was written by a newer Meridian
  and to upgrade, and a rename by 0.28 keeps the keys it doesn't know.
- **Replies need the way back.** `machine add` offers to save this machine on the other one,
  testing from there which target reaches it. A message to a machine that hasn't saved the
  sender says so in its reply line.
- **Claude may hold a message from another session.** A Claude session that bypasses
  permission prompts may keep an incoming message for its human to approve, and show "Held
  peer message … not delivered to Claude". The sender still sees `posted`. In testing, a
  message from another machine was held on one machine and delivered at once on the other,
  so expect either. To skip the prompt, set `"crossSessionInbound": "accept"` in
  `~/.claude/settings.json` on the receiving machine; it then applies to every peer
  message that session gets. See
  [Claude's inbound gate](harnesses.md#messages-from-other-sessions).
- **A sandboxed session reaches another machine with `meridian message` and `meridian
  inbox`, and with `meridian spawn …` only if its profile may spawn.** A harness lets
  `meridian message` and `meridian inbox` out of its sandbox for every primary session,
  whatever its profile, and for a spawn whose profile lists subagents; it lets `meridian
  spawn …` out only for a session launched with such a profile (`-a <profile>`), the rule
  0.27 has for `meridian spawn message`. A spawn whose profile may not spawn runs all of
  them inside the sandbox (on Codex, only until a rules file for them has been written:
  those files apply to every Codex session of the user), and every session runs `meridian session …` and `meridian
  machine …` there. There `ssh` is blocked: on Linux the call fails with kind
  `sandboxed`; on macOS it keeps the kind `ssh` gave it (usually `unreachable`, with
  `Operation not permitted`) and its text names the sandbox.
- **`machine run` there reads the default `~/.meridian`.** An SSH command doesn't read a
  `MERIDIAN_HOME` set in a shell profile; set it in `~/.ssh/environment` or link the
  directory.
- **Put `--machine` after the command words** (`meridian spawn list --machine NAME`): in
  front, the command stays inside a harness sandbox.
- `~/.meridian/machines.json` is read by 0.28 only. After a rollback, 0.27 ignores it.
  Hand-edit it only with care: an entry that is wrong is skipped with a warning, a file that
  is not JSON stops every call to another machine and is never overwritten.

### Spawn and chat IDs are unique on the machine

See [Messaging](messaging.md).

Meridian now issues `pN` and `cN` from one list kept in
`~/.meridian/machine/ids/` instead of one counter per project, so a new ID names the same
session from any directory.

- **A new ID needs no `-C`.** `meridian spawn show p21007`, `session log c20417`,
  `spawn wait`, `spawn cancel` and the rest find the session's project themselves. `-C` still
  works, and names the project where an ID is looked up only if that project holds the ID
  itself.
- **Old IDs count per project, as before.** An ID issued by an earlier build has no entry in
  the list: it means something only inside its own project, and from another project you name
  it with `-C`. Its "not found" says that it was issued before machine-wide IDs. The old
  numbers are not renumbered, so `p41` can still exist in several projects.
- **An ID held in two places is refused.** If a claimed ID is also a row of the project you
  are in (an older build outran its room, below), the command stops and asks for `-C`
  instead of acting on a session you may not mean.
- **Across projects, commands are what `-C` made them.** Nothing is recorded for the caller in
  another project: no observation, wait pin or owed result, because the caller's ID means
  nothing there. `spawn --continue` and `meridian --continue` of a session in another project
  re-run themselves under `-C <that project>`: the session continues in its own project with
  no parent, and the depth guard still counts. `-C` naming another project is an error, and
  so is a project directory that is gone. `--from` reads the source in its project and starts
  in yours. `--fork` and `--fork-fresh` across projects are refused; run the fork there.
  Hooks of the other project run without your session's chat, spawn and work variables.
- **IDs jump.** The first new ID is above every ID your projects have used, rounded up to
  the next thousand plus one thousand: on a machine whose highest spawn is `p19220` the next
  one is `p21000`. IDs stop being consecutive within a project; they still rise with time.
- **Restart sessions started before 0.28, and above all before 0.27.11.** A session still
  running older code keeps allocating from its project's old counter, so its IDs are legacy
  IDs: right inside the project, with no claim, so nothing outside it finds them. Until
  those sessions end, a project's newest ID is not always its highest, and lists follow the
  number. A session started before 0.27.11 also finds spawns by walking that counter, so
  its `spawn list` can miss spawns that 0.28 started; `spawn show <id>` still works.
- Each project's `spawn-id-counter` and `session-id-counter` stop moving. A project that
  had spawns but no `spawn-id-counter` gets one.
- Meridian creates a symlink per ID under `machine/ids/` and never deletes one, so the
  directory grows with every spawn and chat.
- **Rolling back works.** An older build carries on from each project's frozen counter
  (and from the counter 0.28 writes into a project that had none), and it reads rows with
  the new IDs: `spawn list`, `spawn show`, filters and `session log` on an existing chat.
  Its IDs stay below the new range unless one process issues more IDs in a project than
  the room left above that project's counter: at least 1,000 in any project, 1,779 in the
  busiest on the machine this was tested on. A new ID is findable by bare ID only inside
  its own project, as before, and the ordering caveat above applies until old sessions end.
- **`meridian spawn list --global`** lists the running sessions of every project on the
  machine, each with its `project_root`. `--all`, `--status`, `--view`, `--failed` and
  `--work` are refused with it: history across projects is `session search --global`. It has
  no default `--limit` (give one to cut it), and it reads only each project's running rows.
- **`spawn list` and `--global` rows gain `project_root`, `project_id` and `machine`.** They are
  additive JSON fields and are present without `--global`. `project_id` is the project's
  committed ID (`[project] id` in `meridian.toml`); it is `null` for a directory with no
  committed ID, whose state Meridian keys by its path on this machine. `machine` is this machine's name,
  kept in `~/.meridian/machine.json`, which Meridian creates the first time it needs it; it is
  `null` if the file can't be created.

## 0.26.0

### `meridian agy` prints an Antigravity launch

See [Harnesses](harnesses.md).

Needs the Mars release that routes a `--harness agy` pin to `agy` (Mars
0.39.0). `meridian agy` (or `--harness agy`) builds the launch and prints the `agy` command
for you to run; Meridian still never runs `agy`. See [Using Meridian from
Antigravity](harnesses.md#agy-antigravity).

- **`meridian --continue <agy chat>` works**: it prints the resume command. It used to refuse.
  `--fork` of an `agy` chat still refuses.
- **`meridian agy` writes only a script** under `~/.meridian/agy/launch/` for a long command;
  it creates no row, chat, work item or lock.
- **Shortcut names now include `agy`**, so `meridian agy` is a command rather than an error.
- **New `agy` row fields**: a session run from a printed command records its agent and
  approval, and the model it runs on. Older builds ignore them, and rows without them keep
  working (a continue then needs `-m`).
- **`spawn` never uses `agy`**: `spawn --harness agy` and a model that only `agy` serves are
  refused.

### Meridian from a plain Antigravity (`agy`) session

See [Harnesses](harnesses.md).

Nothing changes until you link Antigravity: `meridian mars link agy`, then
`meridian mars sync`. [Using Meridian from Antigravity](harnesses.md#agy-antigravity) covers what it installs
and does. Meridian does not launch `agy`.

- **Needs Mars 0.38.0 or newer**; this release pins 0.40.0. `meridian mars sync` installs Meridian's hooks
  and one MCP server into `.agy/`, and moves where Meridian's own skills are provided from
  (`src/meridian/mars/skills/`); no action on your side.
- **New state under `~/.meridian/agy/`**: a directory per running `agy` process and a message
  inbox per conversation. Older builds ignore it.
- **`agy` sessions are rows with harness `agy`.** Older builds list and show them, answer
  `session log` and `--continue` with `unbound`, and treat `--from` as a chat with no
  transcript. Newer builds read the transcript (`session log`, `session search`, `--from`)
  without writing anything new to the chat. Rolling back works; a running `agy` session's row reads as crashed once its server is
  gone, and `spawn cancel --force` from an older build signals nothing.
- **`spawn cancel` refuses an `agy` session** ("this session runs in agy; end it there").
- **`mcp` is pinned below 2.** `meridian serve` and the `agy` server use `mcp.server.fastmcp`,
  which `mcp` 2.0 renamed.

### Mars 0.39.0

See [Agents](agents.md), [Configuration](reference/configuration.md#mars-owned-config).

This release ships with Mars 0.39.0 (0.26.0's earlier parts pinned 0.38.0). Besides the
`agy` launch above, it changes how `targets` and `mars link` work; read [Mars's upgrade
notes](https://github.com/haowjy/mars-agents/releases/tag/v0.39.0) before the first sync:

- Taking a target out of `targets` removes what Mars installed there on the next sync.
- A `targets` list in `mars.local.toml` adds to the project's list instead of replacing it.
- Local-only lock records move to `.mars/machine.lock`; `mars.lock` shows a diff that removes
  them, which you commit.
- `mars link` keeps a file of yours that is in the way, with a warning, instead of failing.

### Cursor is removed

See [Harnesses](harnesses.md).

Needs Mars 0.38.0 or newer, which dropped Cursor; this release pins 0.40.0.

- **`--harness cursor` and `harness: cursor` now fail**: Mars no longer knows the harness (`unknown harness 'cursor'`). Use `--harness claude|codex|opencode|pi`, change the profile's `harness`, or route the model to another harness in `mars.toml`. A model alias that names `cursor` is dropped from `mars.lock` on the first sync, and Mars warns `field.retired` while it is still in `mars.toml`.
- **Old Cursor spawns and chats stay listed.** `meridian spawn list` and `spawn show` read the stored records. Resuming, forking or reading the transcript of a Cursor session fails with the same removal error. Cursor's own session data in its app is untouched.
- **Clean up `.cursor` by hand.** A project whose `targets` still names `.cursor` keeps syncing its other targets, and each sync warns `retired-target`. Run `meridian mars unlink .cursor` to remove what earlier syncs installed there (your own files stay).
- **`managed_root` in `mars.toml` is no longer read.** A project that still relies on it has no targets, so a sync writes nothing to `.claude/`. Mars warns `field.retired` with the line to write instead, for example `targets = [".claude"]`.
- **A target dropped from `targets` loses what Mars installed there** on the next `meridian mars sync` (Mars 0.39.0), as `meridian mars unlink <target>` does; files you edited stay.
- Nothing Meridian wrote to disk changes.

## 0.24.0

### Git contexts sync through a daemon, not the `git-autosync` hook

See [Organizing work](work.md), [Hooks](hooks.md).

Needs `meridian-sync`, which every install now carries.

- **Every git context starts syncing, including ones that never had a hook row.** A
  `[context.<name>]` with `source = "git"` now syncs its clone by default; before, only a
  context with a `[[hooks]] builtin = "git-autosync"` row did. A clone you manage yourself (a `[git."<url>"].path` override)
  stays off unless you set `autosync = true`. To keep one context from syncing, add
  `autosync = false` to its table (in `meridian.local.toml` for each project that names the
  clone, if you don't want to commit it).
- **The service installs at your next launch.** The first time you run `meridian` in a
  project with a git context, it installs a user service (systemd on Linux, launchd on
  macOS), starts it, and says so. It is not installed from agent sessions, dev installs
  (a checkout run in place), or a non-default `MERIDIAN_HOME`; `meridian sync service
  install` installs it anywhere. Without a service manager, run `meridian sync run` where
  your processes are supervised.
- **To turn it off on this machine:** `meridian sync service uninstall`. It removes the
  service and writes `~/.meridian/autosync/service.off`, so a later launch doesn't install it
  again. `meridian sync service install` undoes it.
- **The hook row does nothing now.** Delete `[[hooks]] builtin = "git-autosync"` rows from
  `meridian.toml`; one still loads and warns when its event fires. `remote`, `exclude` and
  `options.*` on it are ignored, and a row with `options.path` (local-only commits) has no
  replacement. `meridian sync conflict list|show|resolve` print a pointer to `meridian sync
  status`; they go away in the next minor release. `Hook.remote` and `Hook.exclude` are gone
  from `meridian.plugin_api`.
- **A stopped sync now shows itself.** `meridian` prints a line per stopped clone before the
  harness starts, `meridian context` and `meridian doctor` show it, and the daemon runs
  `meridian notify` once when a clone stops. Only notify settings in config files apply to
  that notification, not `MERIDIAN_NOTIFY_*` variables from your shell.
- **Add one line to each context directory's `AGENTS.md`.** On a merge conflict the daemon
  stops the clone and writes `SYNC-CONFLICT.md` into each of its context directories (never
  committed; removed after the next successful pass). Agents learn of it from this line,
  which never changes. Create the `AGENTS.md` if the directory has none:

  ```
  If `SYNC-CONFLICT.md` exists in this directory, autosync is stopped: run `meridian sync now <context>`, resolve what it shows, and run it again.
  ```

  Replace `<context>` with that directory's context name (`kb`, `work`, `strategy`).
- `meridian doctor --prune` also removes root records of projects that no longer exist and the
  old hook's lock and state files.

## 0.23.0

### Mars decides effort, and `mars sync` no longer upgrades

See [Agent profile reference](reference/agent-profile.md#effort-by-harness).

Needs Mars 0.36.0, which this release pins.

- **Effort moves to a level the model and harness take.** `--effort max` on a model that takes
  up to `high` now launches at `high`. A tie goes up. A model that does not reason gets no
  effort. Claude Code and Codex models that cannot turn reasoning off get `low` for `none`.
  When you typed the level (`--effort` or `MERIDIAN_EFFORT`), Meridian prints
  `effort `max` → `high`: ...`; a level from an agent profile, an alias's `default_effort`,
  `primary.effort` or a stored spawn moves silently. Before, Meridian passed the level on and
  the harness refused or ignored it.
- **`minimal` and `auto` are new levels.** `auto` sends no effort and overrides every lower
  layer; `none` still means reasoning off.
- **`primary.effort` in `meridian.toml` now beats the model alias's `default_effort`.** It used
  to sit below it, so `primary.effort = "max"` with an alias whose `default_effort` is `high`
  ran at `high`. It now runs at `max`. An agent profile's own `effort` still beats it. Set
  `primary.effort = "auto"` to send none.
- **`meridian mars sync` keeps every dependency at its locked version,** whether or not
  `mars.toml` gives it a `version`. A dependency without a `version` used to move to its
  newest release on sync. Run `meridian mars upgrade` (or `upgrade NAME`) to move one; `sync`
  names each dependency with a release waiting.
- **Spawn cost estimates read the catalog row Mars names for the launch.** Mars no longer
  writes `.mars/models-cache.json`. The estimate uses the row the launch's bundle returned,
  stored with the spawn. A spawn started by an older build has no stored row and gets no
  estimate, and so does a model the catalog does not know.

A spawn already stored keeps its recorded effort; a continued or forked Claude or Codex
session whose stored effort is `none` runs at `low`, without a warning.

## 0.21.1

### An OpenCode launch answers as strictly as the agent's native file

See [Agent profile reference](reference/agent-profile.md#permissions-by-harness).

Needs Mars 0.31.0, which this release pins. Mars 0.31 writes an agent's tool rules into
`.opencode/agents/<name>.md` so that every call gets an answer at least as strict as the
profile's tool rules and as the author's `harness-overrides.opencode.permission`. The launch
config lands after that file in OpenCode's source order, so it now holds the same line. An
agent that worked before can be stricter in these ways:

- **A profile `allow` is written only under a restricting `*`** (the profile's `*`, the
  `approval` default or the override's `*`). Before, it was always written, so
  `bash(git *): allow` ran past a `bash: deny` in the project's `opencode.json`. Now the rule
  is not written, and what is outside the launch decides: that deny, a project `ask`, and
  OpenCode's built-in `read *.env: ask`. A headless spawn refuses an `ask`, so an agent
  whose profile allowed `read(*.env)`, or `bash` under a project that asks about it, now
  fails there. `meridian spawn --dry-run` prints `not written` on each such rule. To keep
  the allow, add a `'*'` rule (it carves the allow out of a deny) or loosen the project rule.
- **`harness-overrides.opencode.permission` now applies.** A launch used to ignore it. Its
  denies and asks join the profile's rules and the strictest match wins. Its allows are
  ignored, `*: allow` included: the bundle sorts the override's keys, so a launch cannot tell
  a carve-out from a mistake, and it can be stricter than the native file. An `ask` or `deny`
  under `*` raises every rule, the profile's allows included: a profile allow under an
  override `*: ask` now asks. A map under `*` (`"*": {"git *": deny}`) applies to every call.
  An ask is a deny in a headless spawn.
- **A shell rule that denies or asks also turns off OpenCode's `execute` tool** (V2), as the
  native file does.

Nothing becomes looser. An agent with no tool rules and no override launches as before.

## 0.21.0

### The strictest tool rule wins on every harness

See [Agent profile reference](reference/agent-profile.md#permissions-by-harness).

Needs Mars 0.30.0 or newer; this release pins 0.30.1, the first published 0.30 build. Of the rules that match a tool call, the
strictest wins (`deny`, then `ask`, then `allow`), however narrow a key is. A deny is never
overridden by an allow beside it. Before, Claude worked this way and OpenCode, Pi and Codex
let a narrower allow win, so one profile gave different answers. If a profile or overlay of
yours has one of these forms, the result changes:

| You wrote | Before | Now | Write instead |
|---|---|---|---|
| `bash: deny` beside `'bash(rg *)': allow` | Bash ran only `rg` | Bash is off | `'*': deny` beside the allows (on Claude also `skill: allow`), or scoped denies |
| `bash: ask` beside scoped allows | only unmatched calls asked | every Bash call asks | `'*': ask` beside the allows |
| `edit: deny` beside `write: allow` | writes allowed on Claude and Pi | writes denied | drop `edit: deny` and deny what you mean |
| `web: deny` beside `web_fetch: allow` | fetch allowed; on Codex search stayed on | both denied | `web: deny` alone, or `web_search: deny` to leave fetch |
| a longer scoped allow inside a shorter scoped deny or ask | the allow won on OpenCode, Pi, Codex | the deny or ask wins | narrow the deny |
| `mcp(server/tool): allow` under `mcp(server): deny` on OpenCode | the allow won | the deny wins | `mcp(server/other): deny` per tool |
| a scoped overlay allow beside the profile's plain deny of the tool | confined the tool to the allow | the deny covers it; tool off | replace the profile's key in the overlay |
| a scoped deny or ask on a Meridian command (`bash(meridian spawn *): deny`) | restricted it on every harness | runs on Pi, Codex and OpenCode; still restricted on Claude | nothing: a Meridian command grant is not restrictable outside Claude |

Meridian's own command grants (completion, read commands, `meridian spawn`) are now decided
before any tool rule on Pi, Codex and OpenCode. Claude checks every deny and ask before any
allow, so there a deny or ask that matches one of those commands still wins, and
`bash: deny` under `approval: auto` or `never` removes Bash along with the grants. The
`--dry-run` report marks the grant `partial` or names the rule that blocks it.

On Claude the permission mode now follows `approval`; before, `bash: deny` beside scoped
allows ran the launch in `manual` or `acceptEdits`. Under `approval: never`, calls to other
tools that were refused in a spawn now run.

"Only these Bash commands, every other tool open" can no longer be written. `'*': deny` closes
every tool no rule names.

**`edit` and `write`.** `edit: deny` with `write: allow` now denies writes. A profile
that wants no edits but writes allowed needs `edit` and `write` rules that do not clash: drop
`edit: deny` and deny `notebook` and the others by name. The shipped `prompt-tester` profile
has this form: its Claude and Pi files gain `Write` in `disallowed-tools`.

#### Also in this release

- A covered allow or ask stays in the rules with an empty native name and a note naming the
  stricter rule; Mars no longer drops it. `meridian spawn --dry-run` no longer prints a
  `Set aside:` block, and `tool_rules_set_aside` in `--format json` is deprecated and always
  `[]`. Scripts that read it keep working; stop reading it.
- `[settings.tools]` accepts `allow` and `ask` beside `deny` (`'*'` still fails the load). A
  project-wide `allow` never opens a tool an agent's `'*': deny` closes. A Mars 0.29 fails the
  load on them: set `min_mars_version = "0.30.0"` in a project that uses them.
- `[package.tools]` in a package's `mars.toml` states tool rules once for every agent the
  package ships. A Mars before 0.30.0 ignores it with a warning and exit 0, so a package that
  uses it sets `requires-mars = ">=0.30.0"`. Details:
  [Project-wide tool rules](reference/agent-profile.md#project-wide-tool-rules).
- `mars validate` prints `tool-rule-covered` instead of `tool-rule-set-aside` and
  `tool-rule-form-changes`.
- A continued or forked session sends its saved rules back to Mars, which applies the new
  precedence and recomputes native names: `edit: deny` beside `write: allow` now refuses
  writes. This needs Mars 0.30.0.
- Pi and Codex decide a tool call with one evaluator, so a rule means the same on both. On Pi,
  a command ending or joined with a lone `&` is now split and each part checked, and a command
  is no longer refused only for containing `if`, `then` or `for`: each part must still match
  an allow under an allowlist. On Codex, a lone `&` under an allowlist is refused. A shell
  call with no command string is refused.
- `--fork` of a session whose agent profile was removed says to run
  `--fork-fresh <id> -a <agent>`.

None of the profiles installed from `meridian-base` and `meridian-dev-workflow` changes result
except `prompt-tester` above.

## 0.20.9

### Project-wide tool denies, and the map form of an agent's tool overlay

See [Agent profile reference](reference/agent-profile.md#project-wide-tool-rules).

`[settings.tools]` in `mars.toml`, `mars.local.toml` or the user config denies a tool for every
agent in the project, and `[agents.<name>.tools]` now takes a map of tool key to action. These
need Mars 0.29.0: a Mars before it ignores the table and these overlay keys without a word.
Nothing here changes until you write one of them, except the three profile forms below, which
change for profiles you already have (see above). Continued and forked sessions pick up the
project-wide denies in force now. Details:
[Project-wide tool rules](reference/agent-profile.md#project-wide-tool-rules) and
[agent overlays](reference/configuration.md#mars-owned-config).

- `meridian spawn --dry-run` names a project-wide rule `project: tools <key> = deny`.
- The `allowed` and `disallowed` lists in `[agents.<name>.tools]` are deprecated, not removed.
- A string-valued key in `[agents.<name>.tools]` that is not a tool name used to be ignored. It
  is now read as a rule, and a malformed one fails the load.

## 0.20.6

### Claude launches read rules and roots from a file

See [Agent profile reference](reference/agent-profile.md#permissions-by-harness).

A Meridian-launched Claude session used to carry its permission rules (`--settings '{...}'`),
its workspace roots (`--add-dir`) and the start of its profile on the command line. They now
live in the launch directory: rules and roots in `claude-settings.json`, the profile in
`system-prompt.md`. A `pkill -f <pattern>` or `pgrep -f` that matched a rule, a root path or
profile text no longer matches the session, and `ps` no longer shows them.

What changes for you:

- **Skills in a workspace root are no longer loaded.** Claude loads `.claude/skills/` from
  `--add-dir` paths and not from the `permissions.additionalDirectories` setting Meridian now
  uses. Skills your profiles name are unaffected: Meridian delivers those itself. To load a
  root's own skills, pass `--add-dir <path>` through to Claude yourself.
- Claude's agent picker shows "Meridian agent profile" as the description of a launched
  profile, not the profile's own description.
- `--dry-run` prints `--settings <path>` for a file a real launch would write; the rules
  appear in the permission report.

Pi launches get the same treatment for the system prompt: `--append-system-prompt` now names
`system-prompt.md` in the launch directory instead of carrying the whole prompt, profile
text included. `--dry-run` shows that path. Codex, OpenCode and Cursor launches are unchanged:
OpenCode already kept its prompt and rules in the launch directory and its environment, Codex
already sends its prompt over the app-server protocol and has no file form for the `-c`
settings it still carries (workspace roots), and Cursor's CLI was not available to check.

## 0.20.3

### A scoped allow no longer restricts the rest of its tool

See [Agent profile reference](reference/agent-profile.md#allowlists-and-scoped-rules).

A profile whose rules for a tool are all scoped allows, such as only `'bash(rg *)': allow`,
used to deny every unmatched Bash call, whatever `approval` said. It no longer does. The
scoped allows pre-approve the calls they match, and every other call follows the profile's
other rules and `approval`, as if the scoped allows were absent. On Claude, `approval: never`
now launches with `--dangerously-skip-permissions` instead of `--permission-mode manual`, with
the allows still in `permissions.allow`.

To keep the old restriction, write `'*': deny` beside the scoped allows: a `bash: deny` there
now turns Bash off ([above](#the-strictest-tool-rule-wins-on-every-harness)).

The same holds across capabilities. `edit: allow` with `'write(src/*)': allow` used to confine
writes to `src/`; now writes run anywhere. A `write: deny` beside it would deny `src/` too; use `sandbox` to confine writes.

On Codex, `bash: deny` and `bash: ask` now go through the shell hook instead of turning the
shell off or running every command
([details](#scoped-shell-rules-on-codex-need-codex-01290-or-newer)).

## 0.20.1

### `spawn --continue` without a prompt gives a clearer error

See [Delegating work](spawning.md).

`meridian spawn --continue pN` always needed a prompt (`-p`, `--prompt-file`, or `--prompt-file -`
for stdin). Without one it failed with `Spawn 'pN' has no stored prompt`; it now fails at once with
`spawn --continue pN needs a prompt: pass -p/--prompt or --prompt-file ...`. Both exit `1` and
launch nothing. Only the message changed; no script that worked is affected.

## 0.20.0

### `spawn rearm` wants a reason, and a child's close now cancels what it started

See [Delegating work](spawning.md), [Agent profile reference](reference/agent-profile.md).

`meridian spawn rearm` takes `--reason "..."` or `--reason-file PATH`, stored with the rearm and
shown in `spawn show`. A bare `rearm` still works and warns; the next minor release requires a
reason. `--long` puts the next check at the idle limit, for a wait Meridian can't see such as
remote CI. Without it, the next check comes 270 s after the child goes idle, and only when
nothing visible is running. The spawn id positional is unchanged.

What changes for you:

- **At the idle limit a reply closes the child.** A child asked at the idle limit, between turns,
  either runs `rearm` to stay or replies, and the reply is its report and closes it. Before, a
  child that only replied was asked again each window.
- **A close cancels descendants.** A reply to that ask and `meridian spawn done` both cancel spawns
  still running and stop background tasks. Before, `done` left descendants running. A job that must
  outlive its child has to run detached.
- **Spawned parents wait by ending their turn.** The guidance tells them to end their turn and
  be woken with each finished child's report path, in place of "Drain every --bg spawn". They can
  still run `spawn wait` when they need a result in the same turn. Primaries keep theirs, and lose
  the "Before a child closes" bullet, which never applied to them.
- **`rearm` no longer asks at the last ask's anchor.** The 270 s runs from the last turn end,
  so another turn end restarts it. A rearm that a turn end consumes now gets its next check; it
  used to wait for the idle limit.
- **Claude children get a line on waiting:** start the job in the background with a `timeout`
  that covers it, and end the turn.

Nothing is required. A runner keeps the code it started with, and an older runner reads a new
`rearm.signal` as presence only, so `--long` and the reason have no effect until it restarts.
`spawn wait` checkpoints show what a held child waits on, from a new advisory `hold.json` in the
spawn directory; `spawn show` reads a new `rearms.jsonl` beside it. An older build ignores both.

### Scoped shell rules on Codex need Codex 0.129.0 or newer

See [Agent profile reference](reference/agent-profile.md#permissions-by-harness).

A Codex profile with a scoped `bash` deny (`bash(git reset --hard *)`), a `*` rule beside scoped
`bash` allows, or a per-capability `bash` allowlist used to launch with those rules reported
`unsupported` and not enforced. Meridian now enforces them with a `PreToolUse` hook it adds to the
`codex app-server` command line, and the report marks them `partial` (the gaps below). An unscoped `bash: deny` or `bash: ask` is now enforced by the
same hook: `ask` used to run every command and `deny` turned the shell off, which kept
`meridian spawn done` from running. Before the
first turn, Meridian asks Codex (`hooks/list`) whether the hook is loaded and trusted, and it
refuses the launch if not.

What changes for you:

- **Codex older than 0.129.0.** A launch whose profile has such a rule fails with "The shell-rule
  hook is not running" (or "this Codex does not answer hooks/list"). Upgrade Codex, or drop the
  scoped rules from the profile. Scoped allows alone, and a `'*': deny` allowlist alone, launch as
  before.
- **Anything that turns hooks off** (`-c hooks.PreToolUse=[]`, `--disable hooks`, a `hooks.state`
  override, a project `.codex/config.toml` with `hooks` off) stops those launches the same way.
- **Rules are wildcard matches on each command segment.** The hook splits the command on `;`,
  `&&`, `||`, `|`, `&` and newlines (outside quotes) and matches each segment against the rules
  the way Pi does: deny wins, and a deny-list passes a segment no rule names. When a profile's
  rules refuse every shell command that no scoped allow names (an allowlist, `"*": deny` beside
  scoped allows, or `bash: deny` or `bash: ask` beside them), every segment must match an allow,
  and a command with `$`, backticks, redirection, `( )`, `{ }`, `#` or a backslash outside quotes
  is refused.
- **`ask` is a deny.** A hook cannot ask, so an unscoped `bash: ask` or `*: ask` beside scoped allows
  refuses the other commands. A scoped `ask` is still not enforced.
- **Allowlists bind file reads too.** Codex reads files through the shell, so when the hook refuses
  unmatched commands (an explicit `bash: deny` or `ask`, or `'*': deny`, beside `bash(git *)`), the
  agent can no longer `cat` a file. Scoped allows alone refuse nothing. Add the read commands the agent needs
  (`bash(rg *)`, `bash(cat *)`).
- **Gaps that remain.** The hook is a guard against accidents such as a careless
  `git reset --hard`, not a sandbox, and an agent that tries can get past it. A rule matches
  the command segment as written, so `sudo git reset --hard`, `bash -c '...'`, `$(...)`,
  subshells, `sh script.sh`, interpreters, `find -exec`, a shell fed through `write_stdin`, and
  `git -C <dir> reset --hard` are caught only if a rule matches them; an allowlist inherits
  whatever its allowed commands can do (`bash(python *)` runs anything). `apply_patch` and MCP
  calls never reach the hook, and an agent that can replace the Python interpreter or its
  standard library turns the hook off.

### Messages to a primary go through its launcher

See [Messaging](messaging.md).

`meridian spawn message` reaches a primary through a control socket its launcher serves, as it
does a spawned session. A primary started by an older build never served one: relaunch it (or
`--continue` it) to receive messages. Until then the command waits 30 seconds, then fails saying
the session has no message route. Claude primaries that publish no inbox (`--bare`, `--safe-mode`,
`--print`) still have none. A Pi primary serves its socket from the `meridian-message` extension.

### `approval: auto` uses each harness's own auto

See [Agent profile reference](reference/agent-profile.md#permissions-by-harness).

`approval: auto` (`--approval auto`) used to compile to the nearest prompt-free setting. It now
asks for the harness's own auto mode on Claude and Codex:

| Harness | Before | Now |
|---|---|---|
| Claude | `--permission-mode acceptEdits` | `--permission-mode auto` |
| Codex | `approval_policy="on-request"`, plus whatever `~/.codex/config.toml` set | `approval_policy="on-request"` and `approvals_reviewer="auto_review"`, on `codex exec` and `codex app-server` |
| Cursor, OpenCode, Pi | unchanged | unchanged |

What changes for an agent with `approval: auto`:

- **Claude.** Claude's classifier now approves or refuses the calls `acceptEdits` used to leave
  unmatched. Most calls run: edits and Bash outside the working directories, commits, pushes,
  `meridian spawn`. The classifier can refuse a call it judges risky, and a refused call is not
  retried. `deny` and `ask` rules still hold; on a scratch project a `deny` on `git revert *` and an
  `ask` on web tools both refused under `auto`. A profile that gates a tool through the mode (a
  plain `deny` or `ask` beside scoped allows of the same tool, or an unscoped `*: ask`) keeps
  `acceptEdits` or `manual`, and one with a whole-policy allowlist keeps `dontAsk`, because the
  classifier would approve what those modes refuse. The permission report names the mode it chose.
- **Claude may not offer `auto`.** Claude runs `manual` instead when the model does not support
  `auto` (`claude-haiku-4-5` is one) or the account or settings turn it off. A spawn then refuses
  every edit, command and tool the profile does not allow, and exits as succeeded. Meridian reads
  `permissionMode` from Claude's init event and adds a warning to the spawn's report when it differs
  from the launch. The launch-time permission report cannot know this, so its `approval: auto` line
  says so.
- **A confined profile gets two wider limits.** With `sandbox: workspace-write` or `read-only`,
  the classifier, not `acceptEdits`, decides an Edit or Write outside the working directories, so it
  can run. With `network: deny` or a host list, it decides WebFetch and WebSearch, which the
  network setting never covered, so they can run. Both are in the permission report's sandbox and
  network lines.
- **Codex.** A reviewer model now answers sandbox escalations, so a request to write outside
  `workspace-write` or reach the network can be approved. Before, the launch inherited the reviewer
  from the user's `~/.codex/config.toml` or the forked thread, or had none and the spawn refused the
  request. Meridian sets both values on every launch, so the result no longer depends on that file or
  thread. The reviewer's tokens do not appear in `codex exec --json` usage or in Meridian's usage
  totals. `approval: confirm` now sets `approvals_reviewer="user"`: a spawn refuses every approval
  request, even from a Codex home that sets `auto_review` or a thread forked from an `auto` one.
  Before, such a home or fork let the reviewer approve a `confirm` spawn's escalation.
  `auto_review` needs Codex 0.125.0 or later: 0.120.0 fails at launch with an unknown-variant
  config error, and 0.100.0 or older ignores the key, so no reviewer is applied.
- **`--approve-for-me` is not used.** Codex's flag refuses `--sandbox`, forces `workspace-write` and does
  not exist on `codex app-server`, so the profile's sandbox would be lost.

To keep the old Claude behavior, pass `--permission-mode acceptEdits` as a passthrough argument.

### A primary launch exits with the harness's status

See [Delegating work](spawning.md).

`meridian`, `meridian --continue`, `--fork`, `--from` and `meridian bootstrap` used to exit `0`
whenever Meridian itself ran to the end, even if the harness failed. They now exit with the
status Meridian recorded for the session:

| Harness result | Shell status |
|---|---|
| clean quit (`/exit`, Ctrl-D) | `0` |
| exits with code N | `N` |
| killed by signal N | `128+N` |
| cancelled by SIGTERM to Meridian | `143` |
| cancelled by SIGHUP to Meridian (closing terminal) | `129` |
| SIGINT reaching Meridian | `130` |
| Meridian could not record the session | nonzero |
| `--dry-run` | `0` |

On a scratch runtime with a stand-in `claude` that exits `3`, the previous build left `$?` at `0`
and this one leaves it at `3`; a stand-in that kills itself with `kill -9` gives `137`, and one that
exits cleanly still gives `0`. The text output is unchanged: `Session failed.` and the
`meridian --continue cN` hint print as before.

Stored spawn status and finalization did not change; only the process status did. A script that
runs a primary launch under `set -e`, `&&` or `||` now stops or branches on a failed harness. If it
relied on the old `0`, add `|| true` after the launch, or read the status explicitly with `rc=$?`.
`meridian session` browse re-runs `meridian --continue`, so it now returns the resumed harness's
status too.

A supervisor stop used to read as Ctrl-C: SIGTERM and SIGHUP to Meridian exited `130` and stored
`130`. They now exit and store `143` and `129`. A wrapper that treated `130` as "the user cancelled"
should also accept `143` and `129`; a spawn that Meridian cancelled has status `cancelled` whichever
number it carries. Spawns recorded earlier with `130` stay valid and read as before. A harness that
ends itself with SIGTERM also gives `143`; read the spawn's status to tell it from a cancel.

`meridian spawn cancel` sends SIGTERM, so every cancel it records is now `143`, not `130`: a live
spawn, `--force` on a live primary, and a spawn whose runner is already gone. A live spawn stored
`130` before.

A SIGINT that reaches a black-box primary (`kill -INT`, or a redirected stdin) now stores `130` and
ends `cancelled`; before, it exited `130` but stored `2` and ended `failed`. A native primary's TUI
shields SIGINT, so `kill -INT` during the TUI does nothing; outside the shield, in the seconds after
the harness exits, it is a cancel. A terminal Ctrl-C normally goes to the harness, not Meridian, so
the result is the harness's own. Once Meridian is writing the final result, a signal waits until the
write and the `spawn.finished` hooks are done; a second one at least a second later ends it at once.

This change writes no new on-disk state. Rollback has not been probed.

### JSON output no longer includes `report_path`

See [Command reference](reference/commands.md).

v0.18.0 and v0.19.x kept `report_path` in the JSON of `spawn show`, `spawn status`,
`spawn report show` and `spawn report search` while the human output stopped printing it.
v0.20.0 removes the field; the rest of each payload is unchanged. The value was the current
run's report file, or for a search hit that hit's own file, under the internal
`spawns/pN/launches/<n>/` layout.

Read a report with `meridian spawn report show pN` and find one with
`meridian spawn report search`; neither needs the path. Scripts that read the JSON should
drop the key, not build the path.

### Mars 0.27.0

See [Agents](agents.md).

Meridian pins `mars-agents==0.27.0`. Run `meridian mars sync` after upgrading, and
`meridian mars --user sync` for a user root.

The launch bundle no longer carries an agent list: `prompt_surface.inventory_prompt`
and the `# Meridian Agents` block in `system_instruction` are gone. Agents run
`meridian spawn subagents` instead, which reads `mars agents list --json`. Its rows now
report `subagents`, `model-invocable`, `native-harnesses` and `fanout`; an agent without
`mode` reports `subagent` instead of `""`; and the `mars agents` table gains an `M-INV`
column before SCOPE, so a script that reads the table by column position must shift by
one.

## 0.19.2

### Mars 0.26.2

See [Agents](agents.md).

Meridian pins `mars-agents==0.26.2`. Run `meridian mars sync` after upgrading, and
`meridian mars --user sync` for a user root.

`mars sync` and `mars upgrade` print info-level diagnostics only with `--verbose`;
the default report keeps warnings and errors. When a sync adds or moves a Codex hook
handler, the `codex-hooks-need-trust` warning now says to open Codex and run `/hooks`
to review and trust it; Codex skips the handler until then.

## 0.19.1

### Mars 0.26.1

See [Agents](agents.md).

Meridian pins `mars-agents==0.26.1`. Run `meridian mars sync` after upgrading, and
`meridian mars --user sync` for a user root.

A plugin package no longer needs a per-target `opencode.ts` for a hook it writes as
`[[hooks.<Event>]]`: the OpenCode plugin tree renders the same `mars-<name>.hooks.ts`
that sync installs. Rebuild the plugin to pick it up.

## 0.19.0

### Mars 0.26.0

See [Agents](agents.md).

Meridian pins `mars-agents==0.26.1`, up from 0.24.1, so 0.25.0 and 0.26.0 arrive
together. Run `meridian mars sync` after upgrading, and `meridian mars --user sync`
for a user root.

#### Package hooks are portable

A package writes a hook once in `hook.toml` as `[[hooks.<Event>]]` and Mars renders it
for Claude, Codex, OpenCode and Pi. The per-target native file is now named with
`native-hook`; the old `fragment` key still works for one release and warns
`hook-fragment-deprecated`. Sync reports what a target cannot render
(`hook-event-skipped`, `hook-answer-unsupported`), and Codex asks you to review new or
moved handlers in `/hooks` once. A plugin package that moves an `opencode.ts` fragment
into `[hooks]` lost it in the OpenCode plugin tree until 0.26.1; see
[Mars 0.26.1](#mars-0261).

#### State written by Mars 0.23 and earlier is not migrated

Mars 0.25 removed the migration. It drops records it cannot interpret with a warning
and deletes nothing.

#### Renamed diagnostics

`hook-fragment-*` is now `hook-native-*`, `plugin-hook-fragment-dropped` is
`plugin-native-hook-dropped`, and `hook.fragment-*` is `hook.native-hook-*`.

Mars's [0.25.0](https://github.com/haowjy/mars-agents/releases/tag/v0.25.0) and
[0.26.0](https://github.com/haowjy/mars-agents/releases/tag/v0.26.0) release notes
list the rest.

## 0.18.0

### A continue keeps the spawn ID

See [Delegating work](spawning.md).

`--continue pN`, `--continue cN` and the session browser now keep the spawn's ID: the
continued conversation is still `pN`, `MERIDIAN_SPAWN_ID` stays `pN`, and children started
after a continue record `pN` as their parent. `--fork` and `--from` still create a new spawn.
`spawn show pN`, `spawn wait pN` and `spawn report show pN` show the latest run; a wait that
started during an earlier run still returns that run's result. Continuing a spawn from another
spawn moves it under the caller, and a spawn cannot be continued from one of its own
descendants.

A spawn can be continued only while no run of it is live. A second terminal continuing the same
spawn is refused before anything is written: "pN is still running", or "pN is being continued
or repaired" while the first continue is still starting. Do not retry the second message; wait
for the first run to end.

A continue may change the model (`-m`: the run and `spawn show` use the new one), `--work` and
`--desc` (they replace the spawn's own; left out, they are kept). A primary continue still
refuses `--skills`, `--task-dir` and passthrough arguments. It accepts approval (`--yolo`), sandbox,
network, effort and autocompact, and now applies them to that run and keeps them as the spawn's
policy for later continues (`--sandbox` alone also resets the network, as a fresh launch does,
unless the network was set explicitly); earlier builds accepted them and ignored them.
A child continue (`spawn --continue`) refuses skills, approval, sandbox, network, effort,
autocompact, `--env`, `--task-dir` and passthrough arguments; it no longer refuses `--work`. Use
`--fork-fresh` to change what a continue refuses.

**What changed**

- Each run writes its files into its own directory under `spawns/pN/`. Use
  `meridian spawn report show pN` and `meridian spawn show pN` instead of building paths.
  The human output of `spawn show`, `spawn status`, `spawn report show`, `spawn report search`
  and `spawn wait` no longer prints a report path (the `spawn wait` table drops its `report`
  column). `report_path` stayed in the JSON of `spawn show`, `spawn status`,
  `spawn report show` and `spawn report search` (the current run's report; a search hit's own
  file) until v0.20.0 removed it (see
  [JSON output no longer includes `report_path`](#json-output-no-longer-includes-report_path)).
  `log_path` was never in the JSON.
  A run that wrote no report shows none; it never shows an earlier run's.
- An earlier run's report is still reachable: `spawn report search` looks in every run's
  report and names the spawn by ID, and `meridian session log pN` reads the conversation.
- Hooks: a continue fires `spawn.started` and later `spawn.finished` for the same spawn ID,
  not `spawn.created` for a new one. `spawn.finished` fires once per run, with a different
  `event_id` each time.
- Cost, tokens and duration are totals across every run of the spawn. A continue no longer
  restarts them. A spawn created before v0.18.0 counts the conversation's earlier usage again on
  its first continue: the harness reports the whole conversation's usage, and the older
  record kept no running total to subtract.
- Continuing a chat whose spawn chain began before the upgrade (`p5`, continued as `p6`,
  continued as `p9`) reopens the chat's newest spawn: `meridian --continue p5` prints
  "p5's conversation continues as p9". It refuses when that would change the newest spawn's
  parent or kind; continue it by its ID, or use `--fork`.
- `meridian --continue cN` on a chat that belongs to a child spawn is refused ("cN is child
  pN's conversation; `meridian --continue pN` makes it a primary"). Before v0.18.0 it started
  a new primary in that chat. `meridian --continue pN` makes the child a primary with the same
  ID.
- A spawn that ended without recording an outcome (killed, or its terminal closed) is
  recorded as `crashed` by the next continue, which also stops what it left running,
  including a managed primary's backend and TUI.
- `--dry-run` still reports without writing or stopping anything.

**Mixed versions.** Before running v0.18.0, update every worktree and install that shares this
project's runtime to v0.17.5 or later. Builds older than
v0.17.5 stop listing spawns and stop launching primaries once v0.18.0 has written a spawn.
v0.17.x builds refuse the spawns v0.18.0 created or continued, refuse prune and archive while
those exist, and may show a child's result a second time: an older build re-delivers a result
v0.18.0 already consumed, and never loses one. Spawns that an older build archives are not in
the v0.18.0 index until you run `meridian session index rebuild`.

**Pi.** Restart long-lived Pi sessions after upgrading. A Pi session started before the upgrade
can hide an earlier run's result after a continue, and marks it delivered without showing it.

### New spawns start running

See [Delegating work](spawning.md).

A new spawn is `running` from the moment it exists. It no longer shows `queued` before its
runner starts or `finalizing` while it writes its outcome. v0.20.0 removes the
`--status queued`, `--status finalizing` and `--view queued` filters: they now fail as
unsupported. Rows written by older builds keep those statuses.

## 0.17.1

### Chat and session references

See [Delegating work](spawning.md).

Every command that takes a reference now resolves it through one rule, so a chat ID, a
spawn ID and a raw harness session ID mean the same thing everywhere.

- Every spawn command (`show`, `status`, `children`, `wait`, `cancel`, `done`, `rearm`,
  `report`, `message`) takes a spawn ID, a chat ID or a raw harness session ID. A chat or
  raw ID names the run live in that chat now (a native `/resume` takeover, followed on a
  best-effort basis), else the spawn that ran it. A chat ID never means a child that
  chat launched. `cancel` on a primary still needs `--force`.
- A ref shaped `p<digits>` or `c<digits>` is always a Meridian spawn or chat. One that
  names nothing fails with a single not-found error (`Chat 'c99999' not found`) instead
  of falling through to the harness as an untracked session ID. Any other value is
  treated as a native session ID; only one with no Meridian record resumes untracked, and
  only through primary `--continue`/`--fork` and spawn `--fork`. Spawn `--continue`
  requires retained spawn metadata and refuses it.
- A raw harness session ID names the chat of the newest generation that has a native
  session key, else the newest generation. Resume and read share this rule. Before, it
  named the lowest-numbered chat, so `session log <id>` on a session recorded under two
  chats now reads the newer one. An ID recorded under two native stores (or
  two harnesses) is refused as ambiguous; pass the chat ID instead.
- `--continue`, `--fork`, `--fork-fresh`, `session log`/`export`/`search` and
  `session repair` accept `@latest`, `@last-failed` and `@last-completed`, as the
  spawn commands and `--from` do. `spawn message` refuses them. `session repair` also
  accepts a raw harness session ID.
- `--from cN` names chat `cN`'s own transcript, and `--from pN` the spawn's current chat,
  not its entry chat. A conversation that ran `/clear` is in a new chat, so a handoff
  passes the run's own spawn ID (`--from p123`; `meridian task-dir --json` prints it as
  `spawn_id`) to follow the current chat; a chat ID there reads the transcript
  from before the `/clear`.
- A message's reply command names the sender's current chat, so it still reaches a
  primary after a `/clear`. The old chat ID still names the run in `spawn show` and
  `cancel`, but `spawn message` refuses it.
- `--continue` on a chat a live run still holds fails within about two seconds, naming
  the holder (`Chat c1 is held by pid 4242; continue after it exits, or --fork c1`);
  continue after it exits, or `--fork` the chat. It used to wait on the lock. A
  continue's run becomes the chat's owner only when its session starts; until then
  `spawn show`, `wait`, `cancel` and `message` by chat ID name the previous run. See
  [Troubleshooting](troubleshooting.md).

`meridian [-C REPO] spawn message REF` accepts a chat ID and reaches the session
running in that chat now; `-C` addresses a session in another project. Chat and spawn
IDs count per project.

`--spawn-id` on `spawn message` was removed in v0.20.0; pass the ref positionally instead.

## 0.17.0

### Removed hook names and keys

See [Hooks](hooks.md).

Hook config that the event-name migration deprecated is now rejected. `meridian hooks
check` and `hooks list` report each row as invalid, naming the replacement; runtime
dispatch drops invalid rows and keeps the valid ones.

| Rejected | Use instead |
| --- | --- |
| `event = "spawn.start"`, `"spawn.running"` | `spawn.started` |
| `event = "spawn.finalized"` | `spawn.finished` |
| `event = "work.start"`, `"work.started"` | `work.activated` |
| `event = "session.responded"` | `notify.your_turn` |
| `event = "session.cache_expiring"` | `notify.cache_expiring` |
| `failure_policy` | delete it; hook failures always continue |
| `when.status = ["skipped"]` | delete the value; it never matched |
| `when.status` on an event other than `spawn.finished`, or `when.agent` / `when.kind` on a work event | delete the condition, or move the row to an event that supplies it |

A row that used to run under an old name received that name in `event_name` and
`MERIDIAN_HOOK_EVENT`; after you rename it, it receives the new name, so update scripts
that compare against the old one. Rows named `spawn.start` or `work.start` never fired
before the window opened, and will start firing once renamed. `hooks list` no longer
shows a `deprecated` status. See [Hook event names](#hook-event-names) for the
original rename.

### Spawn file listing removed

See [Command reference](reference/commands.md).

`meridian spawn files` is removed. It never listed anything. Delete it from scripts,
including `meridian spawn files <id> | xargs git add`; stage changes with `git add`.

### Session browse `--include-archives` removed

See [Command reference](reference/commands.md).

`meridian session browse --include-archives` is removed; passing it is now an unknown
option error. It had no effect. Use `--status archived`, or Status: Archived in the
picker.

### Codex `network_access` native config removed

See [Agent profile reference](reference/agent-profile.md#permissions-by-harness).

`harness-overrides.codex.sandbox_workspace_write.network_access` is a Meridian-owned key.
It used to override the network value Meridian projected, with a deprecation warning. A
fresh Codex launch whose profile sets it now fails with a config error naming the `network`
field. A continued session that an older build recorded with the key runs under its stored
`network`; the key is dropped. Replace the override with `network:` in
the profile (see [agent profiles](reference/agent-profile.md)).

### Mars 0.24.1

See [Agents](agents.md).

Meridian pins `mars-agents==0.24.1`, up from 0.23.4. Run `meridian mars sync` after upgrading
(and `meridian mars --user sync` for a user root).

#### MCP servers move to the files harnesses read

Mars now writes MCP servers where each harness reads them: Claude in the project's `.mcp.json`,
Codex in `.codex/config.toml`, and Pi in `.pi/mcp.json`. It no longer writes `.claude/.mcp.json`
or `.codex/codex_mcp.json`, which neither harness read; the next `meridian mars sync` removes
Mars's entries from them and deletes a file only if that leaves it empty. Meridian itself
passes no MCP flags, so a spawn sees the servers its harness finds from its working directory.

- Claude asks you to approve a project `.mcp.json` server the first time you run `claude` there.
- A spawn launched with `--task-dir` sees `.mcp.json` only if the checkout has it: commit the
  file, or run `meridian mars sync` in that checkout.
- A server that ships its own files (`${MARS_MCP_DIR}`) is written with an absolute path, so a
  committed `.mcp.json` shows per-machine diffs.
- Mars keeps a same-named MCP entry it did not write and warns; `meridian mars sync --force`
  adopts it. Remote servers (`url`, `headers`) are supported in `mcp.toml`.

#### Selection and diagnostics

- A skill's own `skills:` frontmatter no longer pulls other skills; an agent's `skills` still do.
- `meridian mars outdated` fails when the dependency graph cannot resolve, and
  `meridian doctor` reports that as `updates_check_failed`. A dependency overridden by
  `mars.local.toml` shows `?` and is not counted as an available update.
- Diagnostic codes renamed: `mcp-invalid-name` is `mcp.name-invalid`,
  `plugin-codex-mcp-env-rename` is `mcp-lossy`; `import.mcp-not-converted` is gone.
- Hook config files (`.claude/settings.local.json`, `.codex/hooks.json`, `.cursor/hooks.json`)
  are written through symlinks, keep their permissions and key order, and end with a newline.

Mars's [0.24.0](https://github.com/haowjy/mars-agents/releases/tag/v0.24.0) and
[0.24.1](https://github.com/haowjy/mars-agents/releases/tag/v0.24.1) release notes list the rest.

### Mars 0.23.4

See [Agents](agents.md).

Meridian pins `mars-agents==0.23.4`, up from 0.20.2. Two profile keys moved
(`resident-rearm-budget` and `meridian-capabilities`), and three changes may alter what you
get without an edit: a user `config.toml` now applies keys it once ignored, narrowed
dependencies contribute MCP servers, and a direct dependency's default-visibility MCP servers
now register. The rest needs nothing from you.

**After upgrading, run `meridian mars sync`** (and `meridian mars --user sync` if you use a user
root). Launches do not sync, so until you do, installed profiles keep the old top-level keys,
which Meridian no longer reads, and their settings are ignored without a message.

#### If your profiles set `resident-rearm-budget` or `meridian-capabilities`

Both keys moved under the `harness-overrides.meridian-cli` block, as
`harness-overrides.meridian-cli.resident-rearm-budget` and `harness-overrides.meridian-cli.capabilities`.
Meridian reads only the new location. `meridian-cli` is a reserved consumer namespace, like
`meridian-flow` (Meridian Flow's):
Mars keeps the block in the installed profile, raises no `unknown harness override` warning for
it, and never writes it to a harness file.

What happens to an old top-level key depends on where the profile comes from:

| Profile source | `meridian mars sync` | Launch |
|---|---|---|
| `.mars-src/` or `~/.meridian/mars/.mars-src/` (`--user`), no `[package] schema` | exit 0, warns ``authored `.mars-src` content uses the pre-v1 format (1 file to upgrade); run `mars migrate` `` | Works: sync moves the keys in the installed copy, so the budget and `spawn: false` apply. The file in `.mars-src/` keeps the old keys |
| Dependency without `schema` (a pre-v1 package) | exit 0, warns ``package `<name>` uses the pre-v1 format (N files to upgrade); run `mars migrate` in its repository`` | Works, as above |
| Dependency declaring `[package] schema = 1`, new | `meridian mars add` exits 2 and adds nothing: ``[field.removed] <name>: agents/<file>.md: `resident-rearm-budget` was removed; move it under `harness-overrides.meridian-cli.resident-rearm-budget` `` | The dependency is not installed |
| Dependency declaring `[package] schema = 1`, already installed under Mars 0.20.2 | The same `field.removed` error, exit 2, for the whole project: nothing updates, including other dependencies and `.mars-src/` items | The installed copy keeps the old keys, so its budget and `spawn: false` are lost silently until you fix it |

The warning in the first two rows repeats on every sync until the source is migrated. For the
last row, upgrade the dependency to a release that migrated, override it with a migrated copy,
or ask its maintainer to run `mars migrate`. A project that is itself a `schema = 1` package
(it has its own `agents/` directory) hits the same error; run `meridian mars migrate` in it.

`meridian mars migrate` moves both keys, values and order unchanged, in every row above
(`meridian mars migrate --check` lists the edit and exits 1; add `--user` for `~/.meridian/mars`).
On a schema 1 package it also adds `requires-mars = ">=0.20.0"` when none is declared; a
package that relies on these settings should declare `requires-mars = ">=0.22.0"` instead,
because Mars 0.20.2 only warns about the `meridian-cli` block and older Meridian never reads it. If a
profile already sets one of these keys under `harness-overrides.meridian-cli`, that value wins and the
top-level twin is dropped with a note; the keys it does not set move over. Package authors: Mars's
migration guide (Mars's `config/migrating-to-schema-v1.md`, in the docs folder `meridian mars -h` prints)
lists what the migration changes.

**Renamed namespace.** Mars 0.22.0 reports a
`harness-overrides.meridian` block (and `harness-overrides.flow`, now `meridian-flow`) as
``[field.removed] ... `harness-overrides.meridian` was renamed; use `harness-overrides.meridian-cli` ``.
Meridian reads only `meridian-cli`, so a profile still using `meridian` loses its
`resident-rearm-budget` and `capabilities` (including `spawn: false`) without a message
until the block is renamed. `meridian mars migrate` renames it in place, in schema 1 files too.
If the profile already has both blocks, they merge key by key: a key only the old block sets moves
over, and where both set a key the `meridian-cli` value wins and the old one is dropped with a note
(`field.restriction-lost` for a `capabilities` entry).

#### MCP servers and hooks

- A dependency narrowed by an include filter (`agents`, `skills`, `only_skills`, `only_agents`)
  now contributes its MCP servers; before, sync silently dropped them. A newly visible server
  replaces a hand-written entry with the same name in that target's MCP config, so rename your
  entry if you want to keep it.
- `${MARS_MCP_DIR}` in an MCP server's `command` or `args` names that server's own `mcp/<name>/`
  files, which sync installs beside each target that writes MCP config.
- Unmanaged content at `<target>/hooks/<name>/` no longer fails sync. It warns, stays untouched,
  and withholds that target's hook entry; `meridian mars sync --force` adopts and overwrites it.

#### User `config.toml` now applies (Mars 0.23.3)

The user `config.toml` (`$MARS_CONFIG_DIR/config.toml`, else the platform `mars/config.toml`)
now accepts the same `[settings]`, `[models]`, `[agents]` and `[skills]` sections as
`mars.local.toml`, so one file can replace per-project copies. Precedence, lowest to highest:
user `config.toml` < `mars.toml` < `mars.local.toml` < CLI. `[overrides]` is rejected there
with an error pointing to the project's `mars.local.toml`.

A key that Mars once ignored with a warning, such as `default_model` under `[settings]`, now
takes effect. If your user `config.toml` holds a stale value of that kind, it starts applying
after the upgrade; remove or fix it. Unknown keys no longer warn, as in `mars.local.toml`.

#### Default-visibility MCP servers register (Mars 0.23.4)

A direct dependency's MCP servers with the default `local` visibility are now registered for
its consumer; before, only `exported` servers were. After `meridian mars sync`, every
default-visibility server from a direct dependency appears in your MCP config, and one with the
same name as a hand-written entry replaces it, so rename your entry to keep it. Transitive
dependencies still contribute only `exported` servers.

Smaller fixes: `mars check` reads dependency model aliases from `mars.lock` (0.23.2) and Claude
plugin import link warnings are accurate (0.23.1); `mars build plugin` registers agents in the
OpenCode plugin (0.23.0, package authors only).

Mars's docs also stopped describing `.agents/` as a default target: with nothing linked, sync
writes only to `.mars/`, and `meridian mars link DIR` adds a target. Meridian never depended on
`.agents/`. The MCP filter fix landed in Mars 0.20.5, and `${MARS_MCP_DIR}` and the hooks change
in 0.20.4. Mars's [0.20.3 through 0.23.4](https://github.com/meridian-flow/mars-agents/blob/main/CHANGELOG.md)
changelog lists the rest, including plugin-build fixes that affect only package authors.

### Mars 0.22.0 moves two profile keys

See [Agent profile reference](reference/agent-profile.md).

Meridian reads a profile's `resident-rearm-budget` and capabilities only from the `meridian-cli:`
block. Mars 0.22.0 moves the old top-level `resident-rearm-budget` and `meridian-capabilities`
keys into it in the installed copy of a pre-v1 profile and rejects them in a `schema = 1`
package; `meridian mars migrate` rewrites the source. See [Mars 0.23.4](#mars-0234).

## 0.16.0

### Per-chat work and checkout links

See [Organizing work](work.md).

Each live session, primary or spawned, now reaches its work directory and source
checkout through two symlinks under the runtime root: `sessions/<chat>/work`
(`MERIDIAN_ACTIVE_WORK_DIR`) and `sessions/<chat>/task` (`MERIDIAN_TASK_DIR`). Both
follow the commands that move their target, and both survive a Claude `/clear` or
`/resume`. A spawned agent's links belong to its own chat, so its environment no
longer names the parent's directory; a primary names its links in the system prompt
and a spawn names them in its `# Meridian run` user turn.

A `--task-dir` given to a launch, a launch from a directory outside the project, and
a pin the launching execution passed on are now recorded on the execution itself, so a
later `work done`, `work rename`, `work switch` or `meridian task-dir` keeps that
checkout instead of resetting the link to the project root. `meridian task-dir clear`
returns the execution to its work item's checkout. A checkout an execution only
followed from its item or the project root is not pinned, so a child of such an
execution follows `work task-dir` and `work switch` too.

`work done` now moves an item's directory to the archive at once and writes no
session state; the item's own links follow the directory, and every session attached
to it follows them. A running spawn keeps writing through its link and its writes
land in the archive; a primary attached to the item keeps it. There is no deferred
move and no startup sweep, so `work done` no longer reports spawns that hold the
directory. `work rename` moves live executions onto the new name; a chat that ended
keeps its old name, so `--from` on it warns and creates nothing. Each item's links
are created by its first write or by the first session that attaches to it, and
`meridian doctor` republishes all of them.

A spawn launched by an older build and still running across the upgrade holds the old
concrete path, so it may recreate that directory after `work done` moves the item. A
later `work done` or `work reopen` refuses when both locations exist and names both;
reconcile them by hand. If a permission rule pins the real work-item or checkout path,
grant `sessions/<chat>/` instead, because harness path rules do not follow symlinks.

## 0.15.0

### Mars 0.20.0 (schema v1)

See [Agents](agents.md).

Meridian 0.15.0 pinned `mars-agents==0.20.2`, up from 0.18.4. Mars 0.20 reads and writes schema v1,
and it carries 0.19.0's changes too, which the old pin skipped. Mars documents the format
(schema v1 (Mars's `config/schema-v1.md`, in the docs folder `meridian mars -h` prints),
migrating a package (Mars's `config/migrating-to-schema-v1.md`, in the docs folder `meridian mars -h` prints))
and each change in its [0.20.2](https://github.com/meridian-flow/mars-agents/releases/tag/v0.20.2),
[0.20.1](https://github.com/meridian-flow/mars-agents/releases/tag/v0.20.1), [0.20.0](https://github.com/meridian-flow/mars-agents/releases/tag/v0.20.0)
and [0.19.0](https://github.com/meridian-flow/mars-agents/releases/tag/v0.19.0) release notes.
This section lists what a Meridian user does about them, grouped by what you are editing.

#### Right after installing

Run `meridian mars sync` once. Sync rewrites installed `.mars/` content as schema v1.

- Until it runs, launches keep working: Mars upgrades installed pre-v1 profiles and skills in
  memory the way sync would (`approval: yolo` reads as `never`; a skill's `type` as
  `metadata.type`), and drops what schema v1 removed, such as a profile's `autocompact`.
- A `meridian mars sync --frozen` (CI, scripts) fails with `frozen violation: lock file would
  change but --frozen is set` until a plain sync has run, because the rewrite changes the
  checksums of packages authored before schema v1. Run `meridian mars sync` once and commit
  `mars.lock`; `--frozen` passes after that.
- Sync warns ``package `<name>` uses the pre-v1 format (N files to upgrade); run `mars migrate`
  in its repository`` on every run for each such dependency. It installs and works; only its
  maintainer clears the warning.

#### If you write `mars.toml` overlays

Mars checks `[agents.<name>]` overlays when `mars.toml` loads. A bad value fails every
`meridian mars` command and every launch, not only sync.
Mars's overlay reference (`config/mars-toml.md`, in the docs folder `meridian mars -h` prints)
lists the accepted keys.

| You have | Mars 0.20.0 does | Change it to |
|---|---|---|
| `[agents.X] approval = "yolo"` | load error: `` `approval` has invalid value `yolo`; allowed: default, auto, confirm, never `` | `approval = "never"` |
| `autocompact`, `autocompact_pct` or `harness` in a `[[agents.X.model-policies]]` `override` | load error: `` model policy override `autocompact` has invalid value `` or `` unknown model policy override `harness` `` | Delete it. An override sets only `effort`, `sandbox`, `approval` and `network`. Set `harness` on the profile or the `[models.<alias>]` entry, and compaction as below |
| `autocompact` or `autocompact_pct` directly in `[agents.X]`, or a `[skills.X.tools]` table | warning `` is no longer read and is ignored ``; nothing applies | Delete it |
| An invalid `effort`, `sandbox`, `approval` or `network` in `[agents.X]` | load error | Fix the value |

Meridian's own spellings keep working: `--approval yolo`, `--yolo` and `MERIDIAN_APPROVAL=yolo`
run as `never`. Only `mars.toml` and profile files lost `yolo`.

Mars now takes compaction only from the model alias. Set `autocompact` or `autocompact_pct` under
`[models.<alias>]` in `mars.toml` (see Mars's
`[models]` reference (`config/mars-toml.md`, in the docs folder `meridian mars -h` prints)),
so it applies to every launch that uses the alias, or set `primary.autocompact` /
`primary.autocompact_pct` in `meridian.toml` for the primary session only. An alias that sets
its own value wins over `primary.autocompact`.

#### If you write profiles or skills

Pre-v1 content in `.mars-src/` is upgraded in memory on every sync, with one warning:
``authored `.mars-src` content uses the pre-v1 format (N files to upgrade); run `mars migrate` ``.
`meridian mars migrate` rewrites the files once and names each key it deletes
(`meridian mars migrate --check` lists the changes and exits 1 if there are any). Run it from a
project, or add `--user` for the profiles in `~/.meridian/mars`; outside a project, `migrate`
without `--user` is refused, and `--check` still runs.
In a project whose `mars.toml` declares `[package]`, `migrate` rewrites the package's own
`agents/` and `skills/` and leaves `.mars-src/` alone; edit those files by hand.

- **Renamed or converted, behaviour kept:** `disallowed-tools` becomes `deny` entries in
  `tools`; a `tools` list becomes a map; `model_invocable` and `network_allow` take their
  hyphenated spellings; `approval: yolo` becomes `never`; a skill's `type` becomes
  `metadata.type` and `when_to_use` is appended to `description`.
- **Deleted, behaviour lost:** a profile's `autocompact` and `autocompact_pct`; `autocompact`,
  `autocompact_pct` and `harness` in a `model-policies` override; `fanout`, `models` and
  `mcp-tools`; a skill's `tools`, `allowed-tools` and `disallowed-tools`. Sync alone drops them
  without naming them, so run `migrate` and restore what you still want: compaction on
  `[models.<alias>]`, fan-out candidates in
  [`[settings.meridian.fanout]`](reference/configuration.md#fan-out-agent-routing), MCP grants as
  `mcp(server): allow` entries in `tools`.
- **Moved:** `resident-rearm-budget` and `meridian-capabilities` now live under
  `harness-overrides.meridian-cli`. See [Mars 0.23.4](#mars-0234).

A package you publish with `[package] schema = 1` is read strictly: a removed key fails sync with
exit 2 and changes nothing. `mars migrate` also adds `requires-mars = ">=0.20.0"` to a package
that declares no requirement, and `meridian mars check` warns when a `schema = 1` package has no
requirement or one that allows an older Mars. Package maintainers: see Mars's
migration guide (Mars's `config/migrating-to-schema-v1.md`, in the docs folder `meridian mars -h` prints).

#### If you depend on packages

- A marketplace dependency with several plugins and no `plugin` key now fails sync with
  `` `<name>` is a marketplace with these plugins ``; before, every plugin installed. Name each
  plugin you want: `meridian mars add <marketplace> --plugin <name>`, or `plugin = "<name>"` on
  the dependency entry.
- A file symlink inside a skill or profile that points outside its package (in `.mars-src/` or a
  path dependency) now fails sync with ``authored package entry escapes package root``; before,
  Mars copied the target. Copy the file into the package. A symlink that stays inside the package
  works.
- Mars 0.20.0 and 0.20.1 refused `mars check <path> --root <dir>`, which is how
  `meridian mars check <path>` reaches Mars, and failed to sync a dependency without a
  `mars.toml` whose `skills/` directory holds a stray file such as `__init__.py` or `README.md`
  (`Not a directory`). Mars 0.20.2 and later fix both; they behave as they did on
  0.18.4 and need nothing from you.
- Mars 0.19.0 orders hooks by shortest dependency depth, which changes the order only when a
  direct dependency is also reached transitively; Codex may ask you to re-trust moved hooks once
  (`/hooks`). It also moves Mars-owned `mcpServers` entries in an `.opencode` target to OpenCode's
  native `mcp` key on the next sync. Mars's 0.19.0 release notes describe both.

#### Policy that changes at launch

- **`effort: max` now runs at `max`.** Mars 0.18.4 capped `max` to `xhigh` before Meridian saw
  it, so a profile or `mars.toml` overlay that said `max` ran at `xhigh` on every harness. Mars
  0.20 passes `max` through: Claude receives `--effort max`, Codex `model_reasoning_effort="max"`
  and Pi `--thinking max`. Those launches now run higher, which costs more and runs slower. Set
  `xhigh` to keep the old behaviour.
- Mars gained `effort: none` (reasoning off). Meridian lowers it per harness: Claude receives no
  `--effort` and keeps thinking, because current Claude models cannot turn thinking off (the
  dry-run says so); Codex receives
  `model_reasoning_effort="none"`; Pi receives `--thinking off`. OpenCode applies no effort.
  `--dry-run` reports a launch that omits the flag. See
  [Effort by harness](reference/agent-profile.md#effort-by-harness).
- **Per-model rules in a profile now apply.** A matching `model-policies` rule's `override`
  beats the profile's top-level value for `effort`, `sandbox`, `approval` and `network`. Under
  Mars 0.19 and earlier the top-level value won, so a profile that set `effort` never ran its
  own per-model `effort` rule; that was a bug, and schema v1 fixes it. A rule in a `mars.toml`
  overlay (`[[agents.<name>.model-policies]]`) already beat the top-level value and still does.
  A profile with `effort: max` and a `deepseek` rule at `high` ran at `xhigh` under Mars 0.18.4
  and runs at `high` now, and one with a `sonnet` rule at `medium` runs at `medium`. A profile
  with `approval: never` and a matching rule at `confirm` now launches at `confirm`, which makes
  a headless spawn refuse its tool calls. Delete the rule's override to keep the top-level
  value.
- **Packaged profiles change their effort.** Their per-model rules were written for the rule
  winning, and now they do. Only `effort` moves: no packaged rule sets `approval`, `sandbox` or
  `network`. Checked against `meridian-dev-workflow` 0.15.16, `meridian-base` 0.12.1 and
  `creative-writing-skills` 0.5.19:

  | Profile | Ran at | Runs at now |
  |---|---|---|
  | `coder` | `xhigh` (top-level `max`) | `high` on deepseek and luna; `medium` on sonnet, opus and sol |
  | `tech-lead` | `medium` | `xhigh` on grok; `high` on deepseek and astra |
  | `reviewer` | `medium` | `high` on grok, deepseek and luna |
  | `explorer` | `medium` | `low` on deepseek and sonnet |
  | `continuity-checker`, `critic`, `editor`, `style-creator` | `high` | `low` on deepseek |

  The list is not complete; `meridian spawn -a <profile> --model <alias> --dry-run` shows the
  effort a launch resolves to. Other packages with a top-level `effort` and a matching rule change
  the same way.

#### Rolling back

Rollback works. Install the previous Meridian, which pins Mars 0.18.4, and run
`meridian mars sync` once, then commit the `mars.lock` it writes. With a dependency authored
before schema v1, a `--frozen` sync fails first, the same way it does after the upgrade. Mars
0.18.4 reads the schema v1 content this release leaves behind: packages that declare
`schema = 1`, and `.mars-src/` files you ran `migrate` on. Checked with the previous Meridian
release and Mars 0.18.4 against projects last synced by this build.

- A skill whose type lives in `metadata.type` reports the type `reference` again, because
  Mars 0.18.4 reads only a top-level `type`.
- Keys `meridian mars migrate` deleted stay deleted; restore them from version control.
- Per-model `effort` rules stop applying again: a profile's top-level `effort` wins over its
  `model-policies`, as it did under Mars 0.18.4.
- `.mars/provided.lock` and the `.mars/skills/*__meridian` folders stay on disk and the old
  build ignores them. `.mars/` is rebuildable, so deleting it and syncing also works.

## 0.14.8

### Spawn message rename

See [Delegating work](spawning.md).

`meridian spawn inject` is now `meridian spawn message`. v0.20.0 removed the old
spelling; scripts must use `spawn message`. Each message also opens with a `[Meridian]`
line naming the sending spawn and chat and, when the sender can receive one, the
`meridian spawn message <sender chat ID>` command that answers it, with
`-C <sender project root>` when the sender is in another project. Anything that parses the
delivered text sees that line first; the text you sent follows a blank line.

## 0.14.3

### Meridian-owned operational skills

See [Agents](agents.md).

Guidance whose subject is Meridian itself now ships with the CLI instead of a
prompt package. Every agent sees short triggers for `sessions__meridian` and
`md-validation__meridian` (the `kg` and `mermaid` validators' mechanics); profiles
declaring `mode: primary` also see `escalation__meridian`, `handoff__meridian`,
`messaging__meridian`, `notify__meridian`, `prompt-authoring__meridian`, and
`work__meridian`. The `name__meridian` suffix follows
Mars's `name__source` collision spelling, and every bundled skill uses it so a
skill does not change names between profiles. The agent reads applicable guidance
on demand with `meridian skills NAME`.
`meridian skills NAME RESOURCE-PATH` reads a referenced resource, and
`meridian skills list` prints the catalog (`--json` returns name/description
objects). These binary-owned skills include the concrete Meridian commands and
flags that version with the CLI; the short injected rows remain pointers.

Remove package copies of these Meridian-specific skills from agent profiles as
their package release makes them obsolete. Package skills remain unchanged:
`load`, `available`, and `--skills` still use the harness's native skill
mechanism. The injected capability rows continue to name the actual Meridian
commands; the bundled skills carry the situational judgment rather than
duplicating it in every system prompt.

The capability rows and resolved directory facts are rendered together at bind
time. Only spawn-capable profiles receive delegation rows and the
`meridian work path` platform grant used to prepare prompt files.

## 0.14.1

### Child guardrail follows the harness

See [Agent profile reference](reference/agent-profile.md#permissions-by-harness).

The child-spawn guardrail compares the sandbox and network each harness actually enforces,
on both the caller's and the child's side.

| Harness | `read-only` runs as | `workspace-write` runs as | Shell network |
|---|---|---|---|
| Claude, Codex | `read-only` | `workspace-write` | enforced |
| Cursor | `workspace-write` (its sandbox still allows workspace writes) | `danger-full-access` | open |
| OpenCode, Pi | `danger-full-access` | `danger-full-access` | open |

- A caller whose harness runs it as `danger-full-access` (OpenCode, Pi, or a Cursor
  `workspace-write` profile) has no floor: it can launch any child.
- A child is compared by what its harness runs. A sandboxed caller is refused a `read-only`
  explorer routed to Pi, with a message naming the harness. This previously passed,
  although nothing confined the child.

If a sandboxed caller's subagent routes to one of those harnesses by default, pass
`--harness claude`/`--harness codex` or a model that routes there, or change the child
profile's model.

## 0.14.0

### Shell network policy defaults

See [Agent profile reference](reference/agent-profile.md#permissions-by-harness).

Agent profiles can set `network: allow`, `network: deny`, or `network: allowlist` to control
connections made by shell commands, including public internet access, host services, and
local sockets. Built-in web tools remain controlled separately by `tools: web`.

`allowlist` permits the `network-allow` host set, less the `network-deny` set. `allow` may
also carry denies. Exact hosts, IP addresses, `*.x` (subdomains only), and `**.x` (apex plus
subdomains) are accepted. Plain host lists add across config/profile/overlay/CLI layers,
while an allowed `{replace: [...]}` clears lower entries; denies win. An empty allowlist
fails closed to `deny`. See Mars's network profile reference (`config/agent-profiles.md`, in the docs folder `meridian mars -h` prints)
for full merge and replacement rules.

When `network` is omitted, it follows the profile sandbox:

- `read-only` and `workspace-write` project deny, exactly as if the profile authored
  `network: deny`;
- `danger-full-access` stays online; and
- an omitted or `default` sandbox stays at the harness's native behavior.

Sandboxed profiles therefore stay offline unless they opt in. To give one shell network,
set:

```yaml
sandbox: workspace-write
network: allowlist
network-allow: [github.com, "*.github.com"]
network-deny: [uploads.github.com]
```

For one launch, `meridian`, `meridian spawn`, and `meridian bootstrap` accept
`--network allow|deny|allowlist` plus repeatable `--network-allow HOST` and
`--network-deny HOST`. The host flags add to the lower-layer sets. `meridian spawn
--continue` rejects network and sandbox overrides. Primary `meridian --continue` replays
the stored network and sandbox policy, ignoring new values for either; a fork recomposes
policy with the new flags.

`[primary] sandbox = "read-only"` or `"workspace-write"` in `meridian.toml` now also takes
the primary shell offline when the network mode is unset. Set the network in Mars config or
pass `--network allow` (or an allowlist) to opt in.

Claude now projects `sandbox.network.strictAllowlist: true` for an omitted network under a
constrained sandbox. In particular, sandboxed launches using `approval: never` (or the old
`yolo` spelling) that reached the network when Claude received no network keys are now
blocked. Codex projects `sandbox_workspace_write.network_access=false`; this overrides a
user `config.toml` value of `true` unless the profile explicitly sets `network: allow`.
Continued sessions with an older launch-policy snapshot and no network value follow the same
sandbox-derived default.

Codex `workspace-write` uses its network proxy for finite allowlists and `allow` with
denies. Local services remain reachable, so the dry-run report marks those policies
partial. Codex `read-only` cannot enable network. Its dry-run report calls out an explicit
`network: allow` or non-empty allowlist; leaving the field unset reports and keeps native
deny. No harness can
enforce `network: deny`
under `danger-full-access`, and OpenCode, Pi, and Cursor cannot enforce it in any mode.

Claude translates `**.x` to `x` plus `*.x`. A finite allowlist keeps ordinary user
local-binding and Unix-socket settings disabled unless it contains `localhost` or
`127.0.0.1`; either name enables Claude's coarse local-binding and all-Unix-sockets
switches.

Meridian does not try to reproduce either harness's config precedence. It warns about
settings that can widen access beyond the policy Meridian projected:

- in the user `settings.json` under the root selected by the child
  `CLAUDE_CONFIG_DIR`, a non-empty `sandbox.network.allowedDomains` or the presence of
  `httpProxyPort` or `socksProxyPort` (including a JSON number written as a float);
- in the child-selected `$CODEX_HOME/config.toml`, any `allow` entry under
  `features.network_proxy.domains`;
- in `.codex/config.toml` in the child's working directory or any ancestor, the same Codex
  allow entry, regardless of project trust settings.

Dry runs and launches name every detected file and warn that it can widen access. These
warnings do not change the permission report, caller boundary, or sandboxed-child
guardrail: those compare only Meridian's projected policy. The harness still reads its own
configuration, so actual access can be wider. Narrowing settings such as Claude
`deniedDomains` and Codex domain `deny` entries are not modelled. A boolean Codex
`features.network_proxy` value declares no domains and does not warn. If a selected file is
unreadable or malformed, Meridian names it in a warning; the native harness can still
refuse the file itself.

**Before installing**

Upgrade Meridian so its installed `mars-agents` dependency is 0.18.0 or later:

```bash
uv tool upgrade meridian-cli
meridian mars --version
```

A Mars bundle without `provenance.network_source` predates the portable field. Meridian
refuses the launch, names the Mars executable it used, and asks you to upgrade Meridian
rather than silently leaving the harness at its native network default. Meridian prefers
its bundled Mars over a separate executable on `PATH`.

Replace Codex `harness-overrides.codex.sandbox_workspace_write.network_access` with the
portable profile field. A well-formed boolean native value was deprecated in this release.
Launch now fails with a config error; see
[Codex `network_access` native config removed](#codex-network_access-native-config-removed).

## 0.13.0

### Sandboxed child delegation

See [Agent profile reference](reference/agent-profile.md#permissions-by-harness).

A standalone `meridian spawn ...` can run outside a sandbox that Meridian projected for
the caller. Callers launched with an explicit `sandbox: read-only` or
`sandbox: workspace-write` on Claude or Codex therefore have a child-spawn CLI guardrail
(see [child guardrail follows the harness](#child-guardrail-follows-the-harness)). Child create,
continue, and fork operations now refuse when:

- the caller profile has no non-empty `subagents:` list (or explicitly disables Meridian
  spawn capability);
- the child's resolved sandbox is weaker than the caller's;
- the child's Meridian-projected network is not contained by the caller's. For host policies,
  every child allow must remain in the caller's allow set and every caller deny must remain
  denied by the child;
- native harness arguments follow `--`, because they could override the resolved policy.

These calls worked without this boundary before. Put the intended children in the caller
profile's `subagents:` list and move required harness-native arguments into the profile.
Approval is not compared independently. A current `read-only` or `workspace-write` caller
always records its projected network, so an omitted profile value records deny and accepts an
omitted constrained child. A boundary record written before the network field existed still
creates no network floor, preventing a mid-session upgrade from refusing nested spawns.
Claude and Codex widening settings do not raise that floor: they produce attributed
warnings, while the guardrail continues to compare Meridian's projected policies. This
includes Codex `.codex/config.toml` in any ancestor without modelling trust. Narrowing
harness settings are ignored.
Child write roots and `--env` are not part of the guardrail. Profiles using
`sandbox: default` or `danger-full-access`, and top-level shells not launched by Meridian,
carry no floor.

This is a guardrail against widening a child through Meridian's CLI, not confinement
against an agent that can rewrite launch inputs. In particular, a sandbox plus spawn
capability does not confine an adversarial agent. See the residual inputs and scope in the
[platform-rules reference](reference/agent-profile.md#platform-rules) and
[#747](https://github.com/haowjy/meridian-cli/issues/747).

If Claude's own settings enable its sandbox while a profile leaves `sandbox` unset,
Meridian does not run child creation outside that user-configured sandbox. The PID-namespace
guard refuses the nested launch instead. Set `sandbox:` explicitly in the profile when it
must launch children.

## 0.12.0

### Agent-profile permissions

See [Agent profile reference](reference/agent-profile.md#permissions-by-harness).

Agent permission profiles are now binding on more harnesses and use typed rules from Mars.
Audit every profile that sets `tools`, `sandbox`, or `approval`; use
`meridian spawn -a NAME --dry-run` to see the exact projection and its gaps.

**Before installing**

Upgrade Meridian so its installed `mars-agents` dependency is 0.17.0 or later:

```bash
uv tool upgrade meridian-cli
meridian mars --version
```

Meridian no longer reads the launch bundle's flat `allowed`/`disallowed` lists. An older
Mars stops every launch with `Install mars >= 0.17.0`. `meridian mars upgrade` updates
package sources; it does not upgrade the Mars executable.

**List and scoped-allow profiles**

- The list form `tools: [read, grep]` is deprecated; Mars warns. It still only pre-approves
  the listed tools and leaves everything else at the harness default. Write a map instead,
  and add `'*': deny` when the list meant "only these tools":

  ```yaml
  tools:
    '*': deny
    read: allow
    grep: allow
  ```

- A capability with only scoped allows was an allowlist for that capability; a later release
  removed that rule ([a scoped allow no longer restricts the rest of its tool](#a-scoped-allow-no-longer-restricts-the-rest-of-its-tool)).
- `approval: never` means "do not prompt"; it does not override an allowlist.

Claude, OpenCode, and Pi enforce whole-policy allowlists, subject to the
gaps in the [permissions table](reference/agent-profile.md#permissions-by-harness). Codex and Cursor
report these allowlists but do not enforce them.

**Harness behavior to review**

- **Claude:** scoped rules and `ask` now use native settings instead of sending every
  non-deny as an allowed tool. Allowlists refuse unmatched state-changing calls even with
  `approval: never`. Claude also applies profile sandbox modes, although its sandbox confines
  Bash subprocesses rather than Edit/Write. Review profiles that relied on unmatched calls
  running, and set `[harness.claude] allow_builtin_agents = false` if they must remain disabled;
  `true` now takes effect. A spawn whose profile sets `'*': allow` now has the task-list tools
  (`TaskCreate`…`TodoWrite`) denied too; only an explicit `task: allow` (or `ask`) keeps them.
- **OpenCode:** profile `tools` now bind the selected `meridian-<profile>` config agent in
  primary sessions as well as spawns, on V1 and V2. Review profiles whose primary was
  intentionally unrestricted. A primary `ask` prompts the human; a spawned `ask` becomes
  an immediate native denial.
- **Pi:** mapped plain, scoped, allowlist, and `ask` rules now bind both RPC spawns and
  primary TUI sessions. Review profiles that previously treated Pi rules as descriptive.
  Remove Pi tool-selection passthrough flags from launches with a profile policy; Meridian
  now rejects them so they cannot override the policy. Under a Bash allowlist the extension
  refuses shell syntax it cannot split into simple commands (`$VAR`, redirects such as
  `2>/dev/null`, loops), so an allowlisted agent must run plain commands; beside
  `bash: allow`, scoped Bash denies are best effort and such a command runs unchecked.
- **Codex:** exact unscoped `bash`, `web`, `web_search`, and `image` allow/deny rules now use
  native per-launch switches. Scoped rules, `ask`, allowlists, and other capabilities remain
  report-only.

**Claude compaction settings**

Audit Claude profiles that set `autocompact`. Its token count was written to a percentage
variable and had no effect. It selects Claude's `--autocompact` window when the value is from
100,000 through 1,000,000 tokens; other values are reported and omitted. `autocompact_pct`
applies separately as a percentage.

**Codex harness overrides**

Treat installed `harness-overrides.codex` blocks as trusted package content. Codex applies
them as native configuration, including provider and MCP server commands; installed blocks
that were inert take effect after upgrading.

**Set Codex and Cursor sandboxes explicitly**

Profiles that set `tools` but leave `sandbox` unset no longer receive a sandbox inferred from
their tool rules. In 0.11.8, Codex used this inference:

- `danger-full-access` when `external_directory` resolved to `allow` or `ask`;
- `danger-full-access` when `*` resolved to `allow` or `ask` and both `edit` and `bash`
  also resolved to `allow` or `ask`;
- `workspace-write` when either `edit` or `bash` resolved to `allow` or `ask`;
- `read-only` for every other profile with `tools`.

Mars supplied harness-native names then, so most Codex profiles missed the semantic checks
and took the `read-only` branch. Meridian now omits the sandbox when it is unset and Codex
uses its own default. Set `sandbox` explicitly to preserve the mode you intended.

Cursor previously received the same shared inference: inferred `read-only` became
`--sandbox enabled`, while inferred `workspace-write` or `danger-full-access` became
`--sandbox disabled`. Meridian now omits `--sandbox` when the profile leaves it unset, so
Cursor uses its own default. Set `sandbox: read-only` to preserve the former restriction,
or set the intended permissive mode explicitly.

**Move OpenCode permission configuration out of `OPENCODE_PERMISSION`**

Meridian no longer sets `OPENCODE_PERMISSION`. It puts the compiled rules on its reserved
`meridian-<profile>` agent inside `OPENCODE_CONFIG_CONTENT` for both OpenCode versions.
Remove wrapper logic that reads or sets `OPENCODE_PERMISSION`; express the policy in the
profile's `tools` field. Do not reuse the reserved `meridian-<profile>` name for a user
agent, because OpenCode can merge non-colliding user fields into Meridian's entry.

**Use canonical MCP spellings**

Write MCP rules as `mcp(server)`, `mcp(server/tool)`, `mcp(server/*)`, `mcp(*/tool)`, or
`mcp(*/*)`. A bare `mcp` or `MCP` is now a validation error; replace it with an explicit
server/tool reference. `*` is the only wildcard, and server/tool case is preserved. Do not
write harness wire names in Mars-native profiles.

Mars now carries the native spelling separately: for example, `mcp(github/create_issue)`
reaches Claude as `mcp__github__create_issue` and OpenCode as `github_create_issue` instead
of being re-cased by Meridian. Review MCP rules that previously relied on a misspelled rule
doing nothing. Codex and Pi cannot project individual MCP references and report the gap;
Cursor does not enforce profile tool rules.

**Approval requests in spawns**

A runtime request nobody can answer is refused immediately and never sent to the parent
agent. Codex and observable OpenCode refusals are written to
`permission_requests.jsonl`, now with a one-line `summary`, and `meridian spawn show` lists
them. OpenCode controls the reason shown to the model and can remove a denied tool from its
catalog without emitting an attempted-call event, so not every native denial has a journal
row. Claude and Pi journal the native denials they report.

Spawns with tool rules keep narrow grants for `meridian spawn done` and
`meridian spawn rearm`, so an allowlisted child can answer Meridian's completion
confirmation without gaining a general shell. A stricter overlapping Claude or OpenCode
profile rule can still block a spelling; the dry-run report marks that grant partial.

**Launches you continue or fork**

A spawn's launch policy snapshot written by an older build holds the old tools map. This
build reads it as native-only rules, emits the recorded names as they were written through
this build's channels (a Claude scoped deny now lands in `--settings` rather than
`--disallowedTools`), and marks those lines `[legacy snapshot]` in `--dry-run`. It cannot
interpret them by capability, so Codex keeps only the `web_search` switch from them.

Such a snapshot also lacks the native names of the platform sub-agent and task-list denies.
A replay takes them from a fresh Mars bundle for the same harness, so the denies hold as on
a new launch. Only if Mars cannot build that bundle are the platform denies unnamed:
`--dry-run` reports both as `unsupported`. On Claude a profile rule for the same capability,
whose own tool names the snapshot kept, is still turned into a deny. The continued launch writes a new snapshot that
carries the names. Probed with a snapshot written by 0.11.8: a Claude `--continue` denies
`Agent`, `SendMessage`, `ListAgents`, and the `Task*`/`TodoWrite` tools, and a Codex
`--continue` kept web search.

## 0.11.10

### Spawn results consumed by a parent moved to `spawns/<parent>/`

See [Delegating work](spawning.md).

`observed-spawns.json` records which child results a parent has already seen and
which children a running `spawn wait` holds. It now lives in the parent's own spawn
directory, `spawns/<parent>/observed-spawns.json`, and goes away when that spawn is
pruned or archived. It used to sit under `pi-bash/<parent>/`, a name left over from
Pi, although `spawn wait`, `spawn ack` and `spawn collect` use it for every harness.

Since v0.18.0 this file is only read. A continue keeps a child's ID, so a result is
consumed per run, not per child: `spawn wait`, `spawn ack` and `spawn collect` record
`(child, run)` in `spawns/<parent>/observed-launches.json`, and the Pi receipts moved to
`pi-bash/<parent>/launch-receipts.json` and `cleared-launches.json`. An entry that
names only a child in the old files reads as that child's first run, which is exact:
older builds could not read a continued spawn, so they only ever consumed its first run.
See [a continue keeps the spawn ID](#a-continue-keeps-the-spawn-id).

**What changed**

- Every reader still reads `spawns/<parent>/observed-spawns.json` and honors its consumed
  IDs and live waits, so results already consumed stay consumed and a `spawn wait` still
  running from the old build keeps holding its children. A damaged file counts as empty.
- The `pi-bash/<parent>/observed-spawns.json` mirror is neither read nor written any more.
  Nothing deletes either old file. A build older than v0.18.0 still writes them, and does not
  see what v0.18.0 recorded, so it may show a result a second time.

**Before installing**

Nothing is required. Finish or cancel `spawn wait` commands you can, but one that
keeps running through the upgrade is still honored.

**Rolling back**

An older build reads only the old location. Pi parents' records are mirrored there,
so nothing changes for them. For other parents (Claude primaries), results consumed
after the upgrade look unconsumed to the older build, and `spawn collect` can deliver
them again once. No data is lost or corrupted; older builds ignore the extra file in
the spawn directory.

## 0.11.5

### Session browse redesign (history index schema 12)

See [Command reference](reference/commands.md).

`meridian session browse` was rewritten (see the changelog). The on-disk changes
behind it are additive or rebuildable; nothing you wrote by hand is migrated.

**What changed, and why**

- Session start records gain defaulted fields: `tmux_target`, `context_from_chat_id`
  and `context_from_history_id`. A fork or `--from` chat now records the context it
  actually used, and that lineage carries across continuation, so the picker can
  draw the lineage tree.
- `model_observation` rows now hold the raw native model token, and a primary
  session also writes one when it stops, so browse can show the last-used model
  for chats never continued. Continue maps the raw token to a routable model when
  it launches.
- The history index moves from schema 10 to 12 (`history-v12-sessions-v1.sqlite3`):
  lineage edges and model observations are indexed, and the `previews` table is gone.
- Idle state files in format v1 are read as v2 (last turn and TTL kept) and
  rewritten as v2 on the next write.
- A `spawn --bg` request (`bg-worker-request.json`) keeps the raw prompt and no
  longer carries `prompt_is_composed` or `context_from`; the worker composes the
  prompt once.

**Before installing**

Nothing is required. Running `--bg` spawns can finish on the old worker.

**After installing**

Nothing is required. The first indexed read (any `session browse`, `session log`
or `session index` command) rebuilds the v12 index from the authoritative files and
may take a little longer on a large project. The old `history-v10-sessions-v1.sqlite3`
stays on disk unused; delete it once you no longer need to roll back.

**Data no longer kept**

The preview pane and its cache (the index `previews` table, and the preview counts
in `session index status` and rebuild) are removed. Previews were derived from the
transcripts, so nothing is lost; `Space` opens the full transcript.

**Scripts**

`session browse --plain --format json` rows drop `live`, `historical`,
`native_status` and `history_id`. `reentry.kind` (`resume`, `fork` or `blocked`)
replaces `live` as what Enter does; an archived row's `chat_id` is its history id.
The plain table columns are now STALE, TMUX, AGENT, IDLE (time since last turn), WORK.

**Rolling back**

Rolling back to 0.11.4 works. Probed on a copy of a real project runtime (9 chats)
written by this build, then read by 0.11.4:

- Older builds ignore the new start-event fields; a chat with `tmux_target` and
  `context_from_*` listed and logged normally.
- A raw-token `model_observation` row was ignored by the old `session browse`.
- 0.11.4 builds its own `history-v10-sessions-v1.sqlite3` next to the v12 file
  (`session index status` reports it current) and lists every chat. The picker
  loses the new columns, the model and the lineage tree.
- Idle files rewritten as v2 are the format 0.11.4 writes.
- A `--bg` request written by this build and picked up by a 0.11.4 worker defaults
  to a composed prompt and composes it once from the raw text, as before the fix. I
  did not run a live `--from` spawn through that mixed case, so a `--from` context may be missing on
  a spawn queued before the rollback.

### Session browse `--include-archives`

See [Command reference](reference/commands.md).

`meridian session browse --include-archives` was deprecated and had no effect; it is
now removed (see [Session browse `--include-archives` removed](#session-browse---include-archives-removed)). It
duplicated Status: Archived: the picker's `/` transcript search now covers the
rows the Status view shows, so switch Status to Archived (Tab, then left/right) or
start with `--status archived` to search archived chats. It never searched ZIP
contents and still does not.

## 0.11.3

### Completion signal reporting

See [Delegating work](spawning.md).

`meridian spawn done` and `meridian spawn rearm` now refuse, with exit code 1,
when nothing will read the signal: a primary session, a spawn that is no longer
running, a spawn with no completion hold (Cursor and other plain
plans), `rearm` on Pi, and `rearm` after the rearm budget is spent. Scripts that
relied on these commands always succeeding will now see the failure.

The runner now records the signals its spawn reads in
`spawns/<id>/accepted-signals.json` once it has chosen how to wait for
completion. A spawn started by an older runner has no such file; the commands
still write the signal and say that delivery is unconfirmed.

Nothing needs doing before or after upgrading. Spawn rows are unchanged and
older builds ignore the new file, so rolling back works; an older CLI's
`spawn done` / `rearm` write the signal without checking, as before.

## 0.11.1

### Spawn file listing

See [Command reference](reference/commands.md).

`meridian spawn files` was deprecated because no harness produced its manifest; it
is now removed (see [Spawn file listing removed](#spawn-file-listing-removed)).

## 0.11.0

### Hook event names

See [Hooks](hooks.md).

Hook event names now identify the persisted moment when they fire. This release
opened a one-minor compatibility window in which the binary accepted both the old and
new names, warning once for each row that still needed migration. The window has closed.

| Old | New |
| --- | --- |
| `spawn.start` | `spawn.started` |
| `spawn.running` | `spawn.started` |
| `spawn.finalized` | `spawn.finished` |
| `work.start` | `work.activated` |
| `work.started` | `work.activated` |
| `session.responded` | `notify.your_turn` |
| `session.cache_expiring` | `notify.cache_expiring` |

The old names and keys are now rejected; see
[Removed hook names and keys](#removed-hook-names-and-keys).

`work.created` is a separate new event that fires only when `work start`
creates an item. `work.activated` fires whenever `work start` or `work switch`
resolves an item, even without a Meridian session, and when a primary launch
attaches `--work` or work carried by `--from`. Inherited child work, rename
repointing, and clear do not fire it. The `git-autosync` defaults are now
`spawn.finished`, `work.activated`, and `work.done`, so switching or starting
work syncs. A primary launch with attached work performs one synchronous sync
after creating its session and before starting the harness.

Hook payload `schema_version` 3 marks this contract change and adds `spawn.kind`
and `MERIDIAN_SPAWN_KIND`. The Plugin API carries the renamed event literal,
removes the impossible `when.status = ["skipped"]` value and the inert
`failure_policy` field/type, exports `SpawnKind` and `SpawnStatus`, and adds
`HookContext.spawn_kind`. It also removes `HookContext.from_authority`; package
code that constructed contexts through it should call `HookContext.from_roots`
with the authority's `project_root` and `runtime_root`. The new `when.kind` list
accepts `child`, `primary`, and `streaming`.

`failure_policy`, `when.status = ["skipped"]`, and a condition its event cannot
supply were accepted with a warning in the same window and are now rejected too.

For an unevented builtin row, Meridian enables only default events that can
match its `when` conditions. Incompatible defaults remain as disabled
overrides, so the higher-precedence row still suppresses lower rows with the
same name and event. For example, an unevented `git-autosync` row with
`when.status = ["success"]` runs only for `spawn.finished` and disables its
`work.activated` and `work.done` registrations. It errors, with a prompt to set
`event`, only if no default event can match.

The corresponding lifecycle/telemetry producer names changed from
`spawn.queued` to `spawn.created`, `spawn.running` to `spawn.started`, and
`work.started` to the separate `work.created` and `work.activated` moments.
Nonterminal spawn moments go to lifecycle observers and hooks, not the sparse
local `meridian telemetry query` projection; that projection continues to keep
`spawn.process_exited` plus terminal status events. Work telemetry remains
best-effort process telemetry, while work and session files are authoritative.

No state migration is needed. On mixed-version machines sharing one config, the
new binary accepts both name sets during this window, but an old binary still
rejects the new names. Keep the old names until every machine has upgraded,
then rename them before the next minor release. Runtime lifecycle dispatch
continues to drop truly invalid rows while valid and deprecated rows run; work
commands keep their core mutation even if dispatch setup itself fails.

### Compatibility policy and state version checks

See [Troubleshooting](troubleshooting.md).

Meridian now keeps renamed config keys, hook names, and CLI flags working with a
replacement warning for one minor release. State shared across builds uses an
integer format version where another build can read it; rebuildable indexes put
that version in the file name.

What users may notice:

- Work items whose `__status.json` contains an unknown field keep it through
  later metadata updates and warn once per file per command. A status file from a
  newer format is displayed as `requires-newer-meridian`, warns with its path and
  asks for an upgrade; commands validate every active and archived copy before
  renaming, deleting, moving, or rewriting anything. Other malformed status files
  now warn before using directory-derived defaults.
- `meridian telemetry query` and session replay skip records carrying an
  unsupported `v` and warn instead of interpreting them with the current schema.
  Session writes that read existing records to decide what to append (starting a
  chat, binding a native session, deduplicating model records, adopting an
  observed native session) refuse when an unsupported record names the same chat
  or native session, rather than writing stale state or creating a duplicate
  chat. Other session updates append without reading the journal. A newer record
  that names no chat or native session is invisible to those scoped decisions; it
  refuses only decisions that check every chat, such as repair binds. The
  one-time native-session import reads only the chats it binds; an unsupported
  record in one of them defers the import with a message instead of failing the
  command. The disposable history index skips unsupported session rows, keeps
  indexing later ones, and remembers the skipped versions so every indexed read
  warns once per command. Its file name includes both the index schema and
  session format (`history-v10-sessions-v1.sqlite3`) so a format change rebuilds
  from authority.
  Idle files are the deliberate exception to refusal: they are short-lived and
  expected to be absent, and refusing one after a mid-session upgrade would
  disable idle handling; they keep absent-state behavior and now warn with the
  file path.
- `meridian.plugin_api.__version__` is removed because the API is not installed
  independently; callers that need a version should use Meridian's package
  version. Launch-policy snapshot `schema_version`, Pi `pi_runtime_meta.json`
  `schema_version`, and the duplicate native-search SQLite metadata are removed
  because their released readers default or ignore them. Existing files that
  contain these state fields remain readable. The legacy native-import marker
  keeps its `schema_version`: released repair readers still require it.

No state migration or manual index rebuild is required. The first indexed read
builds the new input-versioned file automatically. Work status writers do not emit
`v` yet, so released strict readers continue to accept files this version writes.
When rolling back to v0.10.29, authority remains readable because this version
still writes the released work and session shapes. Its old `history-v10.sqlite3`
was not updated while the newer input-versioned index was active; run
`meridian session index rebuild --metadata-only` after rollback before relying on
indexed session discovery. Rollback support for other state changes remains
specific to their topic below.

## 0.10.28

### Notifications are hook events

See [Notifications](notifications.md).

Idle pushes, cache warnings and `meridian notify` fire the hook events
`notify.your_turn`, `notify.cache_expiring` and `notify.manual`. A built-in
`notify` hook delivers them through the `[notify]` backends, so routing,
silencing and extra channels are `[[hooks]]` rows; see
[Routing and extending notifications](notifications.md#turn-notices-on-or-off).
With no hook config, delivery is unchanged.

- **CLI.** `meridian notify "<title>" ["<body>"]`: the title is positional and
  required, the body optional, and the session headline always ends the body.
  `--title` is gone; replace `meridian notify "msg" --title T` with
  `meridian notify T "msg"`. `--no-email`, `--priority` and `--json` are
  unchanged, but the results list one entry per route (the default route is
  `notify`) rather than one per transport. Sent text names both, such as
  `notify (ntfy)`, and each JSON result has a `transports` list; a failed
  route's error still names each failed transport. The session label moves from the report to the
  top-level `label` key. For compatibility with the former one-argument form,
  a multi-line first argument uses its first non-empty line as the title and
  prepends the remaining lines to the body. Repeated attachment paths that
  resolve to the same file are sent once.
- **`command` backend removed.** `push_backend = "command"` and
  `email_backend = "command"`, with `push_command`, `email_command` and their
  `MERIDIAN_NOTIFY_*_COMMAND` variables, are gone. Move the script to a command
  hook on the notification events: it gets the notification as JSON on stdin
  (`notification.title`, `body`, `priority`, `label`, `attachments`) and in
  `MERIDIAN_NOTIFICATION_*` variables, rather than title and body as arguments.
  The removed `command` value, and every other unknown `push_backend` or
  `email_backend`, is now rejected when config loads instead of failing during
  delivery.
- **`--no-email` covers every email backend.** A notification that does not
  want email now skips `smtp` and `gmail` even when a route names them.
- **Hooks switch.** `MERIDIAN_HOOKS_ENABLED=false` now also turns off every
  notification. Hooks, notification routes included, now run in a directory
  with no Meridian runtime state (`meridian hooks run` too); only
  `interval`-throttled hooks skip there.
- **Hook rows.** `meridian hooks list` drops the `registration` column; the
  `default` source marks Meridian's own routes. Unnamed `git-autosync` rows are
  named from `remote`/`path` only, so a row that also sets `conflict_policy`
  gets a new name. Unknown `options` keys and unknown notification channel
  names on a builtin row are config errors. The `notify` builtin is rejected
  on non-notification events. During notification emission, invalid rows are
  dropped and named in the result warning; valid rows, including silencing and
  command rows, remain, and the ordinary default-route overrides still apply.
  Hook inspection exits non-zero and names every invalid row.
- **ntfy.** The `Tags` header is now the event name; update filters that
  matched the old `kind` values. When ntfy accepts the text message but rejects
  attachments, it attempts the rest and the route is sent with a warning naming
  every failed file; do not retry the already delivered text. Email remains
  all-or-nothing: one rejected attachment fails that email and its text.
- **Hook payload schema 2 (historical contract).** `HookContext.runtime_root`
  became nullable, `HookContext.notification` was added, and hook payload schema
  2 added the notification object. Those events were then named
  `session.responded`, `session.cache_expiring`, and `notify.manual`; payload
  schema 3 applies the current `notify.*` names described in
  [Hook event names](#hook-event-names).

No state migration is needed.

## 0.10.27

### Idle compaction removed

See [Notifications](notifications.md).

Meridian no longer compacts idle sessions. Idle handling now sends only the
waiting push and the cache-expiry warning. Harness-native compaction is
untouched: Claude Code 2.1.299+ (`/config` → Idle compaction), Codex, OpenCode,
and Pi still compact on their own, and Meridian leaves those settings alone.

Remove these settings. File keys are ignored with an "unknown config key"
warning; environment variables are ignored silently:

- `[idle]` keys `compact`, `compact_minutes`, `compact_min_growth_tokens`
- `[harness.<harness>.idle]` keys `compact`, `compact_min_growth_tokens`
- `MERIDIAN_IDLE_COMPACT`, `MERIDIAN_IDLE_COMPACT_MINUTES`,
  `MERIDIAN_IDLE_COMPACT_MIN_GROWTH_TOKENS`, `MERIDIAN_HARNESS_IDLE_COMPACT_<H>`,
  `MERIDIAN_HARNESS_IDLE_COMPACT_MIN_GROWTH_TOKENS_<H>`

`meridian idle done` is gone. `meridian idle fire` accepts only `push` or `warn`
and no longer takes `--busy`, `--agents-running`, `--context-tokens`, or
`--harness-autocompact-off`. `meridian idle arm` no longer takes
`--context-tokens`; adapters report running work with
`--background-tasks '[{"kind": "agent|shell|watcher|other", "command": "..."}]'`.
The `idle status` table drops its COMPACT column. Compaction notices
(`[compacted]`, `[compaction failed]`, `[compaction skipped]`) no longer appear.

A Claude primary now holds the waiting push while subagents, workflows, or
`meridian spawn` shells run, and the cache warning arms even then; see
[running work](notifications.md#when-the-idle-notices-fire).

Idle files under `MERIDIAN_HOME/idle/` lose the `context`, `compact_eval` and
other compaction fields. Files written by an older build no longer validate and
are treated as absent: an idle stretch open across the upgrade starts fresh on
the next turn, so its pending push or warning may not fire. No migration is
needed. Stop active primaries before switching versions in either direction.

## 0.10.12

### History index schema 10

See [Troubleshooting](troubleshooting.md).

No authority migration is needed. The rebuildable history index moves from
schema 7 to 10 so an unstopped session generation becomes inactive when a later
generation of the same chat starts. Schema numbers 8 and 9 are skipped because
unreleased builds wrote projections in those namespaces.

The first indexed read rebuilds `history-v10-sessions-v1.sqlite3` from authority
and may take longer. Older `history-v7.sqlite3`, `history-v8.sqlite3`,
`history-v9.sqlite3`, and pre-policy `history-v10.sqlite3` files are left untouched
and can be removed after rollback is no longer needed.

## 0.10.6

### Idle compaction growth floor

See [Notifications](notifications.md).

Idle compaction was later removed; see
[Idle compaction removed](#idle-compaction-removed).

Replace `idle.min_compact_tokens` (and per-harness equivalents) with
`idle.compact_min_growth_tokens`, or remove it to use the calculated break-even.
The environment override is `MERIDIAN_IDLE_COMPACT_MIN_GROWTH_TOKENS`.
The value now measures growth beyond a baseline, not total context size.

Stop active Meridian primaries before changing versions. Idle files under
`MERIDIAN_HOME/idle/` gain a nested `context` baseline and a stretch-local
`compact_eval`. Existing released files acquire the baseline on the next
trustworthy turn; experimental flat-baseline files are discarded by validation
and re-created on the next arm. No migration or index rebuild is required.
Provider transcripts, chats, and spawn authority are unchanged.

Rollback requires restoring the old config/environment key and restarting
primaries. Released 0.10.0 cannot read the new idle rows: its status returned
an empty list against scratch copies of these rows. It will start fresh idle
stretches rather than preserve baselines or evaluations. Do not run both
versions against the same idle directory.

## 0.9.9

### OpenCode 2.x idle

See [Notifications](notifications.md).

Idle push, warning, and compaction now work on OpenCode 2.x; before, no OpenCode
session ever armed. Sessions on the `openai` provider are scheduled against an
estimated 30-minute cache (GPT-5.6 or later; per provider, not per model, so set
`[harness.opencode.idle] ttl_seconds` for older models). Other providers and
OpenCode 1.x stay push-only. A configured `ttl_seconds` always wins. See
[OpenCode versions](reference/configuration.md#opencode-versions).

## 0.9.8

### Ignoring direnv

See [Configuration](reference/configuration.md).

`[environment] ignore_direnv = true` opts harness launches out of inherited
direnv changes. The default remains `false`; upgrading alone changes no launch
environment. CLI and env overrides are described in
[configuration](reference/configuration.md#ignoring-direnv-during-harness-launches).

No migration or index rebuild is required. Captured launch requests gain an
optional `ignore_direnv` field, and config snapshots gain the `environment` table.
Existing requests without these fields retain normal inheritance. Spawn/session
authority schemas and provider transcripts are unchanged.

Before enabling the setting, ensure direnv is installed and that harness binaries
remain available on the pre-direnv `PATH`. Start a new Meridian session to apply
it; existing processes keep their environment.

Rollback to 0.9.7 can read the additive request/config snapshot fields but ignores
the new policy. This was checked using the released 0.9.7 package against a scratch
JSON fixture, without starting a harness. Stop active launchers before switching
versions, and remove the new config setting/CLI flags when rolling back. The
direnv inheritance protection is unavailable on the older version.

## 0.9.5

### Current-chat tracking

See [Delegating work](spawning.md).

Claude continuation follows the run's last observed native session, including
in-process `/clear` or `/resume`, without requiring a final-exit callback. The
original chat keeps its native identity. A separate `current_chat_id` selects the
current conversation: reuse an existing chat unchanged, or create a fresh chat
with the current chat's settings and work association. History, identities and
live leases are not copied. A normal fresh launch still starts fresh; only
continuation follows the previous run. Meridian follows a native `/resume` on a
best-effort basis; `meridian --continue <chat>` and `meridian session browse` are the
reliable ways to resume, because they record which run owns the chat.

The same pointer carries a verified post-exit session (Pi): Meridian proves the
native transcript before reusing or creating that chat, then publishes it as
current. A 0.9.4 spawn whose `run_boundary` names a verified `exit_chat_id` is
read as that run's current chat and rewritten without the old field on its next
update; its continuation target does not change. The retired exit field is
validated before removal; invalid evidence is not promoted to a current pointer.

`pN` inherits settings and work from the selected chat's current generation,
just like an explicit `cN`, even when no startup hook ran. It is not a frozen
snapshot of the original run's policy or fork source generation. New launches
record their final policy on the conversation before native execution; older
generations use their recorded run link, never a newest-owner guess.

Observation does not prove that a transcript was saved. Actual resume and read
operations still validate the exact native transcript and refuse missing or
invalid sources rather than silently continuing an older conversation. Disabled
or missing hooks cannot reveal an unobserved switch. Existing runs are not
retroactively tracked; restart Claude through the updated Meridian.

**Before upgrading, stop active Meridian launches and back up the affected
project runtime directories.** The new spawn field is incompatible with older
strict readers, including released 0.9.3 and 0.9.4. Do not overlap old runners with new
writers. History projection version 7 is rebuilt from authoritative files in its
own namespace; it does not migrate the older SQLite file in place.

**Rollback is not an in-place downgrade.** On copied runtimes, released 0.9.3 and
0.9.4 both reject a spawn containing `current_chat_id`. Restore the pre-upgrade runtime
backup before using the older release, then rebuild its metadata index with
`meridian session index rebuild --metadata-only`. That backup does not contain
Meridian records created after the upgrade. Provider-owned native transcripts
are not rewritten by this feature; keep them when restoring Meridian state.

## 0.9.3

### Upgrading to 0.9.3: idle notifications and compaction

See [Notifications](notifications.md).

Interactive primaries launched by Meridian now watch for idle time: a phone
push one minute after a turn lasting at least two minutes, or after 10 minutes
of silence following a quicker turn; a push and email 15 minutes before the
prompt cache expires; and a guarded compaction 5 minutes before expiry so the
eventual return is cheap. Spawns get none of this. Agents can also ping you on
purpose with `meridian notify "<message>"`. Configuration, defaults per harness
and every environment variable are in [configuration.md](reference/configuration.md); the
per-harness mechanics are in [harness-integration.md](harnesses.md).

Interactive Pi primaries now run with `PI_CACHE_RETENTION=long` unless that
variable is already set. For recognized Anthropic and OpenAI providers this
makes Pi's warning and compaction stages fit. `openai` is scheduled against 30
minutes, because OpenAI's `24h` retention typically lasts about that long.
One-hour Anthropic cache writes cost more than five-minute writes. Export
`PI_CACHE_RETENTION=short` to keep Pi's default retention and spend.

#### What changed, and why

- A new state directory, `~/.meridian/idle/`, holds one small JSON file per
  primary session (`<harness>-<session>.json`): the current idle stretch and
  which notifications and compactions already happened, so a reloaded adapter
  never notifies twice. Files are written atomically and deleted after 7 days.
- New config tables `[notify]`, `[idle]` and `[harness.<harness>.idle]`, each key
  with a `MERIDIAN_NOTIFY_*`, `MERIDIAN_IDLE_*` or `MERIDIAN_HARNESS_IDLE_<KEY>_<H>`
  environment variable. Environment beats files at every level; within a level
  the per-harness key wins.
- Every session Meridian launches gets `MERIDIAN_SESSION_ROLE=primary|spawn`.
  The Pi-only `_MERIDIAN_PI_SESSION_ROLE` is removed.
- Interactive Claude primaries load a bundled mod (`--plugin-dir`), interactive
  Pi primaries load a fourth extension bundle, interactive Codex primaries get a
  `notify` hook on the app-server, and OpenCode primaries run a sensor inside
  Meridian's launcher.

#### Before you upgrade

- Nothing to migrate. If any of your tooling reads `_MERIDIAN_PI_SESSION_ROLE`,
  switch it to `MERIDIAN_SESSION_ROLE` (values `primary` and `spawn`).
- Close interactive Pi sessions: a running Pi process keeps its loaded bundles,
  and the idle bundle loads at session start.

#### After installing

- Compaction is **on by default** for interactive primaries. To turn it off for
  one tmux session, export `MERIDIAN_IDLE_COMPACT=0` before launching; for
  everything, set `[idle] compact = false`; for one harness,
  `[harness.codex.idle] compact = false`. Compaction may discard unsent text in
  the prompt box. It does not run while agents are running, under about 40k
  tokens of context, when the timer fired late (machine asleep), or when the
  harness's own auto-compaction is off.
  [Version 0.10.6](#idle-compaction-growth-floor) replaced the
  fixed context floor with growth since a baseline compared against each route's
  break-even.
  Idle compaction was later removed entirely; see
  [Idle compaction removed](#idle-compaction-removed).
- Notifications are silent until configured: set `[notify] ntfy_topic` for push
  and `email_to`, `smtp_user` and `smtp_password_file` (a `0600` file holding
  a Gmail app password) for email. `MERIDIAN_NOTIFY_SMTP_PASSWORD` works as a
  fallback but is inherited by every spawn and can land in transcripts. Idle
  notifications name the agent, work item and tmux session and include short
  labelled user/assistant excerpts by default. Set
  `[notify] include_messages = false` to keep message text on the machine.
- Per-harness defaults: Claude senses its cache lifetime from the transcript
  (1 h or 5 min); Meridian gives interactive Pi primaries long cache retention;
  Codex assumes 30 minutes (`[harness.codex.idle] ttl_seconds = 1800`); OpenCode
  is push-only (`ttl_seconds = 300`).
  [Version 0.9.9](#opencode-2x-idle) gave OpenCode 2.x `openai`
  sessions warning and compaction; other providers and OpenCode 1.x remain
  push-only. Pi provider IDs other than `anthropic` and `openai` remain push-only.
  Version 0.9.8 added an estimated 30-minute warning and compaction schedule for
  Pi's `openai-codex` provider.
- Idle and cache-warning titles show time until the cache goes cold when a TTL
  is known. Heuristic/configured TTLs are labelled `est.`. Idle state saves
  `ttl_estimated` alongside the TTL; existing development-build records without
  that field are treated as estimates until the next turn re-arms them. No
  migration or repair command is needed.
- Claude sessions you start yourself (not through `meridian claude`) can opt in:
  `CLAUDE_CODE_PLUGIN_DIRS="$(meridian idle mod-path)" claude`.

#### Rolling back

Rollback works. A 0.9 build ignores `~/.meridian/idle/` and logs
"Ignoring unknown Meridian config key" for the new tables while loading the rest
of your config (this is the 0.9 loader's observed behaviour for unknown tables;
the directory can also be deleted outright). Pi sessions started under 0.9 get
`_MERIDIAN_PI_SESSION_ROLE` again; nothing else reads `MERIDIAN_SESSION_ROLE`.
No data the harnesses keep is touched by this release.

## 0.9.1

### Pi spawned-run settlement

See [Harnesses](harnesses.md).

Managed Pi sessions now require a stable **Pi >=1.1.0 and <2**, for both native
TUI primaries and spawned RPC workers. Update Pi before launching either role.
Meridian rejects older, prerelease, unrecognized and newer-major versions during
runtime resolution, before model work. This matches the managed extensions'
peer contract; their development SDK is pinned to the qualified Pi 1.1.0.

The resolver also checks each role's required CLI flags. Spawned sessions still
validate the actual settlement event: missing/non-Boolean `aborted` fails closed
with `pi_invalid_agent_settled`. Pi 1.0.4 lacked that field; it is now refused at
launch rather than after spending model work.

A tool batch ending no longer means the parent is idle. Meridian waits for
native settlement and any open compaction; retries and queued continuations can
finish before completion is chosen. Active work clears the idle result-delivery
window, while genuinely idle undeliverable results still have a bounded failure.
This changes no private-file schema. Restart workers to load the new Python code;
do not replace their installed environment while they are running.

## 0.9.0

### Upgrading to 0.9: Pi task ownership and result delivery

See [Harnesses](harnesses.md).

Before reinstalling, finish or cancel managed shell tasks and spawned Pi runs,
then close Pi sessions loading Meridian's extensions. Start a new session after
installation: a running Pi process keeps its loaded bundles. Use one bundle
version per parent; old and new writers cannot safely share its private state.

Managed Bash now preserves task records across reload and restart. Same-process
`/reload` retains live process handles. After a process restart, previously
running tasks show `ownership_lost`; their recorded PID cannot prove ownership.
Inspect the old process manually, then use
`bash_manage({action: "detach", bash_id: "b-…"})` to release tracking. Detach
releases tracking; a live owner still cleans up its tasks on normal shutdown.
Kill and abort wait for owned POSIX process groups to exit before reporting
completion. Terminal history and consumption markers survive subsequent writes.

A terminal `bash_manage(wait)` persists `notification_consumed_at_ms` before
returning. Unattended background Bash and direct child results remain owed
until explicitly consumed or admitted as a specific native custom message.
Follow-ups wait for Pi to become idle, so an active tool wait can consume its
result before a completion notice enters the queue. `/ps` clear keeps unread
background completions; returned foreground results can be cleared.

Private coordination files under `pi-bash/<parent>/` now include:

- `delivery-receipts.json` (read-only since v0.18.0; `launch-receipts.json` replaces it,
  keyed by child and run): v1 parent and `messages`, mapping each delivery ID
  to its admitted work IDs. Queueing a message creates no receipt.
- `delivery-observations.json`: v1 parent and `observed_message_ids`, written
  by the Python runner when it observes that exact native admission event.
- `delivery-fault.json`: v1 parent, operation and error, preserving notification
  failures separately from shell execution failures.
- `observed-spawns.json` (retired in v0.18.0: neither read nor written here; the parent's
  `spawns/<parent>/observed-launches.json` replaced it): durable observed child IDs plus
  temporary wait leases bound to the caller's PID, birth time and expiry. Interrupted waits
  no longer suppress child completion permanently.

Valid existing v1 Bash records remain readable; no migration command is needed.
Missing receipt files leave unconsumed work eligible. The old
`last-notification.json` timestamp is ignored because it cannot identify which
result reached the model. A notice admitted by an older bundle may therefore
repeat once after upgrade. Present malformed or wrong-parent files block
completion with a bounded diagnostic rather than becoming empty work.
See the delivery contract (`src/meridian/pi_runtime/.context/delivery-contract.md` in the source tree)
for exact shapes and writers.

Hot reload preserves queued message ownership. Cold restart retries terminal
work without a receipt; waited or admitted work remains consumed. Native
admission, disk receipts and public RPC observation are separate stores. If
a process crashes after persisting a receipt but before Python observes its
event, completion fails closed with
`pi_evidence_unreadable: pi_delivery_event_unobserved: <delivery-id>` after the
fixed recovery window. Inspect the previous native session and result, then
start a fresh parent/session. Keep the receipt; deleting it or inventing an
observation loses the evidence needed to explain the interruption. This does
not guarantee atomic exactly-once delivery across a process crash.

#### Rolling back Pi bundles

Reusing this private parent state with 0.8.2 bundles is unsupported. A probe of
the actual 0.8.2 bundles against copied new state repeated both waited and
admitted notices, listed no recovered tasks, and discarded the old records on
its first write. Stop all writers before downgrading and use a fresh parent;
retain copies of task records and native transcripts for inspection. Reinstalling
the new version cannot recover history that an old writer has overwritten.

## 0.7.0

### What changed, and why

See [Troubleshooting](troubleshooting.md).

Each chat now stays bound to exactly one native Claude, Codex, OpenCode or Pi
session. Cursor chats are not bound. Logs, search, and archives use that harness's transcript instead
of a second Meridian copy. Search verifies matches against the transcript and
reports how many sources it searched. Meridian no longer writes `history.jsonl`;
those files accounted for 27 GB of the 29 GB in the author's
`~/.meridian/projects`.

### Before you upgrade

See [Troubleshooting](troubleshooting.md).

Upgrading is one-way. Once 0.7 runs a spawn in a project, 0.6.7 can no longer
list or read that project's spawns (see [Rolling back](#rolling-back-to-067)).

Check for work still running:

```sh
meridian spawn list
```

Let background or headless spawns finish, or cancel them before reinstalling.
Reinstalling replaces the tool environment underneath them, so they can die.
Interactive sessions survive the reinstall.

Install from PyPI:

```sh
uv tool upgrade meridian-cli
```

Or update a source checkout:

```sh
git pull
uv tool install --force . --no-cache --reinstall
```

### The first run

See [Troubleshooting](troubleshooting.md).

The first command in each project imports its existing chats once. Meridian
writes the import report under the runtime and prints a line like this to stderr:

```text
Imported native sessions for N of M existing chats; K left unbound (details: …)
```

Only chats with exactly one provable native session are bound. The rest stay
`[unbound]`; Meridian will not guess. On first indexed use, Meridian also builds
the schema-specific `history-index/history-v6.sqlite3` from authoritative files.
It takes a second or two, up to about 5 s on a 5.5 GB runtime. The 0.6.7 index,
`history-index/history.sqlite3`, is left alone, so a 0.6.7 process that survived
the reinstall can still finish. A spawn started by a still-running 0.6.7 process
after 0.7 built `history-v6.sqlite3` may not appear in `spawn list` or
`session browse` until you run `meridian session index rebuild` once.

### After upgrading

See [Troubleshooting](troubleshooting.md).

Run repairs after old processes have finished:

```sh
meridian doctor
```

Doctor catches chats that an older process was still writing during the
upgrade. `doctor` also binds old Pi chats once, when it can prove a match. (The
next interactive `meridian` launch does the same in the background.) A spawned
Pi chat is bound only when its spawn's session directory holds exactly one
session that matches the spawn's cwd and start time, and whose first message is
the spawn's prompt. When the prompt was not kept, the session's last reply must
match the report instead. Primaries shared one session directory in 0.6.7, so
they are never bound automatically. When doctor binds any, it prints a line
like:

```text
repaired: legacy_pi_sessions
legacy_pi_sessions: bound 63 old Pi chat(s) to their native sessions; 513 left unbound; inspect one with `meridian session repair cN` (e.g. c668)
```

On copies of the author's runtimes, this bound 155 of 770 old Pi chats. Most
of the rest had no recorded link to a spawn, or were primaries. The pass runs
once per chat; a second `doctor` reports nothing new.

Find chats that are still unbound. Primary chats show `unbound` in the `NATIVE`
column of:

```sh
meridian session browse --plain --limit 1000
```

Spawned chats do not appear there. The import report named in the first-run line
(`details: …`) lists every chat the import left unbound, and `doctor`'s
`legacy_pi_sessions:` line names one to start with.

Unbound means Meridian cannot prove which native conversation belongs to that
chat. If you know the native transcript path, you may still be able to read it
with `meridian session log --file PATH`. An unbound chat can never be resumed or
forked.

Inspect a chat and its candidate native sessions:

```sh
meridian session repair c123
```

For an unbound chat this is read-only. Each candidate lists its path, session
ID, header cwd and time, first-user-message excerpt, and whether cwd, time
window, prompt, or another binding matches. It prints the exact command to bind
a candidate. For a chat already bound, it prints the binding and says there is
nothing to repair.

Bind only after checking the evidence:

```sh
meridian session repair c123 --native /path/to/native-session
```

This binds with source `user_repair`. It supports native sessions from Claude,
Codex, OpenCode, and Pi. Meridian refuses if the chat is already bound, the file
is not a valid native session for that harness, another chat already owns the
native session, or the chat already records a different session ID. A cwd
mismatch or a session outside the time window requires `--force`:

```sh
meridian session repair c123 --native /path/to/native-session --force
```

Bindings are immutable: `--force` does not let you replace an existing binding.

### Keep transcripts you care about

See [Command reference](reference/commands.md), [Troubleshooting](troubleshooting.md).

Meridian no longer keeps its own copy of a conversation; the harness's
transcript is the only one. Harnesses can delete their own transcripts:
Claude removes sessions older than `cleanupPeriodDays`, which defaults to 30
days. Once a harness deletes a file, that chat reads as
`native_transcript_missing`.

To keep history longer, do either or both:

- Raise Claude's retention in `~/.claude/settings.json`, for example
  `{"cleanupPeriodDays": 365}`.
- Archive regularly. `meridian session archive --eligible --apply` captures
  each selected chat's exact native transcript into the archive ZIP, and
  those snapshots stay readable after the harness deletes the original.

### Archives made before 0.7

See [Command reference](reference/commands.md), [Troubleshooting](troubleshooting.md).

`meridian session import` and `meridian session restore` accept archives
written by 0.6.7. Those archives hold Meridian's old runner copy
(`history.jsonl`) rather than the harness transcript, and 0.7 does not read
that copy. So `session log` on an imported or restored 0.6.7 record says:

```text
error: c1 is historical and has no retained native snapshot
```

An archived chat that is still bound to its harness's own transcript reads
normally with `meridian session log cN` for as long as the harness keeps that
file. Otherwise, the old copy is still inside the ZIP at
`meridian-history-v1/records/<history-id>/aggregate/history.jsonl`; extract
it with `unzip` if you need it. Archives made by 0.7 contain the native
transcript and read back normally.

### Reclaim old runner files

See [Command reference](reference/commands.md), [Troubleshooting](troubleshooting.md).

Preview what can be removed:

```sh
meridian session archive --prune-runner-history
```

The command is a dry run. Add `--apply` to delete the listed files. By default,
it considers spawns finished more than 14 days ago; set `--after-days N` to
choose another age:

```sh
meridian session archive --prune-runner-history --after-days 30
meridian session archive --prune-runner-history --after-days 30 --apply
```

It removes only the retired runner streams (`history.jsonl` and
`last-observed-event.json`, including their attempt copies). A spawn must be
terminal, old enough, and have an exact readable native transcript for every
run source. Unresolved exits, missing transcripts, running spawns, and live
managed scopes are skipped. Meridian keeps native transcripts, reports,
lifecycle and control state, and all other files under each spawn. The command is explicit
and never runs automatically. `meridian doctor` does not delete these files.
`meridian doctor --prune` is different: it deletes whole spawn folders idle for
more than `state.retention_days` (30 by default), including each spawn's
record, prompt, report and any runner copy. The chats' native transcripts are
not touched.

### Behavior changes you'll notice

See [Command reference](reference/commands.md), [Troubleshooting](troubleshooting.md).

- `meridian session log` reads the native transcript. A `pN` view names its
  chat; for example: `p3 → c3 (entry chat; run predates exit tracking)` for a
  0.6.7 run.
- Session-search text output includes coverage. A complete run can say
  `Searched 1 sources (complete).`; incomplete sources are called out.
- `--fork` on a harness that cannot create a new native session now refuses.
  Cross-harness `--continue` also refuses instead of silently switching
  harnesses or starting fresh.
- `--prompt-file` and `-p` now reach interactive Claude, Pi, and OpenCode
  sessions.
- Pi and Claude runs can report verified exit-session changes. Missing exit-identity evidence
  is not a process failure: primary completion output shows the process result
  and the continue command without an `exit unresolved` line. `spawn show`
  reports `Exit-session identity: unverified` when proof is absent; JSON keeps
  the `unresolved` status. Identity mismatches and possible session changes
  still produce warnings. The recorded entry chat remains the continue target
  unless Meridian verifies an exit chat.
- `spawn show --json` includes `chat_id`, `continue_chat_id`, and `run_boundary`.
- `meridian session log --file history.jsonl` is refused: runner history is not
  a native transcript.
- `session search --include-archives` is removed. Corpus search includes bound
  archived chats by default; it does not search ZIP contents. The separate
  `session browse --include-archives` option remains for browsing archived rows.
- Guardrail scripts now receive `_MERIDIAN_GUARDRAIL_REPORT` and
  `_MERIDIAN_GUARDRAIL_CHAT_ID`; `_MERIDIAN_GUARDRAIL_OUTPUT_LOG` is removed.
- Archive ZIPs contain the exact native transcript as `native-transcript.jsonl`,
  not a runner-history copy. Import and restore read the archived snapshot, so
  its transcript remains available after transfer or restore.

### Known limits

See [Command reference](reference/commands.md), [Troubleshooting](troubleshooting.md).

- Claude session switches need a final launch-correlated hook receipt and a valid
  transcript. If hooks are disabled or no final receipt is written, continuation
  falls back to the entry chat; it cannot guess a post-`/clear` destination.
- Codex rollouts that Codex moved to `archived_sessions/` are not read yet, so
  those chats stay unbound; see
  [#528](https://github.com/haowjy/meridian-cli/issues/528).
- If the harness had already deleted an old chat's native file, the chat stays
  unbound and Meridian cannot display it. Its 0.6.7 runner copy,
  `spawns/pN/history.jsonl` under the project runtime, stays on disk (the prune
  skips it) until `meridian doctor --prune` removes the spawn folder. Read it
  with `jq` if you need it.

### Rolling back to 0.6.7

See [Command reference](reference/commands.md), [Troubleshooting](troubleshooting.md).

Downgrading is not supported. Once 0.7 has run a spawn in a project, 0.6.7
cannot read that spawn's state: `spawn list` fails for the whole project with
`Invalid authoritative history metadata`, and `spawn show` and `session log`
fail too. A 0.6.7 metadata rebuild stops at the first new row. The native
harness transcripts and spawn reports stay on disk, but only 0.7 can show them
through Meridian.

Only if you ran a 0.7 pre-release build: it may have migrated
`history-index/history.sqlite3` in place, making that index incompatible with
0.6.7. With old processes stopped, delete `history-index/history.sqlite3*`.
That fixes only the index; it does not make 0.6.7 understand rows 0.7 wrote.

See also [Commands](reference/commands.md), and
[Troubleshooting](troubleshooting.md).

### Old Pi chats show "unbound" after upgrade

See [Troubleshooting](troubleshooting.md).

Meridian 0.6.7 never recorded Pi session IDs, so after upgrading, `meridian session log cN` on an
old Pi chat can print `unbound: no verified native session for cN`.

`meridian doctor` (and the next interactive primary launch, in the background) runs a one-shot
recovery. It binds a spawned Pi chat only when its own spawn session directory holds exactly one
valid Pi session with a cwd matching the spawn and a start within two minutes of the chat or spawn
run. The session ID must be unclaimed, and its first user message must equal the retained prompt
(or, when no prompt was retained, its final reply must equal the report). Primaries shared one Pi
directory, so they are never bound automatically. When doctor binds any, it prints
`repaired: legacy_pi_sessions` and a `legacy_pi_sessions:` summary. Details: [After
upgrading](#after-upgrading).

For chats recovery cannot prove, inspect the candidates and bind the right file yourself:

```bash
meridian session repair c123                    # read-only: candidates, evidence, bind command
meridian session repair c123 --native <path>    # bind after validation
meridian session repair c123 --native <path> --force  # accept a cwd/time mismatch
```

A bound chat is never rebound, and a session bound to another chat is refused.

### Spawn state quarantined (pre-release 0.7 builds)

See [Troubleshooting](troubleshooting.md).

If you see ``Spawn state quarantined: …/state.json; run `meridian doctor` to migrate it``, or a
history-index initialization failure that names such a row, run `meridian doctor` once. It rewrites
rows written by a pre-release 0.7 build, and the history index retries initialization by itself
afterwards. A quarantined row without the doctor hint needs manual repair.

## 0.3.7

### The `agent_copy` fan-out key moved to `[settings.meridian.fanout]`

See [Configuration](reference/configuration.md#fan-out-agent-routing).

Fan-out agents moved from `[settings.meridian.agent_copy].fanout_agents` to the peer table
`[settings.meridian.fanout].agents`. The former `agent_copy` fan-out allowlist key is removed: if it
is present in `mars.toml`, Mars emits a migration warning pointing to
`[settings.meridian.fanout].agents` and ignores the old value.

## 0.0.34

### Spawn state moved to one file per spawn

See [Troubleshooting](troubleshooting.md).

After upgrading to a version that uses the v2 spawn state format, the first `meridian spawn` or
`meridian spawn list` call triggers a one-time migration. Meridian reads the legacy `spawns.jsonl`
event log, writes a `state.json` file for each existing spawn, and atomically archives the old file
to `spawns.legacy-v1.jsonl`.

**This is automatic: no user action is required.** Migration time scales with spawn history: a few
seconds for small histories, up to 2-3 minutes for very large ones. After migration, spawn
operations (including primary launch) are significantly faster.

Two files remain from the migration: `spawns/v2-format.json`, a marker whose presence means the v2
format is active, and `spawns.legacy-v1.jsonl`, the archived v1 event log. It is not read after
migration and is safe to delete to reclaim space.

### Telemetry moved under each project

See [Command reference](reference/commands.md#telemetry).

Segments written by versions before the per-project storage change live at
`~/.meridian/telemetry/`. They are read-only (nothing writes there anymore), visible through
`--global`, and age out through the normal retention policy (7 days / 100 MB). `meridian telemetry
status` reports a legacy count while any remain.

## 0.0.29

### `queued` and `finalizing` are gone

See [Delegating work](spawning.md).

`running` is the one active status for new spawns: they go from `running` straight to their
outcome. Spawns written by older builds can still show `queued` or `finalizing`, but `--status
queued`, `--status finalizing` and `--view queued` fail as unsupported. `spawn cancel` reports a
cancellation that did not finish within about 6 seconds as still finalizing. If the runner has died,
the status reads as crashed or cancelled; otherwise run `meridian doctor`.

## 0.0.1

### Permission naming

See [Agent profile reference](reference/agent-profile.md#permissions-by-harness).

Use `workspace-write` (not `space-write`) as the writable middle tier.
