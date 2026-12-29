# Pi result delivery

Results are consumed per launch, not per spawn: continue retains the spawn ID.
Missing coordination files mean empty; malformed or wrong-parent authority means
unknown. Missing or unreadable task logs are unavailable, not empty output.
`observed-launches.json` is shared with Python and Claude; change its schema in
both the extension and `lib/state/spawn_observations.py`.

The watcher treats canonical direct `parent_id` rows as this session's children and
delivers only those launched with `launch_mode: "background"`: a launcher that waited for
a foreground child already has its result, so only the launching Bash record can still
owe one. That rule is core's `state.spawn_ownership.is_owed_child`, which the extension
mirrors as `isBackgroundLaunch`; change the two together. An `originating_bash_id` on a
background delivered row transfers the launcher's obligation
to its child. Which parents count as direct is core's rule, not a second copy: a live
primary owns the direct children of every primary generation of its chat, so a
`--continue` resume delivers what the crashed generation launched, while a nested or
spawned session owns only its own children. Meridian computes that parent set at launch
and passes it in `_MERIDIAN_PI_OWED_PARENT_IDS`; the variable is absent outside a
Meridian launch, where the watcher scopes itself to the current spawn. Logs, timers,
origin sidecars, and remembered scans cannot supply child authority. A candidate cache reduces idle reads but is not authority: revalidate canonical
state and the exact parent before delivery. Continued launches and past owed launches
remain independent obligations.

## When delivery is open

`mayDeliver` in `meridian-spawn-watch` is the whole rule. It reads how the chat's last run
ended, which is known only at `agent_settled`: `agent_end` can be followed by a retry or a
compaction. A run ended normally when it was not aborted and its last reply did not stop on
an error. In the TUI, cancelling automatic compaction also counts as an interrupt:
Pi reports it at `session_compact_failed`, but not at `agent_settled`. The last reply
can still look successful, so reloading loses this interrupt.

| Last run | At a tool boundary | While idle |
|---|---|---|
| none yet since the session opened (start, resume, reload, new, fork) | yes | no |
| ended normally | yes | yes |
| interrupted or failed | no | no |
| interrupted or failed, and the person has prompted since | no | no |

- After an interrupt or an error, only a run that ends normally *after a prompt from the
  person* reopens delivery. A run another extension starts, such as an incoming
  `meridian message`, does not, unless the person types into it while it is going. A prompt
  another extension swallowed before any run started does not count.
- A session that opens, or an extension that reloads, starts from what the session holds: when its
  last assistant message has `stopReason` `aborted` or `error`, the last run was interrupted or
  failed. Pi saves that message even when Esc comes before the first token or during a tool.
  Known gap: when an incoming message's run ends normally after the interrupt, a `/reload` then
  forgets the interrupt.
- Idle delivery also waits from a prompt's `input` event to its `agent_start`. Pi says it is
  idle there, and a delivery that takes the run makes Pi refuse and drop the typed prompt. The
  `input` handler must never await. Another extension can swallow a prompt, and then no run
  follows, so the wait ends by itself after 30 seconds. `shared/prompt_in_flight.ts` keeps this
  fact for `meridian-message` too: a message that arrives there is held, unanswered, and joins the
  prompt's run. If a second prompt is on its way at the first prompt's deadline, the
  held message is refused rather than starting a run or outwaiting the sender.
- One delivery is outstanding at a time.
- A session start opens nothing while idle because a resumed lead's prompt cache is cold: a turn
  the user did not ask for re-bills the whole context for a status ping.

A spawn has no person at the keyboard; its prompts arrive over RPC and count as the person's.
A spawn whose run is aborted or fails is over: Python records the failure at `agent_settled` and
cancels its children, so the closed gate cannot strand it.

## Incoming messages

`meridian-message` answers `posted` before Pi has saved anything, so a message must not depend on
Pi's queues surviving. It never enters the steering queue: Esc empties that queue, and Pi puts
back in the editor only what the person typed. A custom message in it vanishes.

| Pi, when the message arrives | What happens |
|---|---|
| idle | `sendMessage` with `triggerTurn: true`. Pi marks the run active at once, so a prompt sent next joins it. `sendUserMessage` runs every `input` handler first, and Pi refused a prompt sent in that wait |
| running | `triggerTurn: false`. Pi keeps the message aside and adds it to the session when the turn ends, however it ends: a tool boundary, the last reply, Esc, `/compact`, or quitting. The next request carries it |
| a person's prompt is on its way | held until its `agent_start` (above) |
| manual `/compact`, `/tree` navigation | refused. Pi would start a run on a context it is about to replace |

- `triggerTurn: false` starts no request, so a message that lands after the last reply would sit
  unread. At `agent_before_settle` the extension continues a completed turn when a message comes
  after the session's last assistant message. Esc during a reply skips that event. Esc during
  a retry leaves an error outcome, and Esc during automatic compaction leaves the previous
  reply's outcome. Neither cancellation may start another request.
- Known gap: a message that arrives while another extension's `agent_before_settle` handler is
  still working, after this one ran, is saved but read only with the next prompt.
- Pi gives no event for a `/tree` navigation that is cancelled or fails, so the refusal ends when
  Pi says it is idle again, not at an event.
- With no model or login, the message is saved and Pi shows the error below it. A user turn was
  dropped there.

## What counts as arrived

**A delivery has arrived when its `delivery_id` is in the session's entries.** Pi runs the
handlers of `message_start` and `message_end` before it saves the message, so neither proves
arrival. The receipt is written at `context`, the first event after the save, and before the
model request that reads the report. `agent_settled` checks again for a run that was stopped
before it reached `context`.

| What happened | Result |
|---|---|
| Pi dies before the save | no entry, no receipt: owed, and delivered again |
| Pi dies after the save, before the receipt | the reopened session has the entry: the collector writes the receipt and does not send it again |
| the receipt write fails | the same, and `delivery-fault.json` says so until a write works |
| Esc drops a delivery queued into a running turn (Pi sends no event for it) | owed again at the next run that ends normally |

A dropped delivery is released only at a normal end, not at the interrupt: Pi has emptied its
queue by then, so what is still missing cannot turn up later.

Nothing is carried across `/reload`. Pi refuses a reload during a run, so the entries already
say what arrived.

For a spawn, Python must not take a receipt as finished work while it still has the delivery's
run to read. It records each delivery's public `message_start` in `delivery-observations.json`,
and a receipt without that record blocks completion and then fails with a diagnostic. The event
comes first and the receipt second; Python accepts either order. Never invent the missing
record or delete the receipt to force readiness.

## Collecting

Before sending a bare Bash result, rediscover after terminal state: cached
absence cannot prove that a child has not taken over its obligation. Revalidate
that discovery through claim and send. Failed or superseded full discovery stays
owed; cached candidates cannot clear its fault. Timer and watcher requests do no
polling I/O while Pi is active.

A tool-bearing turn boundary and late idle fallback serialize through one owner.
Each notification has bounded members and bytes. Every included result must retain
its identity, terminal outcome and a way to retrieve full output; optional detail
cannot crowd out those fields or starve later results. Unreadable evidence fails
closed. Explicit waits use the CLI.

Bash tool results include outcome evidence independently of log contents. An
available empty log can accompany success, nonzero exit or an execution fault;
none may be inferred from the text alone. Terminal wait/output consumes only when
available output and its outcome are returned, with consumption persisted first.
Unavailable logs, incomplete exit evidence and execution faults remain owed;
an empty fault diagnostic is still a fault. Wait cancellation is checked inside
the acknowledgement slot. Cancellation before staging leaves work owed; an already
staged acknowledgement may land and returns its result rather than pretending to
roll back. Artifact reads, `/ps` previews
and `/pslogs` are inspection, never consumption. Automatic Bash notices retain
execution-fault details under the same bounded-detail rules as spawn errors.

A tracked terminal result stays owed during active tool waits so a wait can
consume it before automatic publication. Queue at most one backlog message per
native opportunity; a later boundary or idle transition opens another.

The collector is finite: after reading only its bounded publication slice, it
rereads those selected canonical child IDs independently of the hint cache, takes
one final evidence snapshot, and subtracts consumed, leased, claimed, or changed
initial members. It never substitutes new arrivals. Unrelated root churn cannot
withhold an otherwise stable selected child. Excluded, new, and unstable work
remain owed. Delivery before the next inference is not guaranteed when an attempt
cannot obtain stable, readable evidence. The custom message carries
`details.delivery_id` and `details.work_ids`; its receipt records exactly those.

Steer joins Pi's native queue and is ordered by Pi with any other queued input; it
is not a priority channel over user steering. Arrival means the message entered the
context, not that the model acted on it.

The boundary path carries the native operation abort signal and publishes only for
completed outcomes with actual tool results. Error, aborted and non-tool turns do
not open a publication window or force continuation. Every shutdown stops watcher
timers before Pi invalidates the old context.

Python's `harness/command_ports.consumed_launches` (CLI observations from
`state/spawn_observations.py`, Pi's receipts and dismissals from
`lib/harness/pi_private_state.py`) and the watcher independently read
delivery receipts, CLI observations and dismissals across all owned parent
generations. Keep their consumption semantics aligned. A damaged source is not
empty: core warns and skips it; the watcher fails closed for its current parent,
but warns and skips an older parent's damaged source so it cannot silence the
current session. Cross-generation consumption prevents replay after resume.
