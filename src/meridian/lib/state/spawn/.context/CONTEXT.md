# Spawn state

A terminal writer holds the launch lock as well as the mutation lock. Read-only
status projection cannot authorize cleanup or persist the outcome. Legacy
`runner_exit` is not the authority for a dead lock-backed launch. Unsupported rows are quarantined without rewriting them. Old rows need Meridian 0.29
`meridian doctor` before upgrading; this build reads only v3/v4 and requires a launch
lock for non-historical rows.

See [../AGENTS.md](../AGENTS.md) for lock order and
[history.md](../../.context/history.md) for history.
