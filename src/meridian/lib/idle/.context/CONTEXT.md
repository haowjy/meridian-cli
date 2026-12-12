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
through the configured notify routes. The Claude mod's keepwarm pings ride that
one warning (ping 1) and time the later pings itself
([README](../../../claude_runtime/meridian-idle/README.md)).
The keepwarm default and ping count (`[idle] keepwarm`, `keepwarm_pings`,
overridable under `[harness.claude.idle]`) reach the mod in the `idle config`
reply, and only an interactive primary acts on them. A main-conversation
compaction ends the stretch's prompts (a `precompute` compaction does not), as
does a prompt that would go out after the cache is already cold.
Do not make core re-claim `warn` per anchor to carry them: every ping would then
send another notice, and remembering the single notice needs a new `IdleState`
field, which older builds cannot read back (`extra="forbid"`).

The state reminder (`[idle] state_reminder`, default on, same `[harness.claude.idle]`
override) is decided here, not in the mod: `fire warn` answers `remind: true` when
the warning acts and the setting is on, with or without a work item: the reminder
also carries `compact-now`, which a session without a work item needs as much. `remind` is
now only the resolved setting, but it stays a `fire warn` reply field: the mods and sensors
already installed read it there, and the `idle config` reply carries no setting for it. It rides the same
single warning as ping 1, for the same reason: re-claiming `warn` would send
another notice, and remembering the reminder needs an `IdleState` field older
builds cannot read. So the mod keeps the reminder owed in its own `$.state`
stretch record until it submits it, and a turn running at the warning only
delays it. The notice goes out before `remind` is decided.

The reminder offers `compact-now` only if the harness can read the latest response's
context and it meets `compact_min_tokens`. The setting reaches Claude through `idle config`
and agy through `PromptSink.send`; idle core does not read either transcript. When a
reminder does not offer compaction, both harnesses record the reason (the Claude mod in its
status log; agy through `SendOutcome.compact_skip_reason` into `debug.jsonl`'s
`idle.compaction`).
The Claude mod parses Claude's reply itself and acts on `compact-now` only when it
offered it. The mod waits for a quiet prompt box, measures its cold-cache deadline
from the reminder's turn, and stops if another compaction lands first.

For sensors like agy's, the sidecar times prompts through `Keepwarm` (`keepwarm.py`).
The sensor queues prompts through `PromptSink`. On turn end it reports delivery separately
from any text replies, so `Keepwarm` can end after the last prompt even without a reply.
`CompactSink` is the sensor's optional compaction capability. `Keepwarm` acts on
`compact-now` only if the reminder
offered it, never on a ping. The choice ends the prompts even if compaction is skipped.
A separate task waits ten seconds after the reminder's turn, within that turn's cache
deadline (lead plus warning window minus one minute). Another turn cancels the attempt.
The sink returns the outcome, including the transcript offset for the notice
and whether it put back a draft. Core sends the outcome through the same ending as the
other cases; a return, closed stretch or teardown only records the skip. See
[agy's state machines](../../harness/agy/.context/state-machines.md) for terminal checks and
compaction turn accounting.

`Keepwarm` holds one in-memory `Stretch` and sends every prompt through `_send_next`.
The coordinator builds it only for a `PromptSink` and calls it on a warning that acted,
a turn end and a user prompt. When `fire warn` acts, the first prompt is the reminder
if owed (it counts toward `keepwarm_pings` when keepwarm is on), otherwise the first
ping if keepwarm is on. Each later prompt is due one
lead after a non-return turn end (using the lead from the arm that placed the warning).
`_end_waiting` ends the in-memory prompt record once; it doesn't close the store's idle
stretch or change the push and warning schedule. It calls the sink on a
`stop-waiting` reply, an idle compaction outcome, the end of the turn that received the
last prompt, or when there is nothing to send at the warning or the prompt deadline
has passed. Automatic compaction is an ordinary turn end and doesn't stop prompts
on its own. The store must still have that stretch open. A prompt doesn't count against
the limit if the sensor reports it could not queue it (`SendOutcome.sent` is false):
`Keepwarm` logs the reason to `debug.jsonl` (`idle.prompt_skipped`) and, when the refusal is
retryable, retries with bounded backoff (15 s, 30 s, 60 s) before `cold_at` without polling
past it; a turn end or close cancels the retry. A stage timer in `sidecar._drive` that lands
while `busy()` is true records `idle.stage_skipped` (`reason: "busy"`) and doesn't fire: that
turn's end arms the stretch again and places the stage anew. Waiting for busy to clear would
fire the old stage instead, before a hook-armed harness (Codex) records the new turn end. A
sidecar that restarts mid-stretch can send a reminder if a warning acts, but records a zero
ping limit for that stretch.
Core's `done["warn"]` persists, so an acted warning is not replayed.
