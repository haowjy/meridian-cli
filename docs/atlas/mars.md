# Mars

- View: where it runs

Mars is the package manager for agent profiles and skills, a separate Rust binary (repository
`mars-agents`, requires >= 0.56.2). It resolves the packages a project names into one store,
`.mars/`, and copies them into each harness's own directory, so a harness finds them as if
installed by hand. Packages stay harness-agnostic and work without Meridian. Meridian uses Mars
at every launch to learn what an agent is and how to route it. The numbered path is a
`mars sync`. Mars's own atlas covers its internals: `docs/atlas/` in mars-agents, unmerged as
PR #438. Its state machines sit beside its code (`src/sync/.context/state-machines.md` and the
index `.context/state-machines/index.md`).

```mermaid
flowchart LR
  person["person or agent<br/><small>mars sync, mars add</small>"]:::person
  manifest["mars.toml<br/><small>the packages, filters, targets, models</small>"]:::files
  sources["package sources<br/><small>git repos, local paths</small>"]:::external
  provided["Meridian's package<br/><small>agents, skills, hooks, shipped in the wheel</small>"]:::files
  subgraph marsbin["mars binary"]
    sync["sync<br/><small>resolve, build, plan, apply, finalize</small>"]:::service
    bundlecmd["build launch-bundle<br/><small>one agent's routing and policy</small>"]:::service
  end
  store[".mars/<br/><small>agents, skills, models-merged.json</small>"]:::store
  lock["mars.lock<br/><small>which version of each package</small>"]:::files
  targets["harness dirs<br/><small>.claude/ .codex/ .opencode/ .pi/ .agy</small>"]:::files
  meridian["Meridian<br/><small>runs mars for every launch</small>"]:::service
  person -->|"1. mars sync"| sync
  sync -->|"2. reads"| manifest
  sync -->|"3. fetches and prepares"| sources
  sync -->|"4. writes the canonical store"| store
  sync -->|"5. copies into"| targets
  sync -->|"6. records versions in"| lock
  meridian -->|"names it as --provided-root"| provided
  sync -->|"reads it in place"| provided
  meridian -->|"mars build launch-bundle --json"| bundlecmd
  bundlecmd -->|"reads agents, skills, models"| store
  %% at person 0 0
  %% at sync 330 0
  %% at manifest 660 0
  %% at sources 990 0
  %% at bundlecmd 330 170
  %% at store 660 170
  %% at targets 990 170
  %% at meridian 0 340
  %% at provided 330 340
  %% at lock 990 340
```

## person

Whoever changes the project's packages, usually through `meridian mars sync`, `add` or
`upgrade`. Explicit commands run without asking; a launch a person makes at a terminal uses
`primary.auto_update = "sync"` by default, running `mars sync --json` directly when no other
session is open or every open session is estimated cold, and previewing with
`mars sync --diff --json` before asking whenever any other live session in the project is estimated
warm (using the same warm/cold estimate `meridian live` shows, whatever its app), while reporting
newer versions from an hourly background `mars outdated --json` cache. When set to `upgrade`, it
reads the same hourly background cache without waiting on the network (starting a background
refresh and skipping the upgrade prompt when missing or stale), asks before running
`meridian mars upgrade` when a fresh record lists non-declined newer versions (remembering a
declined version for 24 hours per `mars.lock`), and follows the warm-session rule for pinned
changes; when set to `off`, it does neither (see
`docs/reference/configuration.md#package-updates-at-launch` for prompt options).

Every launch except `--dry-run` reads what the last sync left, and runs `meridian mars sync` once
before reading Mars only when `<project>/.mars/machine.lock` is missing or its
`[dependencies._provided-meridian]` row disagrees with the current bundle path, Meridian version, or
`spawn.builtin_agents` exclusions. A primary launch that no flag, setting or source session gives an
agent then asks `mars list --json` for `primary`, the default agent the last sync worked out from
the packages.

- Kind: person

## manifest

`mars.toml` (and an optional `mars.local.toml`): the dependencies, by git `url` or local `path`,
with filters, renames, the managed targets, model aliases and settings. Layers merge as user <
project < local < command line. Mars chooses the root: the nearest `mars.toml` above where it
runs, else its user level `~/.mars` (`MARS_HOME` moves it). Home's own `mars.toml` is never a
project. Meridian's old user root `~/.meridian/mars` is still read through 0.29.x while it exists,
with a warning; the next minor stops reading it.

- Kind: files

## sources

Where packages come from: git repositories, fetched and cached, and local directories. Each
package's manifest says what it holds: agents, skills, hooks, MCP servers, bootstrap docs.

- Kind: external

## provided

The Mars package Meridian ships inside its own install, `src/meridian/mars/`: Meridian's built-in
agents (`session-miner`, `inbox-router`), its skills for every
harness, and the hooks that register interactive agy sessions. The MCP server is registered in
agy's user config, not by Mars. Mars reads the package in place. Every passthrough command that
syncs (`sync`, `add`, `remove`, `upgrade`, `repair`, `link`, …, and `validate`) passes it as
`--provided-root meridian@<version>=<dir>`. Mars 0.50 ranks every kind in one order (project own >
user own > host > project packages > user packages), and sync writes the built-in agents to every
native agent folder it writes (`.agy/agents/`, and `.claude/agents/` and the like where
`[settings.native_agents]` asks for copies). `.agy` gets Meridian's skills and hooks. Agent and
skill lookups and the launch bundle pass the directory as `--provided-root` too; Mars reads the
winner sync recorded (serving host winners from `--provided-root` in place, and falling back to it
only for unrecorded names). With `spawn.builtin_agents = false`, every one of these calls also
passes `--exclude-provided` for `session-miner`, bringing a package
or user-level copy back everywhere; Mars keeps a sync's exclusions in `.mars/machine.lock`, so a
plain `mars sync` leaves it out too. `meridian skills` reads the skills from the wheel.

- Kind: files
- Paths: `src/meridian/mars`, `src/meridian/lib/bundled_skills.py`, `src/meridian/cli/mars_passthrough.py`
- Drift: Each passthrough command that syncs tells Mars which harnesses' agents Meridian delivers itself. With agy's custom-agent setting off, `MERIDIAN_DELIVERS_AGENTS=agy` suppresses `.agy/agents/`; by default the setting is on and Mars writes those files.

## sync

One `mars sync` is one durable transaction under `.mars/sync.lock`. It loads the config and the
lock, resolves and prepares every package, builds the target tree, plans installs, updates and
conflicts against the lock and the disk, writes the canonical store, copies it to the targets,
and writes `mars.lock` and `.mars/machine.lock`. Every phase before the apply is read-only. A kill
mid-write leaves `.mars/pending-canonical.json` or `.mars/pending-targets.json`, which the next sync checks and finishes.

- Kind: service

In 0.41.0 a skill a package names but doesn't have fails resolution (`skill not found`).
mars-agents PR #483, unreleased, turns that into a `missing-skill` warning at install and keeps
`mars check` strict.

Code (mars-agents): `src/sync/`, `src/resolve/`, `src/lock/`, `src/target/`.

## bundlecmd

`mars build launch-bundle --json`: for one agent, the routed model and harness, the effort,
approval, sandbox and network policy, typed tool rules, the loaded and missing skills, where each
came from, and the agents it is offered to start. Meridian requires at least Mars 0.56.2 and
bundle schema 5.

- Kind: service
- Paths: `src/meridian/lib/launch/bundle_adapter.py`

Code (mars-agents): `src/build/bundle.rs`.

## store

`.mars/` in the project, or `~/.mars` itself at the user level: the compiled agents and skills,
`models-merged.json`, staging and the write journal. Meridian learns which store from the `root`
in Mars's `--json` output and reads only skills' `resources/BOOTSTRAP.md` there, plus
`machine.lock`'s `[dependencies._provided-meridian]` row before launch to detect a stale host sync.
Agents, skills and models come from Mars commands.

- Kind: store
- Paths: `src/meridian/lib/catalog`

## lock

`mars.lock`, committed: each dependency's resolved version or commit. In a project whose
`mars.toml` sets `min_mars_version` to 0.57.0 or newer (lock version 4), it holds nothing else, so
it is the same on every machine. In any other project it also records what the last machine to sync
installed: each item with its source checksum and outputs, the target config entries, and the
model-alias winners. Each machine keeps its own complete record of that in `.mars/machine.lock`.
Both are written sorted and atomically.

- Kind: files

## targets

Each harness's own directory in the project. Mars writes and removes only the files a package
ships, leaving files a user adds inside an installed skill directory alone. An installed file
someone edited by hand is kept with a `target-divergent` warning until its package changes it
(or sync runs with `--force` or `mars repair`), when sync warns and saves the edited copy under
`.mars/conflicts/` before replacing it; `.mars/machine.lock` records which files are Mars's.

- Kind: files

## meridian

Meridian's side, which runs `mars`: the catalog (`mars agents show`, `mars agents list`,
`mars models`, `mars models resolve`) and the launch (`mars build launch-bundle`), listing agents
once per launch. It runs Mars in the working directory and lets Mars choose the root. It passes
`--root` only as where Mars's walk-up starts, when Meridian's project is one the working
directory is not inside (an agent in a worktree). `meridian mars ...` first asks Mars for a
project from the working directory, and passes `--root` only when there is none. `lib/catalog/mars_cli.py` holds where Mars runs and what a
lookup or sync adds. `lib/mars_launch.py` finds the binary (its own install environment, then
`PATH`) and builds the environment every Mars command runs with (`mars_env()`:
`MERIDIAN_MANAGED`, `MERIDIAN_VERSION`). `meridian mars ...` passes any command straight
through; `meridian mars hook` execs Mars before the CLI loads. In the unreleased Rust command line,
`crates/meridian/src/mars_command.rs` execs Mars for every command. It adds only `MERIDIAN_MANAGED` and, outside of any
project, the session's as `--root`.

- Kind: service
- Paths: `src/meridian/lib/catalog`, `src/meridian/lib/mars_launch.py`, `src/meridian/lib/ops/mars.py`, `src/meridian/cli/mars_passthrough.py`, `crates/meridian/src/mars_command.rs`
