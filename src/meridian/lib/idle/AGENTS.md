# Idle policy

Adapters report facts; idle core decides. Classify background work in `wake.py`
so only work that will wake the session holds a push. Permission notices are
stateless and do not alter an idle stretch.

A primary reopen closes its stretch before exec: exit hooks may not run after a
terminal is killed, and adapters cannot distinguish reload from resume. TTL
lookup uses the launch-recorded native store, not the current directory, which
may have changed.

`deadline.py` is the one rule for how long a cache lasts, for running and finished sessions:
what the session's record or its launch says (`CacheTtl.known`), then `ttl_seconds`, then the
adapter's estimate, then `HARNESS_CACHE_SECONDS`. The adapter's `cache_env` sets the lifetime at
launch and `detect_ttl` reads the saved copy (`cache_env` in `projection-manifest.json`) back; a
finished session has no environment to read, and the asking process's is someone else's.
Warnings never use the last step: `arm` stores no TTL when only the default is left.

The sidecar runs inside the TUI: contain sensor failures and keep diagnostics away from its
terminal. agy's runs in agy's user-wide Meridian MCP server (`harness/AGENTS.md`, `harness-mcp agy`): never
write to stdout there, it is the MCP transport; log to stderr. A crash there takes every held
conversation with it. [.context/CONTEXT.md](.context/CONTEXT.md) describes wake and reopen
behavior for Claude's mod; agy's sensor is `lib/harness/agy/idle.py`.

To test an idle stretch live, launch the TUI with `MERIDIAN_NOTIFY_PUSH_BACKEND=none`
and `MERIDIAN_NOTIFY_EMAIL_BACKEND=none`. Every interactive session counts as
primary, including one an agent starts in a private tmux, so otherwise its push and
cache warning reach Jimmy's phone and inbox. For agy, which `meridian agy` only prints,
set both variables on the `agy` process you run and add a `[[hooks]]` command on
`notify.your_turn` and `notify.cache_expiring` that records its stdin.
