# Get notified and keep caches warm

Meridian can push a message to your phone when an agent is waiting on you, warn you before
its prompt cache goes cold, and keep that cache warm while you are away. Start with the
check that tells you whether any of it reaches you:

```bash
meridian notify "test"
```

`Notification sent via notify (ntfy).` means a backend delivered it. With nothing set up
you get a warning instead (`smtp_user or email_to is unset; gmail delivery disabled`) or
a `none` route. `--json` lists one result per route with the `transports` that delivered;
it exits 0 when something delivered or when every backend is `none`, and 1 when a route
failed and nothing delivered.

## Push to your phone with ntfy

1. Install the ntfy app and subscribe to a topic name nobody will guess (the topic is the
   only password on the public server).
2. Set the topic:

   ```bash
   meridian config set notify.ntfy_topic my-agents-4821
   ```

   That writes `[notify] ntfy_topic = "my-agents-4821"` to the project's `meridian.toml`.
   To get the push from every project, put the same table in `~/.meridian/config.toml`.
3. Run `meridian notify "test"` again. The message arrives on the phone.

An unset topic disables ntfy with a warning. For a self-hosted server set `ntfy_server`
too.

## Email through Gmail

Use a Google app password, not the account password: turn on 2-Step Verification, create
an app password at <https://myaccount.google.com/apppasswords> and save it to a file only
you can read.

```bash
install -m 600 /dev/null ~/.meridian/gmail-app-password
$EDITOR ~/.meridian/gmail-app-password
```

```toml
# ~/.meridian/config.toml
[notify]
email_backend      = "gmail"
smtp_user          = "me@gmail.com"      # owns the app password; the default sender
email_to           = "me@example.com"    # any address
smtp_password_file = "~/.meridian/gmail-app-password"
```

`meridian notify "test" --json` should show `"status": "sent", "transports": ["gmail"]`.
An error that starts `gmail:` with `535` means the app password is wrong or 2-Step
Verification is off. Meridian refuses a password file readable by the group or others.
`MERIDIAN_NOTIFY_SMTP_PASSWORD` works when no file is set, but every spawned agent
inherits it and can write it into a transcript. Not run here: sending real mail.

### `[notify]` keys

| Key | Default | Environment variable | Meaning |
| --- | --- | --- | --- |
| `push_backend` | `"ntfy"` | `MERIDIAN_NOTIFY_PUSH_BACKEND` | `ntfy` or `none` |
| `email_backend` | `"gmail"` | `MERIDIAN_NOTIFY_EMAIL_BACKEND` | `gmail`, `smtp`, `ntfy` or `none` |
| `include_messages` | `true` | `MERIDIAN_NOTIFY_INCLUDE_MESSAGES` | Put idle excerpts and permission-prompt text in notifications |
| `ntfy_server` | `"https://ntfy.sh"` | `MERIDIAN_NOTIFY_NTFY_SERVER` | ntfy base URL |
| `ntfy_topic` | unset | `MERIDIAN_NOTIFY_NTFY_TOPIC` | ntfy topic |
| `email_to` | unset | `MERIDIAN_NOTIFY_EMAIL_TO` | Recipient |
| `email_from` | `smtp_user` | `MERIDIAN_NOTIFY_EMAIL_FROM` | Sender |
| `smtp_user` | unset | `MERIDIAN_NOTIFY_SMTP_USER` | SMTP login |
| `smtp_host` | `"smtp.gmail.com"` | `MERIDIAN_NOTIFY_SMTP_HOST` | STARTTLS host; `gmail` always uses Gmail's |
| `smtp_port` | `587` | `MERIDIAN_NOTIFY_SMTP_PORT` | STARTTLS port; `gmail` always uses 587 |
| `smtp_password_file` | unset | `MERIDIAN_NOTIFY_SMTP_PASSWORD_FILE` | File with the SMTP password, mode `0600` |

Delivery is tried once per backend, and one backend failing doesn't stop the other. Titles
name the sender: the reason in brackets, the tmux session or herdr terminal name, then the
agent and harness, as in `[idle] a2: tech-lead (claude)`; the other reasons are `[cache warning]` and
`[permission]`. A notification from a spawned agent names its nearest primary ancestor and
adds the child to the body. Idle and warning titles end with the cache time left
(`48 min until cold`, or `est. 18 min until cold` for an estimate). Excerpts of the last
turns leave the machine through ntfy or email, so set `include_messages = false` to omit
them; permission notices then read `Permission prompt waiting`.

## Send one yourself

`meridian notify "<title>" ["<body>"]` fires `notify.manual`. An agent uses it to say what
it needs decided. `--no-email` keeps it off email, `--priority 1..5` sets the level, and
`--attach PATH` (repeatable) sends a file: email attaches all of them, ntfy sends each as
its own lower-priority message. A missing path fails with exit 2 before anything is sent.

## Turn notices on or off

Every notice is a hook event, and Meridian supplies a `notify` route for each
(`meridian hooks list` shows them with source `default`). To change one, add a row in any
config layer; [hooks](hooks.md) has the row format.

| Event | Sent when |
| --- | --- |
| `notify.your_turn` | An agent has waited on you long enough (the idle push) |
| `notify.cache_expiring` | The prompt cache is about to go cold |
| `notify.needs_permission` | Claude's permission prompt is still unanswered (Claude only) |
| `notify.manual` | `meridian notify` |

```toml
# No "your turn" push
[[hooks]]
builtin = "notify"
event   = "notify.your_turn"
enabled = false

# Cache warnings go only to ntfy, at top priority
[[hooks]]
builtin = "notify"
event   = "notify.cache_expiring"
options = { channels = ["ntfy"], priority = 5 }
```

`meridian hooks list` then shows `notify  notify.your_turn  builtin  user  disabled`, and the
default row for that event is gone. Run `hooks check` to catch a typo.

- **Leave `name` off, or write `name = "notify"`, to replace the default.** A row with another
  name is an extra route beside it, and a recipient on the same backend gets two pushes.
- `channels` takes `"push"` (your `push_backend`), `"email"` (your `email_backend`) or a
  backend name (`ntfy`, `smtp`, `gmail`, `none`). An unknown option or channel is a config
  error. The idle push, the permission notice and `--no-email` never use email, and the
  cache warning follows `[idle] warn_email`.
- `MERIDIAN_HOOKS_ENABLED=false` turns off every notification.
- A `command` row in user config on a `notify.*` event is an extra channel. It gets the
  `notification` object (`title`, `body`, `priority`, `email`, `label`, `attachments`) on
  stdin and `MERIDIAN_NOTIFICATION_TITLE`, `_BODY` and `_PRIORITY` in its environment, so a
  desktop or Slack channel is one row and a script. `label` holds the sender's parts as
  strings: `terminal_kind` (`tmux` or `herdr`), `terminal_name` (the tmux session or herdr
  terminal name), `project`, `work_id`, `agent`, `harness`, the `child_*` fields, `sender`
  and `headline`.

  ```toml
  # ~/.meridian/config.toml
  [[hooks]]
  name    = "desktop"
  command = "notify-send \"$MERIDIAN_NOTIFICATION_TITLE\" \"$MERIDIAN_NOTIFICATION_BODY\""
  event   = "notify.manual"
  ```

If some hook rows are invalid, notification emission drops and names only those rows and
sends through the rest; `meridian hooks check` exits non-zero and names all of them.

## When the idle notices fire

Idle handling runs in an interactive primary session and sends two notices independently:
the waiting push and a cache-expiry warning. Each stage fires at most once between your
prompts. Sending a prompt or reopening the session through Meridian closes the stretch.
Meridian never rewrites a conversation. On Claude and agy, the state reminder's
`compact-now` reply asks the harness to run its own compaction.

After a wait of two minutes or more since your last prompt, the push comes 60 seconds after
the turn ends; after a quick or unknown-length turn, 10 minutes. The warning comes
`warn_minutes` before the cache TTL runs out; a push that would land after the warning is
dropped, and an unknown TTL gives only the push. The push also waits for work the turn left
running: subagents, workflows, and a foreground `meridian spawn` or `spawn wait` hold it until
they end, while detached (`--bg`) spawns and other background shells only delay it to
`quick_turn_push_seconds`.

| `[idle]` key | Default | Environment variable | Meaning |
| --- | --- | --- | --- |
| `enabled` | `true` | `MERIDIAN_IDLE_ENABLED` | Idle handling on or off |
| `push_seconds` | `60` | `MERIDIAN_IDLE_PUSH_SECONDS` | Delay of the push after a long wait |
| `long_turn_seconds` | `120` | `MERIDIAN_IDLE_LONG_TURN_SECONDS` | Wait that counts as long; `0` uses `push_seconds` after every turn |
| `quick_turn_push_seconds` | `600` | `MERIDIAN_IDLE_QUICK_TURN_PUSH_SECONDS` | Delay after a quick or unknown-length turn |
| `warn_minutes` | `10` (`5` for `agy`) | `MERIDIAN_IDLE_WARN_MINUTES` | Minutes before expiry to warn; `1` or less sends no prompt |
| `warn_email` | `true` | `MERIDIAN_IDLE_WARN_EMAIL` | Let the warning reach email |
| `late_fire_tolerance_seconds` | `120` | `MERIDIAN_IDLE_LATE_FIRE_TOLERANCE_SECONDS` | Skip a timer that fires this late |
| `wake` | `"warm"` | `MERIDIAN_IDLE_WAKE` | Whether a message wakes a finished spawn or a cold session: `"warm"`, `"always"` or `"never"`. See [Choose when a message wakes a session](messaging.md#choose-when-a-message-wakes-a-session) |
| `keepwarm` | `false` | `MERIDIAN_IDLE_KEEPWARM` | Start an interactive primary with keepwarm on |
| `keepwarm_pings` | `3` | `MERIDIAN_IDLE_KEEPWARM_PINGS` | Pings per stretch; `0` or less turns keepwarm off |
| `state_reminder` | `true` | `MERIDIAN_IDLE_STATE_REMINDER` | At the warning, ask the session to record its state and offer compaction (Claude and agy) |
| `compact_min_tokens` | `100000` (`200000` for `agy`) | `MERIDIAN_IDLE_COMPACT_MIN_TOKENS` | Minimum context size for the reminder to offer compaction (Claude and agy) |
| `min_warm_tokens` | `100000` | `MERIDIAN_IDLE_MIN_WARM_TOKENS` | Below this context size Meridian doesn't keep the cache warm: a message reaches a cold session without `--wake`, and it gets no keepwarm pings or state reminder; `0` turns the exception off. See [Small sessions may go cold](#small-sessions-may-go-cold) |

Per harness, nine keys go under `[harness.<harness>.idle]` (`claude`, `codex`, `opencode`, `pi`,
`agy`): `enabled`, `ttl_seconds`, `wake`, `warn_minutes`, `keepwarm`, `keepwarm_pings`,
`state_reminder`, `compact_min_tokens` and `min_warm_tokens`. The others (`push_seconds`, `long_turn_seconds`, `quick_turn_push_seconds`,
`warn_email`, `late_fire_tolerance_seconds`) exist only globally, and a per-harness
`config set` of one is refused as an unknown key. Their variables end in
`_<H>`, such as `MERIDIAN_HARNESS_IDLE_TTL_SECONDS_CODEX`. Environment beats files, a
per-harness value beats a global one at the same level, and within files local beats
project beats user. Set per-harness idle options in the nested table:

```toml
[harness.claude.idle]
keepwarm = true
```

`meridian idle status` lists open idle stretches.

| Harness | Push and warning |
| --- | --- |
| Claude | Against the TTL the transcript records (one hour or five minutes); all three notices |
| Codex | Against `ttl_seconds`, 1800 by default |
| OpenCode | 2.x `openai`: estimated 30-minute TTL. Other providers, and 1.x: push only |
| Pi | `anthropic`, `openai-codex`, `openai` (long retention). Other providers: push only. Meridian sets `PI_CACHE_RETENTION=long` for interactive primaries unless you do |
| agy | Estimated from the transcript's latest model: 1800 s (Gemini), 300 s (any other or unknown); `[harness.agy.idle] ttl_seconds` overrides. Defaults `warn_minutes` to `5` and `compact_min_tokens` to `200000` |

The OpenAI estimates are per provider, assume GPT-5.6 or later, and need `ttl_seconds` set
for an older model. To get the same notices in a Claude TUI Meridian didn't start:
`CLAUDE_CODE_PLUGIN_DIRS="$(meridian idle mod-path)" claude`.

### How long a cache is assumed to last

The warning, the `COLD` mark in `meridian live`, and whether a message
[wakes a session](messaging.md#choose-when-a-message-wakes-a-session) all depend on how long a
prompt cache lasts. Meridian takes the first of these it has:

1. **The session's own record.** Claude's transcript says whether each cache write lasts five
   minutes or an hour.
2. **What Meridian set at launch:** five minutes for a Claude subagent, and an hour for
   an interactive Pi session on `anthropic` with long retention. On `openai`, Pi's long
   retention gives only an estimate, so `ttl_seconds` takes precedence.
3. **`ttl_seconds`,** which you set per harness.
4. **An estimate for the model or provider,** for Pi, OpenCode and agy.
5. **A default per harness:** 300 seconds for Claude, OpenCode, Pi and agy, 1800 for Codex.
   It places no warning, only the push.

The first two are known, so `ttl_seconds` can't override them: raising Claude's leaves a
subagent at five minutes. Codex records no lifetime, so its 1800 is a setting you can move. A signed-in Codex
session resumed 5 to 30 minutes later nearly always found its cache; after an hour, about two
in five did. To treat it as warm for an hour, and accept more full-price turns:

```toml
[harness.codex.idle]
ttl_seconds = 3600
```

A cache that lasts no longer than `warn_minutes` gets the push and nothing else: no warning, state
reminder or keepwarm, because the warning would be due as the turn ends. `agy` defaults `warn_minutes` to `5` so its 30-minute Gemini estimate warns and keeps warm at
25 minutes by default (a 5-minute model gets the push only unless you lower `warn_minutes`); if
you set `[idle] warn_minutes` to `10` or higher globally, your value wins unless you also set it
under `[harness.agy.idle]`:

```toml
[harness.agy.idle]
warn_minutes = 5
```

### Keepwarm and the state reminder

With `keepwarm = true`, Meridian sends up to `keepwarm_pings` short prompts at and after the
warning, so the cache stays warm while you are away. Claude and agy support keepwarm; other
harnesses accept the keys and ignore them. On a one-hour Anthropic cache one ping keeps it
warm about 50 minutes longer and costs about a twentieth of rebuilding it, so more than
about 19 pings costs more than a cold cache. In Claude, `/keepwarm on|off` changes it
for the session (persisting across restarts and resumes, and resetting on `/clear`); it calls
`meridian idle keepwarm on|off`, which a primary session's shell can also run. A ping reply
ending in `stop-waiting` stops the pings. Automatic compaction
of the main conversation stops keepwarm pings on both Claude and agy.

`state_reminder` makes the warning ask the model to bring its work item up to date (status,
decisions with reasons, open questions, promises, where it stopped), so a resume days later
starts from current records. It is sent once per warning cycle. A session without a work item
gets it too: it writes nothing, but can still choose `compact-now`. Claude waits for an empty prompt box; agy relies on the same background watcher
that wakes it for messages and child results. With keepwarm on, the reminder counts as
the first of `keepwarm_pings`. With keepwarm off, the reminder is the only idle prompt. On
agy, the daemon watcher stays running across all prompt endings so messages and finished
spawns can still wake the session.

If a message or finished spawn wakes the session after a warning that acted, that turn
re-warms the cache and starts a fresh warning cycle (push, cache warning, state reminder,
`compact-now` if context meets `compact_min_tokens`, and a fresh keepwarm budget, even after
`stop-waiting`). A skipped or failed warning does not start a new cycle.

A session under [`min_warm_tokens`](#small-sessions-may-go-cold) gets no reminder and no pings.

If the reminder offers a choice, the model answers with it on the last line after updating
the work item, if it has one:

- `compact-now` ends the stretch's prompts and asks the harness to compact while the cache
  is warm. Claude and agy offer it when the latest response reports at least
  `compact_min_tokens` of input, including cached tokens. agy also requires
  [a terminal Meridian can verify](harnesses.md#idle-notices-and-keepwarm). The prompts
  end even if compaction is skipped. Ordinary pings don't offer or act on `compact-now`.
- `stop-waiting` ends the stretch's prompts without asking for compaction. The reminder
  offers it only with keepwarm on.
- Any other reply keeps waiting if there are prompts left.

When the context is below `compact_min_tokens`, or its size is unknown, the reminder still asks for the
update without offering compaction. Meridian logs why it left out the offer or skipped a prompt: in `/meridian-idle` on Claude, and
on agy in the launch's debug log. That log is
`~/.meridian/projects/<project>/spawns/<spawn>/launches/<n>/debug.jsonl`; look for `idle.`
events. If you want
Claude to offer compaction sooner for a project, add this to its `meridian.toml`. Lower both keys:
a session under `min_warm_tokens` gets no reminder to carry the offer.

```toml
[harness.claude.idle]
compact_min_tokens = 50000
min_warm_tokens = 50000
```

To turn off both the reminder and its `compact-now` choice for agy, set:

```toml
[harness.agy.idle]
state_reminder = false
```

### Small sessions may go cold

Re-reading a small conversation at full price costs little, so Meridian doesn't spend turns
keeping one warm or stop a message from waking it. While a session's context is under
`min_warm_tokens` (100,000 by default):

- `meridian message` reaches it when it is idle and cold, without `--wake`.
- A message wakes it after it finished, even if its cache has expired. A cancelled spawn still
  needs `--wake`, and an ended primary is never woken.
- It gets no keepwarm pings and no state reminder. The push and the cache warning still come, so you can
  write to it yourself if you want the cache kept.

A session just after a compaction is often under the default. Meridian checks the size
whenever a message or an idle prompt is due, so one that grows past the setting gets its pings and
reminder back after a later turn, and messages to it are held again once it is cold. [`wake`](messaging.md#choose-when-a-message-wakes-a-session)
comes first: with `"never"`, a message to a cold or finished session is held whatever its size.

If your model is cheap enough that you'd rather re-read 200,000 tokens than have pings and held
messages on Claude, raise it there:

```toml
[harness.claude.idle]
min_warm_tokens = 200000
```

To hold messages to cold sessions and send idle prompts at every size, set it to `0`:

```bash
meridian config set idle.min_warm_tokens 0
```

The size is what the latest response read, cached tokens included, from the harness's own
record. When Meridian can't tell, it treats the session as large:

| Harness | Size used right after a compaction, until the next response |
| --- | --- |
| Claude | Estimated as 2.5 times Claude's own count, which is lower than what the next response reads |
| Codex | Codex's own estimate |
| OpenCode 2.x, Pi, agy | Unknown |

OpenCode 1.x sessions are always unknown. When a message is held, the error gives the
setting and the size, or says the size is unknown.

A change to the setting in a config file applies to the next message at once, and to a running
Claude session's next prompt. A running agy session's reminder and pings keep the setting it
started with until you restart agy. If you set it by environment variable, messages use the value in
the sender's environment, and prompts the one the session was started with.

## Keep the cache warm while agents wait

An agent waiting for spawns can outlive its provider's prompt cache. Its next request then
re-reads the whole conversation at full price. Meridian's `spawn wait` returns control
every 3000 seconds by default for Claude and Codex (`harness.claude.wait_yield_seconds`,
`harness.codex.wait_yield_seconds`). When the cache lives
shorter than that, lower the yield or lengthen the cache:

| Harness | Cache lifetime | What to do |
| --- | --- | --- |
| Claude Code primary | 1 hour within subscription usage, otherwise 5 minutes | Add `"env": {"ENABLE_PROMPT_CACHING_1H": "1"}` to `~/.claude/settings.json` |
| Spawned Claude agent, `mode: subagent` or no profile | 5 minutes, set at launch | Lower the wait yield below five minutes. A `settings.json` `env` entry for the TTL overrides Meridian's choice: remove or raise it |
| Spawned Claude agent, `mode: primary` | The child environment's, or Claude's default | `meridian mars agents show <agent>` shows the mode; set `CLAUDE_CODE_PROMPT_CACHE_TTL=1h` in `[env]` or `--env` for one hour |
| Codex, signed in | Usually 30 minutes or more; a miss re-reads everything | Lower the wait yield below 30 minutes |
| Codex with an API key | The API model's policy | Configure caching in the API client |
| OpenCode | Depends on the provider | Check the provider's cache policy |

[Harness notes](harnesses.md) covers the Claude cache settings and their precedence.

Lower the yield for one wait, or for every wait of a harness in a project:

```bash
meridian spawn wait p12 --yield-after-secs 240
meridian config set harness.claude.wait_yield_seconds 240
```

`config show` then lists `harness.claude.wait_yield_seconds: 240.0 [source: file]`. Claude and
Codex have a built-in 3000 of their own, and a harness's value wins over the general one, so
`spawn.default_wait_yield_seconds` (or `MERIDIAN_DEFAULT_WAIT_YIELD_SECONDS`) only changes the
harnesses without a value, OpenCode, Pi and agy. Setting it alone does nothing for a Claude or Codex
agent. An explicit
`--timeout` on `spawn wait` is in minutes and disables the configured yield. An MCP call
can still [return a checkpoint early](spawning.md#read-the-result) to beat the client
deadline. A wait yield returns control
to the waiting agent even if its children still run, so it should wait again. A configured yield
below `spawn.min_wait_yield_seconds` (30) is raised to it.

If long spawns still feel expensive, check `meridian spawn show --verbose`: a high
cache-creation count beside a low cache-read count means the cache was rebuilt. The wait
checkpoint is an operational bound, not a promise about provider retention. Symptoms and
fixes for notifications that don't arrive are in [troubleshooting](troubleshooting.md).

Reference: [config keys](reference/configuration.md), [commands](reference/commands.md).
