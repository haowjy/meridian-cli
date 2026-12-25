# State machine: the completion hold

When is a child spawn finished? A one-shot harness run (`codex exec`, `opencode run`) is
finished when its process exits. A *resident* child keeps its harness open between turns,
because it can start background work, wait on its own children or be messaged, so a turn end
doesn't prove it is done. The hold decides. Its state is one value, `HoldState` in
`hold_state.py`, and its rules are one precedence table, `decide(state, facts)`, with no I/O.
`_HoldProfile` in `resident_drain.py` reads the files and the clock and applies what `decide`
returns. Why each row is where it is: [completion-and-entry-points.md](completion-and-entry-points.md).

The diagram shows the states a reader needs. `HoldState` spreads them over `ask`, `answer`,
`lease`, `rearmed`, `stays`, `closing`, `reply`, `report_kept`, `reply_closes`, `sending`, `messaged`
and `turn_due`.

```mermaid
stateDiagram-v2
  [*] --> working: a turn runs
  working --> candidate: turn ends with an outcome
  working --> failed: transport closed during the turn
  candidate --> published: native task source and a ready tree (after a short settle)
  candidate --> settling: a message arrived in this launch
  settling --> working: the message's turn starts
  settling --> candidate: 1 s passes with no turn
  candidate --> asked: no task source: a confirmation ask is sent
  asked --> working: the child answers in a new turn
  candidate --> held: the child ran meridian spawn rearm
  held --> asked: the lease ends (blockers clear, spacing passes)
  working --> expiry: idle limit passes with no work
  candidate --> expiry: idle limit passes with no work
  held --> expiry: idle limit passes
  expiry --> answering: expiry ask sent, 300 s answer window
  answering --> published: the reply's turn ends: the reply is the report
  expiry --> closed: the ask is refused twice (idle cleanup)
  candidate --> published: meridian spawn done was latched
  published --> [*]
  closed --> [*]
  failed --> [*]
```

- **Only work renews the idle limit.** A rearm and work inside a turn renew it. A turn start,
  a Meridian nudge, a heartbeat or a user message doesn't. Otherwise a chatty idle child could
  keep itself alive forever.
- **A running turn outdates the candidate.** Later evidence must never publish an old reply.
- **A report the check promised to keep is never replaced by Meridian's own asks.** `reply` says
  what the next turn end answers: `work`, `check` (a confirmation ask alone) or `request` (a
  message, a wake or an expiry ask). A `check` turn's reply is not reported, unless the child
  rearmed in it. Once a check is delivered, `report_kept` makes every later reply an addition below
  the report. Without it, the last reply is the report. A message clears `report_kept` and changes
  `check` to `request`: its answer is the report, and Codex and OpenCode take it into the turn that
  is answering the ask.
- Codex delivers `spawn done` and `spawn rearm` through the Meridian MCP tool. Claude
  delivers them through Bash; the same completion transitions apply to either route.
- **A parent is woken** for unread child results on a ready tree, naming each owed launch
  once, and only after the ask or wake is delivered.
- `hold.json` (a checkpoint between turns) and `rearms.jsonl` (rearms granted) are side files
  in the launch directory, because spawn rows refuse unknown fields.
- Pi doesn't use this hold. It waits for its descendants to go quiet
  (`lib/harness/pi_completion_profile.py`, `lib/harness/pi_drain.py`). `--timeout` is a separate absolute ceiling over
  both.
- Change this diagram with `decide` in `hold_state.py`.

**What a rewrite could drop.** This is the largest machine in Meridian: fourteen fields, and a
decision table that fills most of a 670-line module. It exists because Meridian infers "finished" from a harness's turn ends,
renews, asks and timers. If the child said it was done (`meridian spawn done`) or a process
owned its descendants, most rows would have nothing to decide.
