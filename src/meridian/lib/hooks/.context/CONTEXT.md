# Hooks

Command hooks and machine-event rows share a canonical-user-file flag: only user
config can supply them. The file must be the canonical `user_only.user_config_path()`;
`--config` and `MERIDIAN_CONFIG` can name repository content, so a layer named `user`
is not enough. Lifecycle command rows are read once through
`read_user_only_section("hooks")`; every config layer supplies builtin rows only.
Commands from the canonical file still load when an override config is selected.
`samefile` identifies already-loaded command rows for diagnostics, never for command
execution. Machine-event validation uses the same canonical-file flag, not the layer
name. Project and local rows containing `command` are excluded before
validation and name overrides, including disabled rows and rows also naming a builtin.
They cannot replace a user's command. Ignored rows are inspection diagnostics, never
executable registry entries; manual `hooks run` must not revive them. The warning is
aggregated across project/local rows and uses `warn_config` so repeated loads print
once per invocation on stderr. Builtins still layer with their validated options.
There is no script-path or external-plugin hook kind; review this trust boundary
before adding an executable kind. The warning-to-error switch is in [TODO](TODO).

Runtime dispatch drops and reports invalid rows while preserving valid rows and
default overrides. Inspection reports all row errors. A removed event name or
`failure_policy` stays in `schema.py`'s `_REMOVED_*` tables after its deprecation window,
so the row fails naming what to do instead. Config a user may still have from the removed
`git-autosync` hook is not an error: its row is skipped (`_SKIPPED_BUILTINS`) and `remote`
and `exclude` are dropped (`HookSpec.config_ignored_keys`), each with a config warning
that says to delete it, so inspection still exits 0 and the other rows run. Notification
defaults are ordinary lowest-layer rows: a matching disabled row silences delivery.

External hooks inherit no registered payload variables from the caller; absent
fields must stay absent rather than carrying another hook's context.

A machine event (`EventSpec.machine`; today `inbox.received`) has no project. Its rows
are valid only in the user layer; elsewhere a command row is ignored and a builtin
row is invalid,
and `config.load_machine_hooks_config_report` reads that layer without opening a project
file: a repository must not be able to replace or stop a row the user put in their own
`~/.meridian/config.toml`. Its context has
no `project_root`, the runner then uses the home directory, and it takes no `interval`
(no runtime root to keep the state). `machine.launch_inbox_received` starts
`machine_event` detached, with stdio on `/dev/null` and `env_registry.session_free_env`:
a program that runs `meridian message inbox` and reads its output to end of file would
otherwise wait until every row finished, since the rows would hold the pipe open, and one
that does so while holding a lock would keep the lock that long. That process's stderr goes nowhere, so it records what each row did
in the inbox's hook log (`lib/inbox`), then prunes.

KB `hooks.md` holds the reasons behind hook failure handling, event naming and
the context sync daemon (`lib/autosync`).
