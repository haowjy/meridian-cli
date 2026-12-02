# Meridian E2E workflows (opt-in)

Run these guides manually, with explicit approval for credentials and model
cost, an eligible cheap model, isolated native stores, and a timeout. They are
not part of pytest or the default gate.

- [Fork and continue](fork.md): start with the short happy path before checking
  rejections.
- [OpenCode orphan cleanup](opencode-orphan-cleanup.md): check that a backend
  does not outlive its worker. This guide terminates a worker by design; use a
  disposable process. It uses [`resolve-runtime-root.py`](resolve-runtime-root.py)
  to find the fixture project's runtime directory.

For a local workflow that needs no credentials or model calls, run
`tests/smoke/scripts/cli.sh`. See [Smoke workflows](../smoke/README.md) for the
automated and live tiers, including the [spawn return and report guide](../smoke/spawn-return-report.md).

## Isolation

From a fresh shell, source the shared helper rather than copying partial setup:

```bash
. tests/smoke/scripts/setup.sh       # add --git only for git scenarios
# work in "$SCRATCH"; the helper leaves the caller's cwd unchanged
smoke_cleanup
```

The helper clears inherited `MERIDIAN_*` and `_MERIDIAN_*` context, isolates
HOME/XDG/Meridian/native harness stores, and disables global/system git config
and signing for `--git`. Both control and task dirs are pinned to `SCRATCH`;
rebind both under `SMOKE_ROOT` when creating fixture subprojects. The caller's
cwd remains unchanged for source-package commands. `SMOKE_ORIGINAL_HOME` is
retained so a human can deliberately copy selected auth into an isolated store.
It is never an implicit credential source. Do not run an e2e block against a
real project or native store.
