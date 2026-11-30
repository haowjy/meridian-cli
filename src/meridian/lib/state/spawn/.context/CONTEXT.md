# Spawn state

A terminal writer holds the launch lock as well as the mutation lock. Read-only
status projection cannot authorize cleanup or persist the outcome. Legacy
`runner_exit` is not the authority for a dead lock-backed launch. Unsupported rows are
quarantined without rewriting them. Obsolete v2 rows and dogfood boundary fields need
`uvx --from meridian-cli==0.29.15 meridian doctor` in each project before upgrading.
This build reads v3/v4 rows even without a launch lock, preserving their stored status;
PID evidence cannot finalize them.

See [../AGENTS.md](../AGENTS.md) for lock order and
[history.md](../../.context/history.md) for history.
