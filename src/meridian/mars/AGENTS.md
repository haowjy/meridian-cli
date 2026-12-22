# Content Meridian ships for Mars

Mars uses this directory for profile lookup and as a sync host layer.

- Lookups (launch bundles, `mars agents`, `mars skills`) get it as `--provided-root <this
  directory>` (`mars_content_args` in `lib/catalog/mars_cli.py`). Mars 0.50 ranks every kind in
  one order: project own > user own > host > project packages > user packages, and launch lookups
  read the winner `mars sync` recorded (reading host winners from `--provided-root` in place).
  `meridian skills` reads `skills/` from the wheel itself (`lib/bundled_skills.py`).
- Every `meridian mars` command that syncs (`MARS_SYNCING_COMMANDS`, `meridian init`'s `add`
  and `link` included) gives it to the sync as `--provided-root meridian@<version>=<this
  directory>` (`provided_sync_args`): `agents/` outranks project packages and user-level packages
  in every native agent folder the sync writes (`.agy/agents/`, and `.claude/agents/` and the like
  where `[settings.native_agents]` asks for copies); `skills/` and `hooks/` install only into
  targets hosted by its plugin, today `.agy`.

`agents/` holds profiles only; any other `*.md` there, an `AGENTS.md` included, would be read as
an agent. Agents here outrank every package's copy, so ship one only when
an install with no packages needs it or a program starts it by name. The model-less
`session-miner` is the spawn default when there is no declared list. `inbox-router` is for
meridian-comms.

`spawn.builtin_agents = false` passes Mars `--exclude-provided` for `session-miner`
(`DEFAULT_BUILTIN_SUBAGENTS`, through `mars_content_args` and `provided_sync_args` in
`lib/catalog/mars_cli.py`), bringing a package or `~/.mars` copy back everywhere. `inbox-router`
is never excluded: meridian-comms launches it by name.

- Pass this directory, never its parent. A sync's host layer is what this directory holds, so
  moving or emptying a subdirectory retracts its agents from every target holding them and its
  skills/hooks from `.agy` on the next sync;
  move it in one change with `provided_dir` in `lib/catalog/mars_cli.py`.
- Every `hook.toml` says `visibility = "exported"`, or the dependency reader skips it.
- `hooks/meridian-session/guard.sh` hard-codes the state paths in `lib/harness/agy/state.py`
  (requests, rows, `briefed` and `seen` markers, the inbox file, the child-result stamp and
  the `busy` file it creates on `PreInvocation`). Both the stamp and `busy` file are under
  `watch/`, the one subtree agy's sandbox can read. Change the paths together. `agy.json` names the events
  it runs for, and `lib/harness/agy/commands.py` (`HOOK_EVENTS`, which `hook.py` reuses) lists the same events. The entry name `meridian-session` must not collide with a
  user's hook in `.agy/`. Do not add the Meridian MCP server here: plugin tools
  change agy's prompt on turn two; Meridian registers the server in agy's user config.
- Skills follow [skills/AGENTS.md](skills/AGENTS.md).
