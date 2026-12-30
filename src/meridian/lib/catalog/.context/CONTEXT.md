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
Before the launch pipeline (and before `begin_continue`), a launch a person makes at a terminal
runs `prepare_launch_packages` (`cli/package_update.py`), using `primary.auto_update` from the
config of the Mars root the update would change (so the setting belongs to the project whose files
would be written), with Mars's output on stderr. It is the sole owner of mandatory host syncs for
interactive primary launches: it checks `host_sync_reason` (`lib/catalog/mars_cli.py`) before
branching on `off` and hands `LaunchRequest.host_sync_handled = True` to `launch_primary`, so
`try_mars_agent_inventory` sets `sync_if_stale=False` and never double-syncs after an offline
failure or Ctrl-C (spawns, agent-placed launches, and `--no-input` keep `host_sync_handled=False`
and run the inventory-time host sync). When a mandatory host sync is due, `prepare_launch_packages`
prints the reason plainly, names any warm cache-losing sessions (from `HarnessContract.display_name`
and `HarnessContract.package_sync_cache_impact` in `lib/harness/adapter.py`) without asking, and
runs `meridian mars sync` once directly; in `off` and `sync` modes it stops there, while in
`upgrade` mode (if the host sync succeeded) it checks `_fresh_upgrade_offers` from the hourly
cache so fresh optional newer versions still ask `[Y/n]` without re-syncing.
For open sessions, `prepare_launch_packages` calls `open_sessions_in_project`
(`lib/ops/spawn/live_locks.py`), which shares `NEW_CLAIM_WINDOW_SECONDS` and
`project_lifetime_lock_held` with `lib/ops/spawn/read.py` for an O(1) empty fast path and scans
per-spawn `launch.lock` files directly (`lib/state/launch_lock.py`, reading `state.json` and
`row_idle` — the same `spawn_idle` + `cache_deadline` warm/cold estimate `meridian live` uses —
only for exclusively held runners, and treating unreadable/quarantined rows or missing estimates
as warm) without opening or building `HistoryIndex`.
Because `mars outdated --json` queries remotes live, both `sync` and `upgrade` read a per-project
cache at `~/.meridian/projects/<id>/mars-outdated-cache.json` (keyed by `mars.lock`'s SHA-256,
1-hour TTL) and refresh it off the launch path via a detached
`meridian.cli.package_update --refresh-outdated` worker behind a non-blocking flock, `LaunchGate`,
and `atomic_write_text`. Launches never run `mars upgrade --diff` on the launch path.
The default mode is `sync`: when no warm session is open, `prepare_launch_packages` runs
`mars sync --json` once directly (behind `LaunchGate`, silent when `has_changes` is false, printing
one summary line when changes were applied, or `mars sync did not finish (...). The launch goes
on.` on failure/timeout). When any other open session is estimated warm (whatever its app), it
previews with `mars sync --diff --json` and asks `[Y/n]` (naming cold sessions and each app's
measured cache behavior; `n` or 15 s timeout changes nothing). `sync` prints newer versions from the
cache (allowing a stale same-lock record while refreshing in the background).
In `upgrade` mode, `_fresh_upgrade_offers` reads `mars-outdated-cache.json` with
`allow_stale=False`: when missing or stale, it starts the background refresh and does not prompt
for upgrades this launch; when fresh, it checks
`~/.meridian/projects/<id>/mars-declined-upgrade.json` (keyed by `mars.lock`'s SHA-256, 24-hour TTL,
written atomically on `n`, `s`, or timeout; both JSON cache files read via `read_bytes()` into
`model_validate_json()` so damaged bytes never raise `UnicodeDecodeError`). If fresh non-declined
offers exist, `prepare_launch_packages` checks `mars sync --diff --json` locally to see whether
pinned changes are also waiting and `_execute_plan` prompts `[Y/s/n]` or `[Y/n]` (running
`meridian mars upgrade` on yes, and clearing the outdated cache if `mars upgrade` succeeds without
changing `mars.lock`). When no fresh upgrade offer is waiting (or every offer was declined),
pinned changes follow the same direct-vs-prompted warm-session sync path as `sync`. The step sits
in the CLI before `begin_continue` so a question left open never holds the continue lock, and every
unattended Mars call runs behind `LaunchGate` so child `git` stops on timeout or Meridian exit.
Ctrl-C during any check skips the rest of `prepare_launch_packages` immediately without prompting;
Ctrl-C while `mars upgrade` is applying changes runs nothing more and the next sync or upgrade
recovers Mars's journal (`.mars/pending-canonical.json`).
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
