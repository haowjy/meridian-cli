# Content Meridian ships for Mars

Mars uses this directory for profile lookup and as a sync host layer.

- Lookups (launch bundles, `mars agents`, `mars skills`) get it as `--provided-root <this
  directory>`, the last layer of every by-name lookup (`mars_content_args` in
  `lib/catalog/mars_cli.py`). `meridian skills` reads `skills/` from the wheel itself
  (`lib/bundled_skills.py`).
- Every `meridian mars` command that syncs (`MARS_SYNCING_COMMANDS`, `meridian init`'s `add`
  and `link` included) gives it to the sync as `--provided-root meridian@<version>=<this
  directory>` (`provided_sync_args`): `skills/`, `agents/` and `hooks/` become the host
  layer, installed only into targets hosted by its plugin, today `.agy`.

`agents/` holds profiles only; any other `*.md` there, an `AGENTS.md` included, would be read as
an agent. The model-less `explorer`, `session-miner` and `web-researcher` profiles are
spawn defaults when there is no declared list. `inbox-router` is for meridian-comms.

`spawn.builtin_agents = false` passes Mars `--exclude-provided` for those three
(`DEFAULT_BUILTIN_SUBAGENTS`, through `mars_content_args` and `provided_sync_args` in
`lib/catalog/mars_cli.py`). `inbox-router` is never excluded: meridian-comms launches it by name.

- Pass this directory, never its parent. A sync's host layer is what this directory holds, so
  moving or emptying a subdirectory retracts it from every project's `.agy` on the next sync;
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
