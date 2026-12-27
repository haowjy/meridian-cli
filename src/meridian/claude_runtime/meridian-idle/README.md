# Meridian idle plugin

A Claude Code mod that tells Meridian when a session goes idle, what work the
turn left running, when the user comes back, when each main-loop turn
starts and ends, and while a dialog waits on the person (`spawn list`'s
`activity`). Meridian core owns every policy decision: push notifications, cache
warnings, state reminders, keepwarm pings, `compact-now`, `stop-waiting`, and
prompt-cycle state (`~/.meridian/idle/keepwarm/`). The mod only observes host
events, runs timers, checks the quiet prompt box, submits prompts core renders,
and runs `$.session.compact` when core instructs it.

## What it does

Every `meridian idle` command below but `activity` carries `--interactive`; the
table omits that common flag for readability.

| Claude hook | Meridian call | Why |
|---|---|---|
| `session.start` (TUI only) | `meridian idle activity idle --harness claude` | The session has no turn running. Sent whatever the idle config says, so turning idle notices off does not turn `activity` off; never under `claude -p`. |
| `turn.start` without `agentId` | `meridian idle activity turn_active --harness claude` | A main-loop turn started, whatever started it: a typed prompt, a task notification, a peer message, a wake. Subagent turns carry `agentId` and are not reported. Sent with idle off too. |
| `turn.complete` without `agentId`, idle off | `meridian idle activity idle --harness claude` | The turn ended (any reason: `answer`, `aborted` on Esc, `error`). With idle on the arm below carries the end instead, so a turn end costs one process. |
| `tool.check` answers `ask` for a call, then `classic.PermissionRequest` (a permission dialog) or `ui.render` `AskUserQuestion` (a question, whose `requestId` is the call's id); any loop | `meridian idle activity waiting --harness claude` | The agent waits on the person. A bare `ask` is not one: auto mode hands it to the classifier, which draws nothing. A background subagent's dialog counts after the main turn has ended too, so its `waiting` is sent again after that turn's `arm`. `PermissionRequest` names no call, so it marks the ask with the same loop (`agent_id`), tool and input; between identical pending calls of one loop, the oldest. A call leaves the asks once its row runs, so a wrong pick can only be a call still awaiting its own decision, and it ends the wait early, never late. Sent with idle off too. |
| Allow: the asked call's row drawn running (`ui.render` `ToolUse` or `ToolGroup` `calls[]`, about 20 ms after the key); a row that runs with no dialog drawn passed without one (auto mode) and leaves the asks too. Deny or Esc: the call's `tool.call` resolving. Backstops: `classic.PostToolUse`, `classic.PostToolUseFailure`, the loop's `turn.complete`, `session.end` | `meridian idle activity turn_active\|idle --harness claude` | The last open dialog closed: `turn_active` while a main-loop turn runs, else `idle`. `PostToolUse` alone would hold `waiting` until an allowed command ends. Render hooks only record the edge and hand back the drawing. Each queued report sends what the session is in when the queue reaches it, and only when that differs from the last report that succeeded: a repeated render sends nothing, quick flips collapse into one call, and a failed report is sent again at the next edge. |
| `session.start` (TUI only) | `meridian idle config --harness claude` | Stays inert unless the role gate and the config say `enabled`. Under `claude -p` (`isInteractive === false`, no surface) it never calls Meridian. |
| `session.start`, after a reload or resume | `meridian idle status --json`, `meridian idle keepwarm status ...` | Rebuilds stage and chained-prompt timers from the stored schedule of this session's open stretch, skipping stages already done. |
| `turn.complete` without `agentId` | `meridian idle arm --harness claude --session <id> [--wake] [--prompt-nonce <nonce>] [--prompt-reply=<text>] [--background-tasks=<json>] [--user-text=...] [--assistant-text=...]` | A main-loop turn ended; the arm also records `activity` idle. Core parses any `--prompt-reply` against the pending prompt's nonce and returns `prompt_action` (`schedule`, `compact`, or `end`) alongside the stretch schedule. Non-return, non-prompt turns pass `--wake`. |
| `classic.Notification` with `notification_type = "permission_prompt"` | `meridian idle needs-permission --harness claude --message <text>` | Claude reports that a main-loop or background-subagent permission prompt is still unanswered. Meridian forwards one stateless `notify.needs_permission` notice; other notification types are ignored. |
| `prompt.submit` or `command.run` with origin `composer` (or `bridge`, the user's phone) | `meridian idle return --harness claude --session <id> --user-prompt` | The user is back. Timers are cancelled first, synchronously. |
| timer: push, warn | `meridian idle fire push\|warn …` | Core sends the notification itself and returns `prompt_action: "send"` when a state reminder or keepwarm ping is due. |
| prompt due (`fire warn` or chained timer) | `meridian idle keepwarm claim --harness claude --session <id> --stretch <n> [--context-tokens <n>] --can-compact` then `$.prompt.submit` | After waiting for a quiet prompt box using local signals only, the mod reports context tokens and claims the slot from core, which skips a context under `min_warm_tokens`, decides `compact-now` eligibility, reserves the slot, and renders the prompt text. |
| `session.compact` (main conversation, non-`precompute`) | `meridian idle keepwarm end --harness claude --session <id> --stretch <n> --reason=...` | Ends the stretch's prompts in core. |
| `/keepwarm [on\|off]` | `meridian idle keepwarm on\|off\|toggle --harness claude --session <id>` | Persists the session's keepwarm override in core. |
| `turn.start`, `turn.complete`, `tool.check` (main loop) | none beyond the above | Recognize prompt turns by their `[meridian-idle ... <nonce>]` header (surviving hot reloads between submit and `turn.start`) and deny non-read-only tools while a ping runs. |
| `prompt.edit`, `prompt.change`, `turn.complete` (main loop) | none | Remember when the prompt box was last touched or a turn last ended, so every injected prompt waits for a quiet box. |

Injected prompts (`task-notification`, `peer`, `plugin`, `sdk`, scheduled
triggers, Stop-hook continuations) are not returns.

The calls run one at a time in hook order (`needs-permission` and the
compaction excepted), so a turn's start never reaches Meridian after its end.

The mod never sends a notification, reads Meridian config files or
`MERIDIAN_*` variables, writes under `~/.meridian`, or prints to the terminal.
Its own diagnostics live in the plugin's `$.store` under the key `log` (last
100 lines).

## `/meridian-idle`

Prints the current stretch, anchor, time left on each timer, the keepwarm state
and pings sent this stretch, and the last log lines. It does not count as a return.

## `/keepwarm`

Prints the keepwarm state. With no argument it toggles first; `on` and `off` set
it. It does not count as a return.

## State reminder

A lead that sits idle until its cache expires may leave its work item behind the
conversation. When the cache warning acts, core answers `fire warn` with
`remind: true` if `[idle] state_reminder` (default on; `[harness.claude.idle]`
overrides it) is on, whether or not the session has a work item. Core owns that decision, so
the mod reads no setting for it and takes `remind` as it comes. The mod then submits one
plugin prompt, `[meridian-idle state-reminder <nonce>]`, that asks the model to
update its work item's recorded state in place (`meridian work show`
lists it), replacing what is stale and writing nothing if it is current or there is no work
item, and end its turn. Without a work item the reminder still offers `compact-now`: the
compaction summary then carries what resuming needs. Non-interactive and subagent sessions
never reach it, and core skips it, like a ping, while the context is under `min_warm_tokens`
(100,000 by default).

It is sent like a ping, with the same guards: a quiet prompt box, the cold-cache
deadline, no running turn, no compaction, no user return (the quiet box, below,
spells them out). It is a plugin prompt
without `asUser`, so the model does not read it as the user, the session log
files it as injected, and it is not a return. It is the one prompt
here whose turn may write: the keepwarm tool denial applies to pings only, and
its reply ends with the model's choice (below).

With keepwarm on the reminder takes ping 1's slot (its turn warms the cache
too) and pings 2 and on follow as usual. With keepwarm off it is one unrequested
turn and takes no slot. Core persists the prompt cycle in
`~/.meridian/idle/keepwarm/<harness>-<session>.json` so the owed reminder and
slot count survive restarts, resumes, and hot reloads. Core reserves the slot
and writes `pending_prompt` before the mod submits the prompt, so a crash or
reload cannot send a prompt twice. The cold-cache deadline still applies, and a
stop, compaction or cold cache that ends the stretch's prompts also drops it.

The reminder says its turn keeps the cache warm while the user is away. If it
offers a choice, core parses the reply's last line:

- `compact-now`: offered only when the latest response reports at least
  `compact_min_tokens` of input (100,000 by default). The mod reports the token
  count from `$.session.usage()` to `meridian idle keepwarm claim`; core checks
  `compact_min_tokens` and renders the prompt. With unknown usage core doesn't
  offer or act on the choice.
  The reminder says to choose it only after recording enough to resume.
- `stop-waiting`: offered only with keepwarm on. Ends the stretch's prompts, as
  on a ping.
- anything else: keep waiting.

Pings do not offer `compact-now` and ignore it: they change nothing, so the
state the model weighed at the reminder is the state it would weigh again.

On `turn.complete` of the reminder's turn (reason `answer`) with `compact-now`
the mod ends the stretch's prompts first (so no ping or chained timer races the
compaction, and a vetoed compaction does not restart them). It then waits like a
prompt does: the same quiet box, measured from the later of the last main-loop
turn's end and the last prompt change. That wait is what puts the call between
turns. The reminder's turn has just warmed the cache, so the wait ends a chained prompt's
`lead + warn_minutes - margin` after that turn; a draft in the box holds it until then
and another compaction pauses it. It gives up, with the reason in the log, when the
user came back (also during the reminder's turn), a main-loop turn is running (a task
notification woke the session), or another compaction landed meanwhile. Then it calls
`$.session.compact` with instructions to keep what the work item, if any, does not
hold (the user's latest requests, what is not yet recorded, where the
conversation stopped). The call runs outside the CLI queue, since it can take a
minute. The log ends `compacted`, `compaction skipped: <why>` (a hook vetoed it)
or `compaction failed: <error>`. The host runs `$.session.compact` through every
hook but the calling one, and on a real session the mod's own `session.compact`
hook did not see it (one "prompts are over" log line, not two); the prompts are
already ended either way. `state_reminder = false` turns all of this off.

## Keepwarm

Runs only in an interactive primary session. Starts at `[idle] keepwarm` (default
off; `[harness.claude.idle] keepwarm` overrides it). `/keepwarm on|off` (or a
toggle) calls `meridian idle keepwarm` to persist the override for this session
in `~/.meridian/idle/keepwarm/` (a primary session's shell can call the same
command). The override persists across restarts and `--continue`/resumes of the
same session, and resets to the configured default on `/clear` (which starts a
new session id).

With it on, the cache warning (core's `warn` stage, `idle.warn_minutes` before
the cache expires) is followed by a prompt that keeps the cache warm: ping 1
when `fire warn` answers `act`, then up to `keepwarm_pings - 1` more. Core owns
the stretch's prompt state and returns `prompt_action: "schedule"` with
`next_prompt_at` and `prompt_cold_at` on each later main-loop arm after a
warning that acted. A new main-loop arm replaces the timer and a user return
cancels it. Core reserves the slot before each submit, so a reload or crash can
cost a ping but never add one. Pings send no notification.

- **Quiet box.** A prompt is submitted only after the prompt box has been empty
  and untouched, and no main-loop turn has ended, for 10 s. Every check before the submit stops 1 minute before
  the cache would expire: the stage's scheduled time plus `warn_minutes` (from
  `idle config`) minus 1 minute. The deadline does not move when the timer runs
  late, so a late timer has less time or none. A skipped prompt spends no slot.
  When that deadline passes while a prompt waits, the mod still claims: core ends the
  stretch's prompts, so a later arm schedules none, or skips a context under
  `min_warm_tokens` and leaves its prompt owed.
- **Not the user.** The ping is a plugin prompt without `asUser`, so the model
  reads it as sent by the plugin, and the mod does not count it as a return.
- **Its turn.** The text carries a nonce; the main-loop `turn.start` that
  carries it names the ping's `turnId`, and only that turn's `turn.complete`
  with reason `answer` is read.
- **A running turn.** If the warning or a chained timer fires while a
  main-loop turn is in flight, nothing is sent and no slot is spent: that turn
  refreshes the cache, and its own arm sets the next timer (an owed reminder or the next ping) one lead
  later (the stretch is already `warned`). A user return cancels it as usual.
- **Tools.** While the ping's turn runs, main-loop tool calls that are not
  `isReadOnly` are denied. Subagent loops and the rest of the session are not
  touched.
- **Wake after warning.** A non-return, non-prompt wake turn (such as a task
  notification or peer message) after a warning that acted passes `--wake` on
  `idle arm` and opens a fresh warning cycle (new stretch, push, warning, state
  reminder, and fresh keepwarm budget, even after `stop-waiting`). A skipped or
  failed warning does not open a new cycle.
- **Stop.** A reply whose last non-empty line starts with `stop-waiting` (alone,
  formatted with quotes/markdown/punctuation, or followed by a colon/dash note;
  a reply that is only that word counts) ends this
  stretch's prompts; keepwarm stays on. The reminder's reply is read the same way. The ping
  text and the denied-tool reason both say so, and that stopping lets the cache
  go cold before the user returns.
- **Compaction.** A `session.compact` of the main conversation (trigger
  `manual`, `auto` or `plugin`, no `agentId`) during an armed stretch ends its
  prompts the same way and cancels the chained timer: the cache they protected is
  gone, and a ping would prefill the new summary and add a turn. `precompute`
  and a subagent's compaction change nothing. A manual `/compact` already counted
  as a return.
- **Your-turn push.** The ping turn's arm sends the last answer from a
  non-ping turn as `--assistant-text`, so the next notice does not read "ok".
  The answer is held in memory only: after a hot reload the next ping turn's
  arm has none, and that notice carries no assistant excerpt.

The mod keeps no record of the pings beyond its diagnostic `log`. Each ping is
in the session transcript, as a plugin prompt starting
`[meridian-idle keepwarm <nonce>]`, with the model's reply after it.

## Where it runs

`meridian claude` adds `--plugin-dir` for interactive launches by itself, and
sets `MERIDIAN_SESSION_ROLE`. To use the mod in a Claude session started
outside Meridian, with `meridian` on `PATH`:

```bash
CLAUDE_CODE_PLUGIN_DIRS=$(meridian idle mod-path) claude
```

Outside Meridian the role is unset and the mod asserts `--interactive`
itself, so only a TUI session ever arms.

## Developing it

```bash
claude plugin validate src/meridian/claude_runtime/meridian-idle
claude plugin test     src/meridian/claude_runtime/meridian-idle
```

The module is plain TypeScript the host runs directly: no build step, no
dependencies. `hooks/register.test.ts` covers each hook path against a fake
`meridian idle` and a fake host.

Claude Code lays build-specific type files into any plugin directory it loads
with `--plugin-dir` or `CLAUDE_CODE_PLUGIN_DIRS`: `.claude-plugin/types/**`
(about 800 KB, different per Claude version, with its own `.gitignore`) and a
56-byte `tsconfig.json` that extends it. The repo ignores `.claude-plugin/types/`
and the wheel excludes it; `tsconfig.json` is committed because it is tiny and
never changes. Claude also loads the mod fine from a read-only directory (an
installed wheel it cannot write to), so the launcher does not copy the mod.
