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
the warning acts, the setting is on and the session has a work item (resolved the
way every "current item" is, so a `work switch` counts). The mod only submits the
prompt, so the `idle config` reply carries no setting for it. It rides the same
single warning as ping 1, for the same reason: re-claiming `warn` would send
another notice, and remembering the reminder needs an `IdleState` field older
builds cannot read. So the mod keeps the reminder owed in its own `$.state`
stretch record until it submits it, and a turn running at the warning only
delays it. The notice goes out before `remind` is decided. The mod, not core,
acts on the reminder's reply: a last line `compact-now` makes it compact the
session while the cache is warm, once the box is quiet; it measures its own
cold-cache deadline from the reminder's turn and stops if another compaction
lands first. Core does not see the Claude mod's choice.

The sidecar hands `remind` to a sensor that takes prompts (`PromptSink` in
`harness/idle_types.py`); core names no harness. agy's sensor queues the reminder in the
conversation's inbox when its watcher can wake it. The reminder offers `compact-now`
only with a terminal the sensor verified. The sensor reports which prompt the reply answered;
core reads the same last-line choices as the Claude mod. A `CompactSink` acts on
`compact-now` only from an offered reminder, never a ping. That choice ends the prompts
even if the compaction is skipped. A separate task waits ten seconds after the reminder's
turn, within that turn's cache deadline (lead plus warning window minus the one-minute
margin). A return or teardown cancels it. The sink rechecks the conversation and box
before typing and checks the box again before pressing Enter. A standalone checkpoint
or the sink's own command ends prompts without recording a return or arming. A normal
turn with a checkpoint still arms; Keepwarm ends the prompts for that stretch.

Keepwarm for such a sensor is timed here, not in a mod: `Keepwarm` (`keepwarm.py`) holds one
in-memory `Stretch` record and sends every prompt through one `_send_next`; the coordinator
builds it only when the sensor is a `PromptSink` and calls it on a warning that acted, a turn
end and a user prompt. Ping 1 goes out when `fire warn` acts (the reminder takes its
slot), each later one a `lead` after a non-return turn end of the stretch (the lead taken from
the arm that placed the warning, as Claude's mod does), up to `keepwarm_pings`, stopping a
minute before the cache would expire; a return cancels, and an `IdleEvent.prompt_replies` entry ending in
`stop-waiting` ends them. A sensor that could not deliver spends no slot. A sidecar with no record
(it restarted mid-stretch) can send a reminder if a warning acts, but records a zero ping
limit for that stretch. Core's `done["warn"]` persists, so an acted warning is not replayed.
