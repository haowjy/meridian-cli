# Smoke workflows

This directory contains CLI-visible checks that the default gate leaves out.  The
default safety boundary is **disposable state, no network, no harness process, and
no paid model**.

`test_mars_agents_query.py` exercises the installed `mars` binary and skips
when it is absent. To check that a native session stays resumable without
Meridian, `test_overlay_resume.py` starts a session through Meridian, then
resumes it with `claude` alone. It uses your real Claude login and a Haiku-class
model (about a cent a run).

## Tiers

| Tier | How to run | Cost and purpose |
|---|---|---|
| Default gate | `uv run pytest-llm` (see `tests/AGENTS.md`) | Fast automated contracts; `tests/smoke/` and `tests/e2e/` are outside `testpaths`. |
| Cheap executable smoke | `tests/smoke/scripts/cli.sh` | One local workflow: help/version, rootless helper commands, config CRUD, explicit `-C` project targeting, and empty-state JSON. Uses isolated HOME/XDG/Meridian/native stores; no harness/network/model call. |
| Full automated suite | `uv run pytest tests/` or `tests/smoke/scripts/extended.sh` | Includes `tests/extended/` and all integration tests. Skips `live` tests by default. |
| Live | `uv run pytest tests/smoke/test_overlay_resume.py --live` (or set `MERIDIAN_LIVE_TESTS=1` instead of passing `--live`); for manual checks, follow [Pi sessions](pi-manual.md), [Pi RPC quiescence](pi-rpc-quiescence.md), or [spawn return and report](spawn-return-report.md). | Opt in explicitly. Use disposable state and approve credential use, network access, and model cost before running the check. |

The executable smoke covers the local happy path. Use the live guides to check
native session boundaries, subprocess behavior, or reports as a person sees them.

## Safety contract

- Start in a fresh shell/subshell with `. tests/smoke/scripts/setup.sh`; it clears
  inherited `MERIDIAN_*`/`_MERIDIAN_*` context and native-store overrides,
  isolates `HOME`, XDG stores, Pi, Claude, Codex, OpenCode, and Meridian state,
  and leaves the caller's cwd unchanged.
- The setup prints only disposable paths. `SMOKE_ORIGINAL_HOME` is retained for
  humans who deliberately copy selected auth into the isolated store; it is
  never used implicitly. Call `smoke_cleanup` before leaving the shell.
- Use `--git` only for a disposable fixture. It disables system/global config,
  signing, and inherited git config overrides while setting a local identity.
- No command in the default tiers launches a native harness. Do not add a real
  model, remote, push, cache refresh, or credential path to an automatic check.

See [`scripts/README.md`](scripts/README.md) for setup details and the opt-in
Pi preflight. See [E2E workflows](../e2e/README.md) for live fork and OpenCode
orphan-cleanup checks.
