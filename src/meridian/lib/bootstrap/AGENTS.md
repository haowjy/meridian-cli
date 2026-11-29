# Bootstrap

Read preparation uses `resolve_*`; `ensure_*` may mint identity or write state. One write
is the exception: `prepare_for_project_read` and `prepare_for_runtime_read` call
`record_project_root`, which records the folder the command runs in so a later `--project`
can find it. It never raises, because a failed write there would fail a read command
([../state/.context/CONTEXT.md](../state/.context/CONTEXT.md)).
Pass the same authority snapshot to config loading so paths cannot diverge from
a frozen or custom snapshot.

[.context/CONTEXT.md](.context/CONTEXT.md) describes the boundary.
