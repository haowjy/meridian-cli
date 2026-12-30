# Catalog context

## Mars roots

Mars chooses the root; Meridian never does. Every Mars call, launch bundle and passthrough
included, gets its place from `mars_location`: it runs in the caller's working directory, so a
relative path the caller typed (`meridian mars add ./x`) means what they meant, and a project
Meridian was told about (an explicit path or `MERIDIAN_PROJECT_DIR`) that the working directory
is not inside goes as `--root`. For Mars `--root` is only where its walk-up starts: Mars picks
the nearest `mars.toml`, else the user level for a lookup, and resolves a relative path from the
working directory when it exists there. Home is never a project, so a project named as exactly
home names none and gets no `--root` (Mars would otherwise open a leftover `~/mars.toml`, and
refuses `--root ~` from its next minor). Meridian does no walk-up of its own. A write with no project fails in Mars with `project_not_found` (`is_project_not_found`;
the passthrough's `add`/`link` gate keys on it). Where Meridian must know the root
(`config show`, `context`, `doctor`, the bootstrap store), it reads the `root` of Mars's
`--json` output (`MarsRoot`, `parse_mars_root`), from `mars agents list`; a listing without
`root` is malformed output, an error like any other. A launch lists
agents once (`try_mars_agent_inventory`, passed to `compile_prepared_policy_surface` and
`prepare_launch_surface`), for the bootstrap store, for whether the harness has native agent
copies, and for the store a replayed relative profile path resolves in. When Mars can't answer,
`MarsRootReport.error` carries why (no binary, or Mars's own message) and `doctor` and
`config show` warn with it.
Meridian reads installed files only where Mars points (an agent's `source_path`, the store
`root` names: a project's store is its documented `.mars/`, the user level is its own store at
`root.path`), and never Mars's state files (`native-agents.json`, `models-merged.json`, locks)
except `<project>/.mars/machine.lock`'s `[dependencies._provided-meridian]` row before a launch
(`host_sync_needed` in `mars_cli.py`) to decide whether an automatic `meridian mars sync` is
needed. Where the user level lives (`MARS_HOME`, else `~/.mars`) is Mars's rule;
Meridian never computes it. Launch bootstrap docs are read from
the store `root` names (`BootstrapRegistry`), since Mars reports no path for them; `meridian
init` reports content from `mars list --json` and runs `mars init`, which leaves an existing
project's setup alone, instead of checking for `mars.toml` itself. It passes `--link` names to
`mars init` unread: Mars checks them before it creates a project, so a wrong one leaves nothing
behind, `meridian.toml` included. `mars init` takes no `--provided-root`, so an `add` or `sync`
must follow it to install Meridian's bundle.

A `meridian mars` command someone types is the exception to the session's project winning: it
passes `--root` only when Mars finds no project from the working directory
([CLI context](../../../cli/.context/CONTEXT.md)). Launches and lookups must not follow it: a
spawn started from another repository still takes its agents, models and config from the
session's project.

## Models

Meridian defines no builtin model aliases. Mars resolution fails loudly when
Mars cannot run; alias inventory is then empty. Inventory is static, not live routing availability. Mars subprocesses allow 60
seconds because a cold models.dev refresh can be slow.

Cache-only and normal alias lookups have separate cache keys so a dry run cannot
suppress a later refresh within the same operation. Missing results are cached
for the operation as well.

Mars can prefix-match a literal model ID to a different ID. The direct resolution
helper checks the catalog for an exact literal match before accepting that result;
the catalog proves identity, not a harness route. Static aliases and exact-ID
matches can legitimately lack a harness.

## Agent profiles

`model-invocable` controls default subagent visibility, not whether a profile
can be loaded. Missing or non-boolean values default to true for compatibility.
See the [agent catalog](../../launch/.context/CONTEXT.md).

Meridian has no agent lookup of its own: Mars resolves every name, and Meridian parses
the file Mars chose (`parse_agent_profile` on the bundle's `agent_source_path`, or
`MarsAgentView.profile` in `ops/mars.py`, from `mars agents show`, where no bundle is built).
`subagents` is the one field not taken from the file: Mars sends the list with the user's
`[agents.NAME]` edits applied, and `parse_agent_profile` takes it as an argument. A second lookup could
pick a different file than the one that runs. Mars reads profile skills when building the
launch bundle for the same reason. Every by-name call to Mars sends `mars_content_args`
(`mars_cli.py`): this build's bundle directory as `--provided-root`, plus, with
`spawn.builtin_agents = false`, `--exclude-provided` for each of the three delegation profiles.
The bundle path never depends on config: a sync records it in `.mars/machine.lock`, and a plain
`mars sync` replays that path and the exclusions, so the path must outlive any cache.
Each caller passes the setting from the config it already holds: a launch from its config
snapshot, a lookup from the project's config, `meridian mars` from the level it acts on
(the user's, or the project Mars finds). A missing agent is `MarsAgentNotFoundError` on every path (spawn,
`--fork`, configured default) and carries Mars's message; Meridian adds only a hint that
holds for every layer. Meridian never words its own guess at which layer was searched.

Built-in profiles (`meridian/mars/agents/`) come from the provided (host) layer. Mars 0.50 uses one
layer order for every kind: the project's own `.mars-src` (and hand-written target agents without a
`# managed by mars` stamp), then the user level's own `.mars-src`, then Meridian's built-ins, then
project packages, then user-level packages. Launch lookups read the winner the last `mars sync`
recorded, reading host winners from `--provided-root` in place (falling back to `--provided-root`
only for names no sync recorded). Before a real launch in a project, `try_mars_agent_inventory`
checks `host_sync_needed` against `<project>/.mars/machine.lock` and runs `meridian mars sync` once
when the `[dependencies._provided-meridian]` row is missing, unparseable, points into legacy
`.mars/provided/`, or disagrees on `path`, `version`, or `exclude` (`exclude` from the config of
the Mars root the sync runs at, which is the config that sync reads). Every launch but a `--dry-run`
checks, a spawn's read-only preview included, since a foreground spawn launches what the preview
composed. A failed sync never stops the launch: it shows as the `mars_sync_failed` launch warning.
`sync_mars_project` prints one line on stderr before it waits, because it captures Mars's output. It
sets no time limit, since a healthy first fetch can be long: only Mars can tell a slow source from a
silent one, and it gives up on a silent one from 0.56.5. Mars stays in the launch's process group, so Ctrl-C reaches it and git can ask for a password.
An item that sync left out for another of the same name shows as `mars_sync_left_out`: Mars says so
only when it changes, so the next `meridian mars sync` would not repeat it.
Before the launch pipeline (and before `host_sync_needed`), a launch a person makes at a terminal
runs `update_packages` (`cli/package_update.py`), using `primary.auto_update` from the config of
the Mars root the update would change (so the setting belongs to the project whose files would be
written), with Mars's output on stderr.
The default is `sync`: a terminal launch by a person runs `mars sync --diff --json` to check for
pinned changes to `mars.toml`, `mars.lock`, `.mars-src/`, or linked targets without moving packages
to newer versions. Because rewriting skill or agent text on disk costs already-open Antigravity
sessions one uncached turn (and OpenCode on agent changes; Pi and Claude Code keep their
cache), `update_packages` reads live sessions directly from the project lifetime lock
(`project_lifetime_lock_path` plus `recent_claim_roots` covering the 120 s startup window before a
runner takes the lifetime lock, for an O(1) empty fast path) and per-spawn `launch.lock` files
(`lib/state/launch_lock.py`, reading `state.json` and `row_idle` — the same `spawn_idle` +
`cache_deadline` warm/cold estimate `meridian live` uses — only for exclusively held runners, and
treating unreadable/quarantined rows or missing estimates as warm) without opening
or building `HistoryIndex` (so upgrading from an older index schema never stalls a launch
rebuilding SQLite). It asks `[Y/n]` before syncing whenever any other open session in the project is estimated warm
(whatever its app, including `claude` and `pi`; sessions estimated cold do not trigger the prompt,
though the question still names cold sessions and says which apps lose their cache and which keep
it; permanent policy switch `_ASK_BEFORE_SYNC_ONLY_WITH_OPEN_SESSIONS` in `cli/package_update.py`).
With no other session open, or every open session estimated cold, pinned changes install without
asking. On `n` or timeout (15 s), nothing changes. Because `mars outdated --json` queries remotes live,
`sync` mode reads a per-project cache at `~/.meridian/projects/<id>/mars-outdated-cache.json`
(keyed by `mars.lock`'s SHA-256 so worktrees with identical lockfiles share hits, 1-hour TTL) and
refreshes it off the launch path via a detached `meridian.cli.package_update --refresh-outdated`
worker; the worker takes a non-blocking flock (so concurrent launches deduplicate refreshes), runs
Mars through `LaunchGate` (`lib/platform/launch_gate.py`) so child `git` stops on timeout, and
writes via `atomic_write_text` (`lib/platform/atomic.py`). `off` skips `update_packages` altogether.
The host-row check above still runs without asking in every mode (including `off`) so fresh clones,
Meridian upgrades, and `spawn.builtin_agents` changes stay synced. To avoid asking a `[Y/n]`
question that `try_mars_agent_inventory` would then overrule, `update_packages` checks
`host_sync_reason` (`lib/catalog/mars_cli.py`) up front: when a mandatory host sync is due, `sync`
mode and the pinned-only branch of `upgrade` mode print the reason plainly, name any open warm
cache-losing sessions (`agy`, `opencode`) without asking, and run `mars sync` directly (leaving
`.mars/machine.lock` current so the pipeline does not sync a second time). When optional upgrades
are also available in `upgrade` mode while a mandatory host sync is due (and not already declined),
the prompt offers `[Y/n]` (`n = sync without upgrading`) instead of promising nothing will change.
In `upgrade` mode one `mars upgrade --diff --json` checks `_Preview.has_changes` and optional entries
in `_Preview.dependencies_moved` (`offers`). If only pinned changes exist (`offers` empty), it
follows the same warm-session ask rule as `sync`. When optional version moves exist, it first checks
`~/.meridian/projects/<id>/mars-declined-upgrade.json` (keyed by `mars.lock`'s SHA-256, 24-hour TTL,
written atomically on `n`, `s`, or timeout): if every offered `(name, to)` matches the declined
record, the upgrade prompt is suppressed (falling through to mandatory host sync or pinned-sync
handling) until 24 hours pass, a newer version appears, or `mars.lock` changes. Otherwise it always
asks (even with no warm session open), checking `mars sync --diff --json` (with
`quiet_source_failure=True`) to see whether pinned changes are also waiting: `[Y/s/n]` when both
exist (`Enter` runs `mars upgrade`, `s` runs `mars sync`, `n` or timeout changes nothing) and
`[Y/n]` when only optional upgrades exist. The `--diff --json` preview goes through the sync's own
steps, so `has_changes` also covers a deleted `.claude/` file, an added target and a changed
`[settings.native_agents]`. The step sits in the CLI, before `begin_continue`, because a question
open inside the launch pipeline would hold the continue lock. A `--diff --json` preview holds
`.mars/sync.lock`, so both `_preview` and the background refresh worker run behind a `LaunchGate`,
which stops Mars and child `git` together on timeout or Meridian exit. Both `mars upgrade` and
`mars sync` leave a current host row, so `host_sync_needed` finds nothing to do afterward. Ctrl-C
during any check skips the rest of `update_packages` immediately without prompting; Ctrl-C while
`mars upgrade` is applying changes runs nothing more, so if Mars was writing, the harness launch
proceeds with part of the new release applied and the next sync or upgrade recovers Mars's journal
(`.mars/pending-canonical.json`). In `_preview(..., quiet_source_failure=...)`, `quiet_source_failure`
defaults to True for `upgrade` (and is passed as True for `upgrade` mode's auxiliary `sync`
preview), suppressing Mars exit code 3 (source failure: no network, refused password, deleted
repository) and timeouts so offline launches stay silent while printing one line on exit code 2
(config or resolution). For top-level `sync` (`quiet_source_failure=False`), cached packages need
no network, so `_preview` reports exit code 3 and timeouts (`mars sync did not finish (...). The
launch goes on.`) rather than hiding a failed required download.
Syncing commands pass the wheel's bundle as a host layer,
so the built-ins win in every native agent folder sync writes (`.agy/agents/`, and `.claude/agents/`
and the like where `[settings.native_agents]` asks for copies). `meridian skills` reads from the
wheel rather than the sync output.

## The environment Mars runs with

`mars_env()` (`lib/mars_launch.py`) builds the environment of every Mars subprocess.

- `MERIDIAN_MANAGED=1` is set unless the caller already set it, so an explicit outer value
  stands. Mars reads it as "Meridian reads agents from `.mars/agents/`" and suppresses native
  agent copies in harness directories (`.claude/agents/` and the like). The selective override
  is `[settings.native_agents] harnesses = [...]` in a Mars config (with optional
  `every_agent = true`); it materializes the qualifying copies for a listed harness that is an
  effective target, both under Meridian and outside it.
- `MERIDIAN_VERSION` carries Meridian's version.
- `MERIDIAN_DELIVERS_AGENTS` names harnesses whose profiles Meridian's plugin delivers itself.
  agy's native `--agent` needs `.agy/agents/`, so managed mode keeps those files by
  default. When agy's `custom_agent` setting is off the value is `agy`,
  and Mars writes no agy agent files and removes the ones it wrote. Only commands that write get
  it (`delivers_agents` is passed by them), so a malformed Meridian config never breaks
  `meridian mars models` and the other read-only commands. A Mars older than the variable
  ignores it.
- In Claude launches, generic native `Agent()` is allowed only when Mars installed at least one
  agent into `.claude`. `mars agents list` reports that from the last sync, whatever caused it
  (`[settings.native_agents]` in any Mars config layer, or a bare `mars sync` run outside
  Meridian). Without it the launch denies native `Agent` and points to `meridian spawn`.
  Claude's built-in agents (`Explore`, `Plan`, `General-purpose`) stay denied.
