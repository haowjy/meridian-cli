# Configuration

Meridian now has two configuration surfaces:

- **Mars config** (`mars.toml`, plus local Mars overlays) owns package content:
  dependencies, materialization targets, model aliases/catalog settings, project
  routing defaults, and per-agent runtime overlays.
- **Meridian config** (`~/.meridian/config.toml`, `meridian.toml`,
  `meridian.local.toml`) owns Meridian CLI/runtime behavior: timeouts, output,
  state retention, work/context/workspace roots, hooks, harness defaults, and
  primary-session defaults.

Mars chooses the root: the nearest project `mars.toml`, else your Mars user level
(`~/.mars/`). A project's sync installs your user-level packages beside its own, the
project's winning a name both have; outside a project, Mars reads the user level's store. The
copies built into Meridian answer only names neither holds. Project routing config, targets,
aliases, and the models cache come from the root Mars chose.
Harness-specific directories such as `.claude/`, `.codex/`, `.opencode/`, and
`.pi/` are Mars targets, not Meridian discovery roots.

## Quick Start

```bash
meridian
meridian config show
meridian config init
meridian mars models list
```

Put routing/package changes in `mars.toml`:

```toml
[settings]
targets = [".claude", ".codex", ".opencode"]
default_model = "gptmini"
default_harness = "codex"

[models.gptmini]
provider = "openai"
model = "gpt-5.4-mini"
harness = "codex"

[agents.reviewer]
model = "gptmini"
effort = "medium"
approval = "auto"
```

## Repository Layout

`meridian.toml` is the committed project anchor. Its machine-managed identity is precedence-exempt:

```toml
# managed by meridian — do not edit
[project]
id = "calm-river-stone"
```

The ID keys all mutable state outside the repository:

```text
~/.meridian/projects/<id>/    # runtime, locks, caches
~/.meridian/context/<id>/     # default work, archive, and KB roots
```

A directory with `meridian.toml` or `mars.toml` uses **committed identity**. The
machine-managed ID is stable across moves and is shared by clones and worktrees
when `meridian.toml` is committed. A `mars.toml`-only project is committed but
unminted; its next Meridian write adds the ID to `meridian.toml`.

`name` in the same table is the project's display name, shown beside its ID (`project_name`
in `meridian context --json`, `spawn list` and the inbox). It is optional, need not be
unique and resolves nothing; without it the name is the folder's name. Meridian reads it
from the folder `--project <id>` would pick, so a linked worktree shows its checkout's
name, and keeps it when it adds the ID. Like `id`, it is read from `meridian.toml` only:
a `[project]` table in `meridian.local.toml` is ignored. A value that is not a string, is
empty, holds a control character (a line separator or bidi control counts) or is over 100 characters is ignored with a warning naming
the file and why. A Meridian build older than 0.29 can't add an ID
to a `[project]` table that holds only a `name`, so where one shares the folder, set `name`
after the ID exists.

```toml
[project]
id = "calm-river-stone"
name = "Billing service"
```

An ID you set by hand is one or more components joined by `/` (`team/proj`), each
printable, none of them empty or starting with `.`, at most 255 characters in all, and
not starting with `adhoc.`. Every command in a project whose ID is outside that form fails
with an error naming `meridian.toml` and the value.

A directory with neither marker uses **ad-hoc identity**, derived from its
canonical path. Reads create nothing. The first runtime write materializes state
under `~/.meridian/projects/adhoc.<slug>.<hash>/` and default context under the
matching `~/.meridian/context/adhoc.<slug>.<hash>/`; Meridian never writes into
the bare directory. Moving it changes its ad-hoc identity.

`meridian init` and `meridian config init` atomically write the scaffold and a
committed ID. The committed project starts clean: **spawns, sessions, and work
items from before init are not carried over.** The command names the old ad-hoc
root, which remains untouched until retention reclaims it. No state or generated
`.gitignore` lives in a repo-local `.meridian/` directory.

`meridian doctor --global` lists every materialized ad-hoc root with its ID,
origin path, reason, last activity, size, and whether it is prunable. Ad-hoc
roots become prunable after 30 days without a write under their runtime or
context root or a later recorded spawn or session timestamp. Roots whose source
path is gone or now contains a marker use the shorter of that window and 7 days.
Set `state.adhoc_retention_days` in
`~/.meridian/config.toml` (not project config) or use
`MERIDIAN_STATE_ADHOC_RETENTION_DAYS`; `-1` disables ad-hoc pruning and `0`
reclaims as soon as the root is quiescent and its latest activity is over an
hour old.
`--prune` removes only roots reported as prunable, deleting the matching runtime
and context roots together.

## `meridian.toml` Keys

Use `meridian.toml` for Meridian runtime behavior only. Do **not** put
`[agents.<name>]`, `default_model`, or `default_harness` here; those belong in
Mars config.

Canonical keys accepted by `meridian config set/get/reset`:

| Key | Type | Purpose |
|---|---|---|
| `defaults.max_depth` | int | Max zero-based delegated spawn depth |
| `environment.ignore_direnv` | bool | Undo inherited direnv environment changes before harness launch (default `false`) |
| `timeouts.kill_grace_minutes` | float | Grace before force-kill (minutes) |
| `timeouts.guardrail_minutes` | float | Guardrail timeout (minutes) |
| `timeouts.startup_minutes` | float | Startup-phase timeout for backend boot, connection, and session handshake (minutes) |
| `timeouts.wait_minutes` | float | Default `spawn wait` timeout (minutes) |
| `timeouts.pi_child_wave_timeout_seconds` | float | Pi spawn-watch tracked-child wave timeout (seconds; default 300 when unset) |
| `timeouts.resident_deadline_seconds` | float | Child idle limit (seconds without harness activity before one nudge; defaults to the calling harness's wait-yield interval) |
| `timeouts.resident_rearm_budget` | int | Maximum `spawn rearm` grants (nonnegative; unlimited when unset) |
| `timeouts.pi_task_ping_interval_seconds` | float | Pi background-task ping interval (seconds; extension default when unset) |
| `harness.claude` | str | Default model for Claude harness |
| `harness.codex` | str | Default model for Codex harness |
| `harness.opencode` | str | Default model for OpenCode harness |
| `harness.opencode.version` | `auto` \| `v1` \| `v2` | OpenCode backend version (default `auto`) |
| `harness.agy.custom_agent` | bool | Run the profile as an agy custom agent (`--agent`). Off by default because Google bills custom-agent conversations at about 4x the Gemini quota since agy 1.5.17; off, the session runs agy's default agent and Meridian's plugin delivers the profile ([Antigravity](antigravity.md#the-profile-without---agent)). Takes effect at the next `meridian mars sync` and fresh `meridian agy` launch. Env: `MERIDIAN_HARNESS_AGY_CUSTOM_AGENT` |
| `output.show` | array[str] | Stream categories shown |
| `output.verbosity` | str\|null | `quiet\|normal\|verbose\|debug` |
| `state.retention_days` | int | TTL for stale state pruning (`-1` = never, `0` = immediate, default `30`) |
| `spawn.default_wait_yield_seconds` | float | Default yield interval for `spawn wait` (seconds) |
| `spawn.min_wait_yield_seconds` | float | Minimum yield interval for `spawn wait` (seconds) |
| `primary.autocompact` | int | Context-token compaction threshold for the primary session (minimum 1000) |
| `primary.autocompact_pct` | int | Context-window percentage for primary-session compaction (1–100) |
| `experimental.skill_delivery` | `inline` \| `named` | How loaded skills reach the prompt (default `inline`; experimental) |

One machine-wide key is intentionally not exposed through project-scoped
`config set/get/reset`:

| User config key | Type | Purpose |
|---|---|---|
| `state.adhoc_retention_days` | int | TTL for quiescent ad-hoc roots, counting any write under the runtime or context root (`-1` = never, `0` = one hour after the latest activity, default `30`; gone/shadowed paths use the shorter of this value and `7`) |

It is accepted only from `~/.meridian/config.toml` (or `MERIDIAN_CONFIG`) and
`MERIDIAN_STATE_ADHOC_RETENTION_DAYS` for doctor retention decisions. A value
in the current project's `meridian.toml` is ignored by the machine-wide scan.

The following harness runtime-bundle settings are TOML-only; generic
`config set/get/reset` does not yet support them:

| Key | Type | Purpose |
|---|---|---|
| `harness.claude.spawn_watch.enabled` | bool | Loads `meridian-spawn-watch` for interactive Claude primaries (default `true`) |
| `harness.pi.load_all_pi_extensions` | bool | Retain ambient extensions in spawned RPC and scan `extra_extension_paths` in both roles (default `false`; primary always retains native discovery) |
| `harness.pi.extra_extension_paths` | array[str] | Extra extension roots scanned only when `load_all_pi_extensions = true` (default: Pi user extension dir) |
| `harness.pi.background_tasks.enabled` | bool | Toggles `managed-bash` in primary and spawned sessions (`bash` / `bash_manage`, `/ps*`; default `true`) |
| `harness.pi.spawn_watch.enabled` | bool | Toggles the `meridian-spawn-watch` extension (`/spawn` spawn discovery + wait; default `true`) |
| `harness.pi.disable_managed_bash` | bool | **Legacy** — same as `background_tasks.enabled = false` |

Pi's `session-boundary` extension is always loaded in both roles; it has no config
toggle. It records launch-correlated native lifecycle evidence for post-exit session
verification. See the [Pi extension guide](../src/meridian/pi_runtime/README.md).

### OpenCode versions

OpenCode 2.x is the supported target. `harness.opencode.version = "auto"` (the
default) probes `opencode --version`; a 1.x install still works as a frozen
fallback with no new features and push-only idle.

### Experimental skill delivery

`experimental.skill_delivery` chooses how the skills an agent profile `load`s
reach the prompt:

- `inline` (default) — each skill's full text, after the profile body.
- `named` — the same type groups and headers, but one line per skill naming
  `/name` and the path to its `SKILL.md`, telling the agent to read it now, so
  the text comes from disk instead of the prompt.
  Skills with a `variants/<harness>/SKILL.md` are the exception: inline mode
  delivers the variant body, but Mars reports only the base file, so named mode
  points the agent at the base `SKILL.md`; avoid comparing the modes on such a
  skill.

The `# Available Skills` listing is the same in both modes. Set it per run with
`MERIDIAN_EXPERIMENTAL_SKILL_DELIVERY=named` to compare token use and cost
without editing config, or in `meridian.toml`:

```toml
[experimental]
skill_delivery = "named"
```

`--continue` reuses the loaded skills recorded at its source launch and replays
that launch's mode, even if the environment variable is unset; a snapshot written
before the mode was recorded replays as `inline`. A fork is a new launch and uses
the current setting.

The pointer paths are absolute. Run the comparison in a project with its own
`mars.toml`: outside one, skills come from the Mars user level's store
(`~/.mars/`), which sits outside the directories a harness is granted, and a strict permission mode may
refuse to read them.

## Ignoring direnv during harness launches

To keep project-local credentials and other direnv exports out of harnesses:

```toml
[environment]
ignore_direnv = true
```

This uses the normal user, project, and local config inheritance. Override it with
`MERIDIAN_IGNORE_DIRENV=true` or `false`, or with `--ignore-direnv` /
`--no-ignore-direnv` on `meridian` and `meridian spawn`. CLI wins over environment,
then local, project, and user config. The generic `meridian config get/set/reset`
commands support `environment.ignore_direnv` through the same catalog entry.

Meridian resolves the setting first, then asks direnv to undo its recorded changes
before constructing the harness environment. Added variables are removed;
overwritten or deleted variables, including `PATH`, are restored. The working
directory stays the same. Explicit launch environment overrides are applied afterward.
The resolved setting is passed to descendants, including when direnv supplied the
setting itself.

When `DIRENV_DIFF` is absent, restoration is a no-op. When it is present, direnv
must be installed and its recorded diff valid; restoration failures stop launch.
The restoration target is `/`, which must contain neither `.envrc` nor `.env`.
This controls inherited environment only: shell hooks or tools that load `.env`
again can reintroduce those values.

## Notifications and idle sessions

Every notification is a hook event: `notify.your_turn` (the idle "your turn"
push), `notify.cache_expiring` (the idle cache warning),
`notify.needs_permission` (a still-waiting Claude permission prompt), and
`notify.manual` (`meridian notify`). The built-in `notify` hook delivers them
through the transports configured in `[notify]`; see
[Routing and extending notifications](#routing-and-extending-notifications) to
change where each one goes or add your own channel.
The `notify.*` prefix means the event carries a notification payload.

### `[notify]`

| Key | Default | Environment variable | Meaning |
|---|---|---|---|
| `push_backend` | `"ntfy"` | `MERIDIAN_NOTIFY_PUSH_BACKEND` | `ntfy` or `none` |
| `email_backend` | `"gmail"` | `MERIDIAN_NOTIFY_EMAIL_BACKEND` | `gmail`, `smtp`, `ntfy`, or `none` |
| `include_messages` | `true` | `MERIDIAN_NOTIFY_INCLUDE_MESSAGES` | Include idle excerpts and permission-prompt text in notifications |
| `ntfy_server` | `"https://ntfy.sh"` | `MERIDIAN_NOTIFY_NTFY_SERVER` | Base URL for the ntfy server |
| `ntfy_topic` | unset | `MERIDIAN_NOTIFY_NTFY_TOPIC` | ntfy topic; an unset topic disables ntfy delivery with a warning |
| `email_to` | unset | `MERIDIAN_NOTIFY_EMAIL_TO` | Email recipient |
| `email_from` | unset (uses `smtp_user`) | `MERIDIAN_NOTIFY_EMAIL_FROM` | Email sender |
| `smtp_user` | unset | `MERIDIAN_NOTIFY_SMTP_USER` | SMTP login; also the default sender |
| `smtp_host` | `"smtp.gmail.com"` | `MERIDIAN_NOTIFY_SMTP_HOST` | SMTP STARTTLS host; the `gmail` backend always uses Gmail's host |
| `smtp_port` | `587` | `MERIDIAN_NOTIFY_SMTP_PORT` | SMTP STARTTLS port; the `gmail` backend always uses port 587 |
| `smtp_password_file` | unset | `MERIDIAN_NOTIFY_SMTP_PASSWORD_FILE` | File containing the SMTP password |

To run your own program on a notification, add a command hook; see
[Routing and extending notifications](#routing-and-extending-notifications).
The ntfy backend tags each message with the event name. Delivery is attempted
once per selected backend; one backend failing does not prevent the other from
running.

Notification titles name the sender: the reason in brackets, then the tmux
session when available, then the agent and harness, as in
`[idle] a2: tech-lead (claude)`. With no agent, the harness appears alone
(`a2: pi`); outside tmux, the terminal prefix is omitted. The other automatic
reasons are `[cache warning]` and `[permission]`. Idle and cache-warning titles
end with the remaining cache lifetime, computed at send time:
`[cache warning] a2: tech-lead (claude) 48 min until cold`, or
`est. 18 min until cold`.
Claude's observed TTL and Pi's Anthropic retention use an unqualified countdown;
OpenAI heuristics and configured/default TTLs use `est.`. An unknown TTL has no
countdown. Under a minute reads `<1 min until cold`; an elapsed deadline reads
`cache cold` (still qualified with `est.` for estimates).

Bodies carry the message: the warning details and message excerpts labelled
`You` and `Assistant`, then a last line naming the sender with its current work
item (`a2: tech-lead (claude) on work: "idle-cache-notify"`, or
`in project: "<project>"` without one). The work item is the session's current
one when the notification is sent.

In permission notices the body contains the harness notification text. With
`include_messages = false`, the body is the generic `Permission prompt waiting`
instead.

A notification names the primary session the human talks to. When a spawned
agent sends one, the title and work item are those of its nearest primary
ancestor, and the body's last line adds the child:
`a2: tech-lead (claude) on work: "x", from child p12 coder (codex)`. When no
primary ancestor can be read, the notification names the spawn itself.

Excerpts are plain text, whitespace-collapsed, and shortened before storage.
Because they leave the machine through ntfy or email, set
`include_messages = false` to omit both. `meridian notify` titles have no reason
tag: the sender, then the first argument (`a2: tech-lead (claude) Review ready`). The body holds any detail,
then the same sender-and-work line.

Put SMTP credentials in `smtp_password_file` and set its mode to `0600`.
Meridian refuses a password file readable by the group or other users. The
fallback `MERIDIAN_NOTIFY_SMTP_PASSWORD` is read only when no password file is
configured. It is deliberately not a TOML key: every spawned agent inherits the
variable and can write it into a transcript, so use it only when that exposure
is acceptable.

For the `gmail` backend the password must be a Google app password, not the
account password: turn on 2-Step Verification for the account, create an app
password at <https://myaccount.google.com/apppasswords>, and store it in
`smtp_password_file`. `smtp_user` is the Gmail address that owns the app
password and is the default sender; `email_to` can be any address. Check the
setup with `meridian notify "test" --json`: `"channel": "notify", "status":
"sent", "transports": ["gmail"]` means the default route delivered, and an error starting `gmail:` with
`535` means the app password is wrong or 2-Step Verification is off.

### Routing and extending notifications

Notification events go through the normal [hooks](hooks.md) system: `[[hooks]]`
rows layer user < project < local, `when.agent` matches the notifying
session's agent, `interval` throttles, and `enabled = false` turns a row off.
`MERIDIAN_HOOKS_ENABLED=false` therefore turns off every notification.

**Default routes.** Meridian supplies a hook named `notify` on each notification
event (source `default` in `meridian hooks list`), below every config layer. As
with any hook, a config row with the same name and event replaces it. An
unnamed `builtin = "notify"` row is named `notify`, so such a row for an event,
even with `enabled = false`, replaces the default for that event only; one
without `event` covers every notification event. A row named anything other
than `notify` is an additional route alongside the default. If both routes
select the same push backend, the recipient gets two pushes. To replace rather
than add, omit `name` or set `name = "notify"`, as in the examples below.

The `notify` builtin takes two options:

| Option | Default | Meaning |
|---|---|---|
| `channels` | `["push", "email"]` | `"push"` is `push_backend` and `"email"` is `email_backend`; a backend name (`ntfy`, `smtp`, `gmail`, `none`) sends there directly. |
| `priority` | the notification's | 1–5; overrides the notification's priority |

Unknown options and channel names are config errors. `meridian notify
--no-email`, the idle push, and the permission notice never want email; the
cache warning follows `[idle] warn_email`. Such a notification skips the email
backends (`smtp`, `gmail`) however a route names them.

```toml
# Cache warnings go only to ntfy, at top priority
[[hooks]]
builtin = "notify"
event   = "notify.cache_expiring"
options = { channels = ["ntfy"], priority = 5 }

# No "your turn" push
[[hooks]]
builtin = "notify"
event   = "notify.your_turn"
enabled = false

# Keep idle notices, but silence permission prompts
[[hooks]]
builtin = "notify"
event   = "notify.needs_permission"
enabled = false
```

**Extension channels.** A user-config `[[hooks]] command = "..."` row on a notification
event receives the notification, so a Slack or desktop channel is one row and
one script. Stdin carries the hook payload (`schema_version` 4) with a
`notification` object: `title`, `body`, `priority`, `email`, and `label`
(`tmux_session`, `project`, `work_id`, `agent`, `harness`, `child_spawn_id`, `child_agent`, `child_harness`, `sender`, `headline`), and
`attachments` (absolute paths from `meridian notify --attach`). The
environment adds `MERIDIAN_NOTIFICATION_TITLE`, `MERIDIAN_NOTIFICATION_BODY`
and `MERIDIAN_NOTIFICATION_PRIORITY` to the usual `MERIDIAN_HOOK_*` variables.

```toml
# ~/.meridian/config.toml (not project or local config)
[[hooks]]
name    = "desktop"
command = "./scripts/desktop-notify.sh"   # e.g. notify-send "$MERIDIAN_NOTIFICATION_TITLE" "$MERIDIAN_NOTIFICATION_BODY"
event   = "notify.manual"
```

Notification routes run even in a directory with no Meridian runtime state;
only `interval`-throttled hooks skip there. `meridian notify --json` reports one
result per route, named by the hook: a route that delivered nothing (every
backend `none`, or skipped by `when`) is `none`, and a failed `notify` route's
error names each transport that failed. Sent routes list the transports that
delivered. If hook rows are invalid, notification emission drops and names only
those rows, keeps all valid rows (including silencing rows and command routes),
then applies the usual default-route overrides. The warning is part of both
text and JSON reports. `meridian hooks check` still exits non-zero and names
every invalid row.

### `[idle]`

Idle handling sends two notices, independently: the waiting push ("your turn")
and a cache-expiry warning. Meridian does not compact idle sessions on its own;
harnesses that compact on their own (Claude Code 2.1.299+, Codex, OpenCode, Pi)
keep doing so, and Meridian leaves those settings alone. The one exception is a
Claude session's own choice at the state reminder (see `state_reminder`).

Claude also reports a permission prompt that remains unanswered long enough for
Claude's own notification to fire. Meridian forwards that signal once as
`notify.needs_permission`, without reading or writing the idle stretch, holding
the waiting push, or tracking the answer. Only Claude produces this event today.
It follows the same `[idle] enabled` switch as the waiting push; a hook row can
silence only the permission notice.

| Key | Default | Environment variable | Meaning |
|---|---:|---|---|
| `enabled` | `true` | `MERIDIAN_IDLE_ENABLED` | Enable automatic idle handling |
| `push_seconds` | `60` | `MERIDIAN_IDLE_PUSH_SECONDS` | Seconds after a long wait before the waiting push |
| `long_turn_seconds` | `120` | `MERIDIAN_IDLE_LONG_TURN_SECONDS` | Minimum wait that uses `push_seconds` |
| `quick_turn_push_seconds` | `600` | `MERIDIAN_IDLE_QUICK_TURN_PUSH_SECONDS` | Seconds after a quick or unknown-length turn before the waiting push |
| `warn_minutes` | `10` | `MERIDIAN_IDLE_WARN_MINUTES` | Minutes before cache expiry to warn |
| `warn_email` | `true` | `MERIDIAN_IDLE_WARN_EMAIL` | Let the warning reach email channels |
| `late_fire_tolerance_seconds` | `120` | `MERIDIAN_IDLE_LATE_FIRE_TOLERANCE_SECONDS` | Skip a timer that fires more than this many seconds late |
| `keepwarm` | `false` | `MERIDIAN_IDLE_KEEPWARM` | Start an interactive primary with keepwarm on, where its harness can keep the provider cache warm (Claude and agy today) |
| `keepwarm_pings` | `3` | `MERIDIAN_IDLE_KEEPWARM_PINGS` | Keep-warm prompts per stretch; `0` or less turns keepwarm off |
| `state_reminder` | `true` | `MERIDIAN_IDLE_STATE_REMINDER` | At the cache warning, ask an interactive primary that has a work item to record its state there, then end its reply with `compact-now` (compact while the cache is warm), `stop-waiting` (keepwarm on only) or anything else to keep waiting (Claude today); on agy, a queued message with no `compact-now`, and with keepwarm on `stop-waiting` |

The cache warning and the keep-warm pings are timed from the provider's
prompt-cache lifetime (`ttl_seconds`, sensed or the adapter's fixed value), and a
harness acts on `keepwarm` only when its adapter can keep that cache warm; today
the Claude mod and agy do, in an interactive primary session, and the other
harnesses accept the keys and ignore them.
`keepwarm = true` starts every such session with keepwarm on: after the cache
warning, the Claude idle mod sends up to `keepwarm_pings` short prompts so the
cache stays warm while you are away. A stretch keeps the count it started with,
so a config change applies from the next stretch. `keepwarm_pings = 0` (or less)
turns keepwarm off, the same as `keepwarm = false`, wherever it wins the
precedence below. There is no upper limit; on a
one-hour Anthropic cache each ping keeps it warm about 50 minutes longer and
costs roughly a twentieth of rebuilding it, so beyond about 19 pings an absence
costs more in pings than coming back to a cold cache. The model cannot turn keepwarm
on or off; `/keepwarm on|off` sets it for the session, and `/clear`, a restart or
a resume returns to the configured default. A keepwarm ping that the model
answers with exactly `stop-waiting` ends the current stretch's pings, and so does
a compaction of the main conversation (a `precompute` compaction and a
subagent's own do not count): the cache the pings protected is gone, so a ping
would only pay for a fresh prefill. A ping that would only go out after the cache
has already expired also ends the stretch's pings.

`state_reminder` makes the same warning ask the model to bring its work item's
recorded state up to date (status, decisions with their reasons, open questions,
what it promised other sessions, where it stopped), so a resume or handoff days
later starts from current records. It is sent once per stretch, only when the
session has a work item, and under the same guards as a ping (empty prompt box,
no running turn, cache not yet cold). Unlike a ping its turn may write files.
With keepwarm on it takes ping 1's place; with keepwarm off it is one extra turn
on the cache you were about to lose, so set `state_reminder = false` to avoid it.

On agy the reminder is a queued message from Meridian, with no `compact-now`
(agy cannot compact on demand); with keepwarm on it takes ping 1's slot and offers
`stop-waiting`. It is queued only when something can wake the session for it: the
session's watcher runs and no turn is running or left behind by an Esc (the watcher
never exits for those). Otherwise it is dropped rather than shown in your next
prompt, and a reminder dropped this way is sent again at the stretch's next turn end,
before any ping. A `warn_minutes` of 1 or less sends no prompt at all, the reminder
included (the last minute before the cache expires is kept free), as on Claude. It
does not wait for a quiet prompt box.

agy keepwarm (`[harness.agy.idle] keepwarm = true`, off by default; `keepwarm_pings`
bounds it) works the same way: ping 1 at the cache warning, then one more a lead
(`ttl_seconds - warn_minutes`) after each later turn that ends in the stretch, up to
`keepwarm_pings`. A ping is a queued message from Meridian, sent only when the session can be woken
for it (a watcher runs, no turn is running, no Esc left the turn open); typing cancels the rest; a reply whose last line is `stop-waiting` ends
them; none sends a notification. Each ping costs two model calls (the ping, then
restarting the watcher), against your Antigravity quota. A global `[idle] keepwarm = true` applies to agy as well. Known gaps:
agy shows Meridian no prompt-box state, so a ping can arrive while you are typing (as a message
does); a compaction does not end the pings as it does on Claude; and Claude denies
tool calls that change anything during a ping's turn and agy does not (its hook
payload says nothing of a tool being read-only), so a ping the model chooses to act
on runs as an ordinary turn. The record of a stretch's pings is in memory: a restart
of the plugin's server sends no more pings that stretch, never an extra one.

When you have waited at least two minutes since your last prompt, the waiting
push follows 60 seconds after the turn ends; after a quick or unknown-length
turn, it waits 10 minutes. Set `long_turn_seconds = 0` to push after every turn
using `push_seconds`. Codex observes the user return only when that turn ends,
so its turn length is unknown and uses the 10-minute delay. The warning is
scheduled `warn_minutes` before the cache TTL expires; a push that would not
land strictly before the warning is dropped. An unknown TTL produces only the
push.

#### Running work

The push means the agent is done and waiting on you, so it reads the work a
turn left running:

- Subagents and workflows hold the push. A background shell does too only when
  its final command segment is a foreground `meridian spawn` creation or
  `meridian spawn wait`, with no `while`, `until`, `for`, or `select` segment.
  Semicolons, pipelines, background operators, subshell parentheses, and
  unescaped, unquoted newlines separate command segments; redirections stay
  with their command. Direct paths, leading environment assignments, `uv run ...
  meridian`, and `uvx meridian` are recognized. Earlier setup such as `cd x &&`
  is fine. That work ends and wakes the session, and that turn arms again; the
  response stays owed until its push is sent, so a long wait uses `push_seconds`
  even when an earlier scheduled push was replaced.
- A certain `meridian spawn wait` has a latest wake time. An explicit
  `--timeout` is minutes and disables yielding; otherwise Meridian uses
  `--yield-after-secs` or the harness's wait-yield default (3000 seconds for
  Claude). If that wake lands before the cache goes cold, the cache warning is
  dropped, since the wake keeps the cache warm; otherwise the warning stays.
- Detached spawn creation (`--bg`), spawn management commands such as
  `list`/`show`/`cancel`, loops, commands followed by more work, and any other
  background shell or task may never end. They only delay the push to at least
  `quick_turn_push_seconds`.
- Monitors are ignored.

Otherwise the warning arms after every turn, even while the push is held.
Claude, Pi, and OpenCode 2.x report running work using bounded snapshots so a
large task list cannot exceed the operating system's argument limit. OpenCode
reports only the shells and subagents its agent started in the background, the
work it wakes the session for; a shell you start yourself is not reported. A
subagent waiting on a permission prompt is not counted until you answer it;
answering counts as your return, so its next prompt or its result gets its own
push. Codex and OpenCode 1.x primaries push as if nothing were running.

### `[harness.<harness>.idle]`

Use `claude`, `codex`, `opencode`, `pi`, or `agy` for `<harness>`.

| Key | Default | Environment variable |
|---|---|---|
| `enabled` | `true` | `MERIDIAN_HARNESS_IDLE_ENABLED_<H>` |
| `ttl_seconds` | Claude/OpenCode/Pi: sensed; Codex: `1800`; agy: `1800` | `MERIDIAN_HARNESS_IDLE_TTL_SECONDS_<H>` |
| `warn_minutes` | Overrides `[idle] warn_minutes` | `MERIDIAN_HARNESS_IDLE_WARN_MINUTES_<H>` |
| `keepwarm` | Overrides `[idle] keepwarm` | `MERIDIAN_HARNESS_IDLE_KEEPWARM_<H>` |
| `keepwarm_pings` | Overrides `[idle] keepwarm_pings` | `MERIDIAN_HARNESS_IDLE_KEEPWARM_PINGS_<H>` |
| `state_reminder` | Overrides `[idle] state_reminder` | `MERIDIAN_HARNESS_IDLE_STATE_REMINDER_<H>` |

`<H>` is the uppercase harness name, for example
`MERIDIAN_HARNESS_IDLE_TTL_SECONDS_CODEX`.

Idle keys resolve **precedence level first, then specificity**:

```text
per-harness environment > global environment
  > per-harness file key > global file key
  > harness default
```

Within the file level, later layers win: user config, then project config, then
local config. Environment always beats every file, so a per-tmux
`MERIDIAN_IDLE_ENABLED=0` always wins, even over a
`[harness.<harness>.idle] enabled` file setting.

A file that also sets a harness model must write it as a table. The flat
`[harness] <harness> = "..."` spelling conflicts with the idle table and makes
the file invalid TOML.

```toml
[harness.claude]
model = "claude-sonnet-5-5"

[harness.claude.idle]
keepwarm = true
```

### Default behavior per harness

| Harness | Default behavior |
|---|---|
| Claude | Push and warning against the cache TTL sensed from the transcript (one hour or five minutes) |
| Pi | Push and warning for `anthropic`, `openai-codex`, and `openai` (long retention only). Meridian sets `PI_CACHE_RETENTION=long` for interactive primaries unless you set it. Other providers are push-only. |
| Codex | Push and warning with a fixed 1800-second TTL |
| OpenCode | 2.x `openai`: push and warning against an estimated 30-minute TTL. Other providers are push-only. 1.x remains push-only ([OpenCode versions](#opencode-versions)). |
| agy | Push and warning, with a built-in 30-minute cache window (`ttl_seconds = 1800`), so the warning goes out `idle.warn_minutes` (10 by default) before it ends, about 20 minutes after the turn. Google publishes no window; the cache was observed to hold across 25-minute idle gaps (seen 23 Nov 2026). Set `[harness.agy.idle] ttl_seconds` to change it and `[harness.agy.idle] warn_minutes` to change the lead (a lead at or above the TTL gives no warning). The state reminder works as described under `state_reminder`. Keepwarm is opt-in (`[harness.agy.idle] keepwarm`, see above). |

The OpenAI estimates (Pi `openai-codex`, OpenCode `openai`) are per provider, not
per model, and assume GPT-5.6 or later. For an older model on those routes, set
`ttl_seconds` yourself.

The Pi cache-retention default is launch behavior, independent of whether
`[idle]` is enabled: an interactive Pi session gets the longer provider cache
even when idle notifications are off.

Idle automation runs only in an interactive primary session. Each stage is
claimed at most once between user prompts, and a stale or late timer is
skipped. A positively identified user prompt closes the idle stretch
immediately. Reopening a primary through Meridian counts as a user return:
before the harness starts, Meridian closes any earlier idle stretch for that
session, so its push and warning never fire. This does not cover a Claude TUI
started outside Meridian or switching sessions inside a running Claude TUI with
`/resume`.

### Opt in an external Claude TUI

Meridian injects its bundled Claude mod automatically into interactive Claude
primaries it launches. To enable the same behavior in a Claude TUI started
outside Meridian:

```bash
CLAUDE_CODE_PLUGIN_DIRS="$(meridian idle mod-path)" claude
```

`MERIDIAN_SESSION_ROLE` is unset in that case. The mod opts in only when Claude
reports an interactive TUI surface; print mode (`claude -p`) remains inert.
The usual `[notify]` and `[idle]` config and environment overrides still apply.

Agent profiles are opt-in. When `--agent/-a` is omitted and `primary.agent` is unset,
Meridian runs without a predefined profile. Pass `-a ""` to explicitly clear
`primary.agent` for one launch. Agent definitions live in packages and in a project's `.mars-src/agents/`, not in
`meridian.toml`; `mars.toml` holds only `[agents.NAME]` overlays. Run `meridian mars sync` after changing them.

Project-level routing defaults (`default_model`, `default_harness`) live in
`mars.toml` under `[settings]`, not in Meridian config.

## Messages to people

`meridian message @alice "..."` hands the message to a program you name. Meridian knows
nothing of Slack or any other chat; it runs the program with the address as its last
argument and the text on stdin, and reads one line of JSON back.

```toml
# ~/.meridian/config.toml
[message]
people = ["meridian-comms", "deliver"]
```

`people` is the first words of a command line, run with no shell, looked up on `PATH`
unless the first word is an absolute path. The program gets the environment `meridian`
was started with and is stopped after 120 s.

**`[message]` is read from `~/.meridian/config.toml` only.** In `meridian.toml`,
`meridian.local.toml`, a file named by `--config` or by `MERIDIAN_CONFIG` it is ignored
with a warning. `meridian message` runs outside the harness sandbox, and those files are
repository content that a sandboxed session can write. The program's answer and the error
kinds are in [commands.md](commands.md#spawning--monitoring).

## The inbox router

`inbox-router` is an agent profile built into Meridian
([agent profiles](agent-profiles.md#location)). Its profile runs it on OpenCode with
`opencode-go/hy4-flash-free`. To run it on something else, set any of `model`, `harness`
and `effort`:

```toml
# ~/.meridian/config.toml
[inbox.router]
model = "gpt-5.4-mini"
harness = "codex"
effort = "low"
```

These apply to every launch of the agent named `inbox-router`, including a package or
project agent of that name that replaces the built-in one. They rank below `--model`,
`--harness`, `--effort` and their `MERIDIAN_*` variables, and above the profile and a Mars
`[agents.inbox-router]` overlay. A `--model` or `MERIDIAN_MODEL` drops the `harness` set
here, since that harness was chosen for another model. An effort the model doesn't take
moves to the nearest level it does, without the warning a typed `--effort` gets.
Set `model` along with `harness` unless the profile's model runs on that harness; Mars
refuses the pair otherwise. `harness` is one of `claude`, `codex`, `opencode`, `pi`; `effort` one of `none`,
`minimal`, `low`, `medium`, `high`, `xhigh`, `max`, `auto`. Any other value fails the
launch and names the file.

**`[inbox]` is read from `~/.meridian/config.toml` only**, like `[message]` above, and
`meridian config set` doesn't write it. The router reads messages strangers wrote, so a
file a sandboxed session can write must not pick its model or harness.

## History ZIP retention

`[history.archive]` controls optional history retention, not UI visibility archive
or stale-state pruning. Automatic retention is **off** by default. Manual and
automatic passes share the same protection, verification and reclaim policy.

| Key | Type | Default / purpose |
|---|---|---|
| `history.archive.automatic` | bool | `false`; enable finite retention passes after primary sessions stop |
| `history.archive.after_days` | int | `30`; days since last activity, not creation |
| `history.archive.interval_hours` | int | `24`; minimum interval between automatic passes |
| `history.archive.max_records` | int | `256`; maximum selected records per pass |
| `history.archive.max_uncompressed_bytes` | int | `1073741824` (1 GiB); bundle target, allowing one oversized record alone |
| `history.archive.destination` | str\|null | Unset; local/mounted ZIP destination, required for archiving |

Use `meridian config set/get/reset` with these canonical keys. The archive
command's `--destination` and `--after-days` override configured values. The
supported environment overrides are:

| Variable | Config key |
|---|---|
| `MERIDIAN_HISTORY_ARCHIVE_AUTOMATIC` | `history.archive.automatic` |
| `MERIDIAN_HISTORY_ARCHIVE_AFTER_DAYS` | `history.archive.after_days` |
| `MERIDIAN_HISTORY_ARCHIVE_DESTINATION` | `history.archive.destination` |

ZIPs are retained indefinitely; active/dependent or changed records remain loose.
See [History storage and retention](history.md) for a TOML example, filesystem
requirements, dry-run/apply behavior and selective inert restore.

## Config Precedence

For config-file resolution, Meridian layers sources in this order:

1. `~/.meridian/config.toml` (lowest)
2. `meridian.toml`
3. `meridian.local.toml` (highest file precedence)

Environment variables still override all file values.

## Mars-Owned Routing and Agent Runtime

Mars owns package materialization, project routing defaults, model aliases, and
per-agent runtime policy. See [Mars configuration and agent runtime](configuration/mars.md).
Which of a profile's `tools`, `sandbox`, and `approval` each harness applies is in
[Permissions by harness](agent-profiles.md#permissions-by-harness).

## Example

```toml
[defaults]
max_depth = 4

[harness.claude]
model = "claude-opus-4-6"

[harness.claude.spawn_watch]
enabled = true

[harness.pi]
load_all_pi_extensions = false
background_tasks.enabled = true
spawn_watch.enabled = true
# disable_managed_bash = false  # legacy alias for background_tasks.enabled

[output]
show = ["lifecycle", "error"]
verbosity = "verbose"

[primary]
autocompact_pct = 70

[state]
retention_days = 30   # -1 = never prune, 0 = prune immediately
```

## Workspace

Workspace config defines filesystem roots projected into harness launches. See
[workspace configuration](configuration/workspace.md).

## Hooks

Command hooks load only from user config (`~/.meridian/config.toml`, under
`MERIDIAN_HOME` if set), not `--config` or `MERIDIAN_CONFIG`. Project `meridian.toml` and `meridian.local.toml` can configure
builtins and their options, but rows containing `command` are ignored with a
stderr warning naming the user config. They become errors after one minor
release. See [hooks.md](hooks.md) for schema, precedence and shell behavior, and
[upgrading](upgrading.md#command-hooks-load-only-from-user-config) to move a row.

## Context

Context config locates active work, knowledge bases, and work archives. See
[context configuration](configuration/context.md).

## Model Catalog

See [model catalog configuration](configuration/model-catalog.md).

## Environment Variables

See [environment variables](configuration/environment.md).
