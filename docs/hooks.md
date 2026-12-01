# Run your own commands on events

A hook runs a command when something happens in Meridian: a spawn finishes, a work item
is archived, a message lands in the machine's inbox. This page shows how to add one,
what it receives, and how to test it. Mars packages can also install harness hooks
(Claude, Codex, OpenCode, Pi); that is Mars's side, in its `config/` docs, not this page.

## Add a command hook

Put the row in `~/.meridian/config.toml`. This one saves the payload of every failed
spawn:

```toml
# ~/.meridian/config.toml
[[hooks]]
name        = "log-failed"
command     = "cat >> ~/failed-spawns.jsonl"
event       = "spawn.finished"
when.status = ["failure"]
```

Check it, then fire it by hand with a made-up event:

```bash
meridian hooks list
meridian hooks check
meridian hooks run log-failed --event spawn.finished
```

`hooks list` shows `log-failed  spawn.finished  external  user  enabled`. `hooks run`
prints the outcome and exit code, and the command received the sample payload on stdin
(the spawn in it has `id` `manual`).

**Command hooks load only from `~/.meridian/config.toml`** (under `MERIDIAN_HOME` if set).
A `command` row in a project's `meridian.toml` or `meridian.local.toml`, or in a file
named by `--config` or `MERIDIAN_CONFIG`, is ignored. `hooks list` shows it as
`ignored command hooks load only from user config`, and every command warns once on
stderr (`--json` stdout stays JSON). Hooks run outside the harness sandbox, so a row a
sandboxed session or a `git pull` could write would run shell commands as you. A project
file can still hold a `builtin` row (the only builtin is `notify`; see
[notifications](notifications.md)).

## Commands

| Command | Does |
| --- | --- |
| `meridian hooks list` | Every registered hook with its event, source and status, Meridian's default `notify` routes included |
| `meridian hooks check` | Validates the rows and exits non-zero on an error; an ignored row is listed, not an error |
| `meridian hooks run NAME [--event EVENT]` | Runs one hook now, past `interval` throttling. Rows with the same name, builtin, command, options and timeout count as one: without `--event` it runs once, as the last registered event. Add `--verbose` for captured output in JSON |

`hooks run notify` is refused: the builtin needs a real notification, so use
`meridian notify`. An `inbox.received` row can't run by hand either, because it has no
message.

## Events

| Event | Timeout | Fires when |
| --- | --- | --- |
| `spawn.created` | 30s | A spawn record is first written |
| `spawn.started` | 30s | A run starts: with `spawn.created` for a new spawn, alone for each `--continue` |
| `spawn.finished` | 60s | A run ends `succeeded`, `failed`, `cancelled` or `timed_out`, once per run; a continued spawn fires again under the same `spawn_id` with a new `event_id` |
| `work.created` | 30s | `meridian work start` creates an item |
| `work.activated` | 30s | `work start` or `work switch` resolves an item, or a primary launch attaches `--work` or `--from` work |
| `work.done` | 60s | `work done`, or an update to `done`, archives an item |
| `notify.your_turn` | 30s | The idle push is due |
| `notify.cache_expiring` | 30s | The prompt-cache warning is due |
| `notify.needs_permission` | 30s | Claude reports a permission prompt still waiting |
| `notify.manual` | 30s | `meridian notify` runs |
| `inbox.received` | 60s | A message is filed in this machine's inbox; a [machine event](#the-machine-event-inboxreceived) |

A hook failure is logged and the next hook runs; it never stops the event that fired it.
A primary launched with `--work` (or work inherited through `--from`) fires
`work.activated` after its session exists and before the harness starts, so a slow hook
there delays startup. Spawn event IDs are stable per run, so a repeated `spawn.finished`
for the same run can be deduplicated; work and notification IDs are new each firing.

## The row

| Field | Required | Default | Purpose |
| --- | --- | --- | --- |
| `name` | yes (unless `builtin`) | the builtin's name | Identifies the row; `hooks run NAME` |
| `command` | one of `command`/`builtin` | | Run with `sh -c`; user config only |
| `builtin` | one of `command`/`builtin` | | `notify` |
| `event` | yes (unless the builtin has defaults) | builtin's | The event that fires it |
| `enabled` | no | `true` | `false` turns it off without deleting it |
| `priority` | no | `0` | Higher runs first within one source |
| `timeout_secs` | no | the event's | Seconds before it is killed |
| `interval` | no | builtin's | Minimum time between runs: `30s`, `5m`, `2h` |
| `require_serial` | no | `false` | Block concurrent runs |
| `when.status` | no | | On `spawn.finished` only: `success`, `failure`, `cancelled`, `timeout` |
| `when.agent` | no | | Only for this agent profile (a notification's own agent, for `notify.*`) |
| `when.kind` | no | | On spawn events: `child`, `primary`, `streaming`; not on work events |
| `options.channels`, `options.priority` | no | | `notify` only; see [notifications](notifications.md) |

A condition an event can never supply (`when.status` outside `spawn.finished`, `when.agent`
on a work event) is a config error, and `failure_policy` is rejected. A row whose
condition the runtime context doesn't match is skipped. Layers apply `default < user <
project < local`: a row with the same name and event replaces the lower layer's, and
runs in that order, then by priority, then by declaration order.

Keep a `command` short. For anything longer, point it at a script:
`command = "./scripts/check.sh"` (a user hook that points into a repository still runs
that repository's script). `MERIDIAN_HOOKS_ENABLED=false` turns off all hook dispatch,
notifications included.

## What the command receives

One JSON object on stdin, plus environment variables (`MERIDIAN_HOOK_*`,
`MERIDIAN_PROJECT_DIR`, `MERIDIAN_SPAWN_*`, `MERIDIAN_ACTIVE_WORK_*`,
`MERIDIAN_NOTIFICATION_*`, `MERIDIAN_INBOX_MESSAGE_*`), each set only when the event has
that field. Meridian first removes every payload variable the caller had, so a missing
field never carries a stale spawn or work item. The payload (`schema_version` 4):

```json
{
  "schema_version": 4,
  "event_name": "spawn.finished",
  "event_id": "2bd5e40f-8282-52a6-bfdb-28c456300e53",
  "timestamp": "2026-10-18T18:42:00+00:00",
  "project_root": "/home/me/code/example",
  "runtime_root": "/home/me/.meridian/projects/mellow-hollow-brood",
  "spawn": {
    "id": "p12", "status": "success", "agent": "coder", "kind": "child",
    "model": "claude-haiku-4-5", "duration_secs": 4.2, "cost_usd": 0.01, "error": null
  },
  "work": {"id": "hook-event-names", "dir": "~/.meridian/context/mellow-hollow-brood/work/hook-event-names"},
  "notification": null,
  "inbox_message": null
}
```

`spawn`, `work` and `notification` are `null` when none of their fields is known; inside
a present block an unknown field is `null`. `inbox_message` (`id`, `path`) is set only for
`inbox.received`. Hooks run even in a directory with no Meridian state; only
`interval`-throttled hooks skip there.

## The machine event: `inbox.received`

`inbox.received` belongs to the machine, not a project, so its rows differ:

- **Only user config supplies them.** A project file can't add one, replace yours or break
  the event; a `command` row there is ignored, a `builtin` row on it is invalid.
- **No project.** `project_root` and `runtime_root` are `null`, `MERIDIAN_PROJECT_DIR` is
  unset and the command runs in your home directory. `inbox_message.id` and `.path` are
  also `MERIDIAN_INBOX_MESSAGE_ID` and `MERIDIAN_INBOX_MESSAGE_PATH`. The file at the path
  is the message as JSON: `text`, `from`, `received`, and when set `project`, `reply_to`
  and `via`. The text is another party's words: never run it as a command.
- **No session in the environment.** The row runs detached, with the filing command's
  environment minus the names Meridian gives a session (`MERIDIAN_SPAWN_ID`,
  `MERIDIAN_CHAT_ID`, `MERIDIAN_PROJECT_DIR`, and the rest). `PATH` is that command's; for
  a message from another machine it is an SSH command's, which leaves out what your shell
  profile adds. `~/.meridian/machine/bin/` goes first and holds only a link to `meridian`.
- **No `interval`.** A row with one is invalid.

The filing command doesn't wait for the rows. What each did (outcome, exit code, the last
1 KiB of stdout and stderr, load errors) goes to
`~/.meridian/machine/inbox/hook-log/<message id>.json`. This row offers every new message
to one running primary:

```toml
# ~/.meridian/config.toml
[[hooks]]
name    = "offer-to-dispatcher"
event   = "inbox.received"
command = "meridian inbox offer \"$MERIDIAN_INBOX_MESSAGE_ID\" c20417"
```

`c20417` is the chat ID of that primary (`echo $MERIDIAN_CHAT_ID` inside it). `offer`
refuses any other session, and the refusal is in the hook log. The row does nothing once
that session exits or moves to a new chat; change the ID when you start the next one. How
inbox messages are filed and taken: [messaging](messaging.md#the-machine-inbox).

## Python types

A hook is a command, not Python code: there are no script-path or plugin hook kinds. If
your command is a Python script that reads the payload, `meridian.plugin_api` has the
types and helpers. Import from it, never from internal modules. It has no version of its
own; use `meridian.__version__`.

```python
from meridian.plugin_api import Hook, HookContext, HookResult, HookOutcome, SpawnStatus
```

| Export | Is |
| --- | --- |
| `Hook` | A resolved row: `name`, `event`, `builtin`, `command`, `options`, `enabled`, `priority`, `require_serial` |
| `HookContext` | What a hook gets at run time: event, spawn, work item, notification, inbox message. `to_env()` gives the `MERIDIAN_*` variables as a `dict[str, str]`; `to_json()` gives the stdin string |
| `HookResult` | One run: `hook_name`, `event`, `outcome`, `success`, `skipped`, `skip_reason`, `warning`, `error`, `exit_code`, `duration_ms`, `stdout`, `stderr`, `details` |
| `HookOutcome` | `"success"`, `"failure"`, `"timeout"` or `"skipped"` |
| `HookEventName` | The event names in the table above |
| `SpawnKind` | `"child"`, `"primary"` or `"streaming"` |
| `SpawnStatus` | `"success"`, `"failure"`, `"cancelled"` or `"timeout"` |
| `NOTIFICATION_EVENTS` | The `notify.*` events, which carry `HookContext.notification` |
| `Notification` | `title`, `body`, `priority` (1-5), `email`, `label`, `attachments` (absolute paths) |

`HookContext` fields are the payload above, flattened: `event_name`, `event_id`,
`timestamp`, `project_root`, `runtime_root`, `schema_version`, `spawn_id`,
`spawn_status`, `spawn_agent`, `spawn_kind`, `spawn_model`, `spawn_duration_secs`,
`spawn_cost_usd`, `spawn_error`, `work_id`, `work_dir`, `notification`,
`inbox_message_id`, `inbox_message_path`. A field is `None` when the event doesn't carry it.
`HookResult.details` is a free mapping that a builtin may fill; today only `notify` sets
one key, `transports`.

Other helpers:

```python
from meridian.plugin_api import get_project_home, get_user_home
from meridian.plugin_api.git import generate_repo_slug, normalize_repo_url, resolve_clone_path
from meridian.plugin_api.config import get_user_config, get_git_overrides
from meridian.plugin_api.fs import file_lock   # cross-process lock for hooks that must not overlap
```

`get_project_home()` is the project's per-machine state root and `get_user_home()` is
`~/.meridian`. The git helpers are for hooks that work on a remote repository; the
`git` and `config` helpers import from their submodules and are not re-exported at the top.
The Python snippets here were not run.

## Related

- [notifications](notifications.md): the `notify` builtin, its default routes, silencing and rerouting.
- [reference/configuration.md](reference/configuration.md): where each config file is read.
- Hooks are CLI-only; the MCP server doesn't expose them.
