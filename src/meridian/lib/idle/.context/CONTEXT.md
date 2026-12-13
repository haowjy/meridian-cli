# Idle policy

A certain background wake holds the push until delivery or user return; a known
wake before cache expiry drops the warning. A subagent waiting for permission
does not qualify as a wake.

KB `spawns/idle-notifications.md` records the policy and the reasons behind it.

**Turn activity is not idle policy, but rides its adapters.** `activity.py` records the
calling primary's turn edge in its `primary_meta.json` (`spawn list`'s `activity`), from the
caller identity: a row only when it is a running primary of the reporting harness. The
runtimes report it whatever the idle config says (`meridian idle activity`, which skips the
role and idle gates), because turning notices off must not turn `activity` off; `idle arm`
records the turn's end itself, so a turn end that arms costs no second process. That record
runs only after the arm returns and never fails it (the stretch is already open and must be
timed): a failed record shows as `activity_error` in the reply, and a runtime whose arm
failed, timed out or replied with it reports the end through `idle activity` instead. It lives in
`primary_meta.json`, not `IdleState`: `IdleState` is `extra="forbid"` and older builds would
fail to read a new field, while an unknown `activity` value already reads as `None`.

Core claims the warning once per stretch, whatever the harness, and sends it
through the configured notify routes. Prompt-cycle policy (state reminders,
keepwarm pings, `compact-now`, `stop-waiting`, and cycle endings) lives in
`keepwarm.py` and `service.py`, backed by per-session state under
`~/.meridian/idle/keepwarm/<harness>-<session>.json` (`KeepwarmStore` in
`lib/state/idle_store.py`). Older Meridian builds glob only
`~/.meridian/idle/*.json`, so the subdirectory keeps `IdleState` (`extra="forbid"`)
unchanged for older builds while persisting prompt state and `/keepwarm` overrides
across restarts and resumes. Active cycle fields on `KeepwarmState` apply only
while `IdleState.stretch_open` is true and `KeepwarmState.stretch == IdleState.stretch`;
closing `IdleState` invalidates the cycle automatically without touching keepwarm
state. `IdleStore.gc()` deletes stale `idle/keepwarm/` files with no override after seven
days, and trims stale files whose `keepwarm_override` is set down to the override alone
(clearing `stretch` and cycle counters so a session resumed after `IdleState` is collected
keeps its override without matching a fresh `stretch = 1`). Whenever an operation touches
both files, it acquires the `IdleState` lock before the `KeepwarmState` lock.

The state reminder (`[idle] state_reminder`, default on, overridable under
`[harness.<h>.idle]`) is decided here: when `fire warn` acts, core marks the
stretch warned, marks the reminder owed when enabled, and returns
`prompt_action: "send"` (alongside legacy `remind: true` for older mods) with or
without a work item. The reminder also carries `compact-now`, which a session
without a work item needs as much. The notice goes out before keepwarm state is
updated.

Adapters report facts; core decides. Before claiming a prompt slot, the Claude mod
reads `$.session.usage().context.tokens` (after its local quiet-box hold, with no
CLI polling during the hold) and the agy sensor returns `PromptFacts`
(`_wake_blocker()`, `_context_tokens()`, and `terminal.verify()`). Core's
`claim_prompt()` compares `context_tokens` against `policy.compact_min_tokens`,
computes `compact_offered` and `compact_skip_reason`, reserves the slot and writes
`PendingPrompt` with a core-generated nonce before the adapter submits or queues
the prompt, and renders the prompt text from core policy content (`IdlePromptContent`)
through the harness's `ProcessPorts.format_idle_prompt` (Claude and `agy` add their own
headers and protocol lines; harnesses without one get neutral policy text). On turn end, Claude extracts the nonce from `[meridian-idle ... <nonce>]` in `turn.start` and
`agy` looks up the turn's origin (wake vs prompt nonce) from `hook.py`'s per-process injection
journal (`proc_dir/injections/<conversation>.jsonl`) keyed by transcript byte offset, passing
the result to `arm`, which parses `prompt_replies` and returns `prompt_action` (`schedule`,
`compact`, or `end`). On `agy`, persisting sensor cursors in `proc_dir/sensor/<conversation>.json`
lets an MCP server restart reattach (`sidecar.run(..., reattach=True)` + `Keepwarm.recover()`)
without closing the stretch or losing `pending_prompt`, while a new `agy` process starts with a
fresh `proc_dir`, closes the old stretch, and drops foreign-process queued prompts. A
main-conversation compaction on Claude ends the stretch's prompts via `idle keepwarm end`
(`precompute` does not).

For sensors like agy's, the sidecar drives timers, refused-prompt backoff retries,
and compaction through `Keepwarm` (`sidecar_keepwarm.py`), calling `IdleService`
directly. The sensor queues prompts through `PromptSink` (`prompt_facts` before
claiming, `send` with core's nonce and text) and executes compaction through
`CompactSink`. A separate task waits ten seconds after the reminder's turn, within
the cache deadline core computed. The sink returns `CompactionOutcome` (including
`notice_offset` and `draft_error`); core's sidecar driver sends the outcome through
the same `end_waiting` path, and logs `compact_skip_reason` and `draft_error` to
`debug.jsonl` (`idle.compaction`). See
[agy's state machines](../../harness/agy/.context/state-machines.md) for terminal
checks and compaction turn accounting.

When `prompt_facts` returns a `Refusal`, no slot is claimed and an owed reminder
stays owed: `sidecar_keepwarm.py` logs `idle.prompt_skipped` in `debug.jsonl` and,
when `retryable`, retries with bounded backoff (15 s, 30 s, 60 s) before `cold_at`
without polling past it; a turn end or close cancels the retry. A stage timer in
`sidecar._drive` that lands while `busy()` is true records `idle.stage_skipped`
(`reason: "busy"`) and doesn't fire: that turn's end arms the stretch again and
places the stage anew. Waiting for busy to clear would fire the old stage instead,
before a hook-armed harness (Codex) records the new turn end.

**End notices and keepwarm off:** Non-compaction endings set `notify_end = kw.sent > 0`.
With keepwarm off (`sent == 0`), the state reminder's own turn is the last idle turn with
no end notice and no quiet marker, so `agy` stays listening for messages and finished spawns.
The end notice and quiet marker happen only when Meridian stops something it was doing
(keepwarm pings that were running, or a `compact-now` outcome the model has to relay).

**Wake after warning:** A non-return, non-prompt wake turn (`wake=True`) arriving after a
warning that acted (`done["warn"] == "sent"`) opens a fresh stretch (`stretch + 1`,
`anchor = 1`, `done` cleared, `last_turn_id` preserved, fresh `KeepwarmState` cycle),
including after `stop-waiting`. Skipped (`skipped:late-fire`, `skipped:early-fire`) and
failed warnings do not count as warned, so a laptop that slept does not set off extra
cycles. Legacy callers that omit `--wake` do not trigger the reset.

**Auto-compaction on `agy`:** An auto-compaction `CHECKPOINT` (not Meridian's or the user's
`/compact`) yields `IdleEvent(kind="compaction")`, which calls `end_prompts` and stops
keepwarm pings on `agy` just like Claude (`notify_end = kw.sent > 0`). agy usually compacts
mid-turn and the turn goes on to answer, so the sensor reports the compaction and then that
turn's end.
Core's `done["warn"]` persists, so an acted warning is not replayed.
