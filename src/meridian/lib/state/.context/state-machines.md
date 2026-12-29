# State machines: chats, primaries and work items

## A chat's generation

A chat (`c<id>`) is the conversation Meridian tracks for one harness session. A spawn runs
in one chat. A primary can change chats when the harness starts a new conversation inside the
same process, as Claude's `/clear` does. A chat has no file of its own: its events are lines
in the runtime root's `sessions.jsonl`, folded by `session_fold.py`. One *generation* is one
`(chat_id, session_instance_id)` pair.

```mermaid
stateDiagram-v2
  [*] --> live: start event, lifetime lock and lease taken
  live --> live: update event (native session bound, work item, spawn)
  live --> stopped: stop event, lease removed, lock released
  live --> stopped: cleanup_stale_sessions (lock free, process gone)
  stopped --> live: a resume starts a new generation of the same chat
```

- **Writers.** `session_store.start_session` appends the start event, takes the chat's
  lifetime lock and writes its lease. `stop_session` appends the stop event. `update` events
  bind the native session (`session_binding.py`), attach a work item, or name the spawn.
- **The binding never changes.** A chat keeps one `(harness, native_store,
  harness_session_id)`. An empty field may be filled once. A different value is refused,
  except through a `relocate` event, so a chat never silently points at another conversation.
- **`/clear` is not a transition of the chat.** The harness opens a new conversation, so
  Meridian stops the old chat and starts a new one, whose `moved_from_chat_id` names the old one.
  A native `/resume` into a session Meridian had no chat for starts one too, without that field:
  it is older work, not a continuation. Pi's exit doesn't say which it was, so it counts as a move. The launch keeps the entry chat's lifetime
  lock (`launch/.context/CONTEXT.md`, "Environment and lifetime").
- **After a crash** the last event is a start with no stop. Whether the chat is live comes
  from its lifetime lock and lease, not from the journal. `cleanup_stale_sessions` appends the
  missing stop.
- Change this diagram with `session_fold.py` or `session_store.py`.

## A primary's activity

`<launch>/primary_meta.json`, field `activity` (`primary_meta.py`): what a running primary is
doing. `meridian spawn list` shows it, and meridian-comms reads it to choose who may be
offered a message.

```mermaid
stateDiagram-v2
  [*] --> starting
  starting --> unknown: native TUI started, nothing reported yet
  starting --> idle: harness ready
  unknown --> idle: runtime reports session start or turn end
  unknown --> turn_active: first report lands mid-turn (agy's first poll, a failed start report)
  idle --> turn_active: a turn starts
  turn_active --> idle: turn ends
  turn_active --> waiting: the turn stops on an approval or question
  idle --> waiting: a background subagent asks between turns (Claude, Codex, OpenCode)
  waiting --> turn_active: answered, denied or dismissed, and a turn runs
  waiting --> idle: answered with no turn running, or the turn ends (Esc, abort)
  idle --> finalizing: the harness exits
  turn_active --> finalizing: the harness exits
  waiting --> finalizing: the harness exits
  unknown --> finalizing: the harness exits
  finalizing --> [*]
```

`waiting`: the harness can't go on until the person answers an approval or a question it
raised; a prompt the person opens between turns is not a wait. When the last open ask closes,
the row goes back to `turn_active` or `idle`.

- **Pi** reports it only mid-turn, from `ui_prompt_start`/`ui_prompt_end`.
- **Claude**'s mod reports it while any permission or `AskUserQuestion` dialog is open, a
  background subagent's included, so it can follow the main turn's `idle`.
- **Codex and OpenCode** report it while any runtime request is open on the attach stream
  (`request/opened` until `request/resolved|failed|cancelled`). The permission broker surfaces
  approvals (and Codex's user-input requests); the OpenCode 2 connection surfaces question
  forms (`form.created` until `form.replied` or `form.cancelled`). Every way an ask can go
  unseen closes it: the connection stopping or Codex's socket closing cancels its requests, the
  stream ending clears them in the attach, and an OpenCode stream reconnect re-lists the open
  asks and forms and closes the ones gone (all of them when the server can't say).

`unknown` is no stored value: `spawn list` shows it for a running primary whose file has no
`activity`, or no file. A Claude row has no runner write and gets its first file from the mod.

This is a projection, not authority. Two writers:

- Codex and OpenCode (managed): `primary_attach.py` follows the server stream and rewrites the
  whole file (`write_primary_metadata`).
- Native primaries: the runner writes `starting` and `finalizing` through
  `write_native_primary_metadata`, and the runtimes report each turn edge through
  `record_turn_activity` (the Claude mod and Pi extension via `meridian idle activity` or
  `idle arm`; agy's hold from its sensor). Both read-modify-write under the published-artifact
  lock, so the runner's TUI-started write keeps a turn already reported, and `finalizing` wins
  over a report that arrives late. A runtime too old to report leaves the row `unknown`.

**What a rewrite could drop.** The managed attach could report through the same seam instead
of owning a whole-file copy in memory.

## A work item

A work item is a directory, `work/<slug>/` (active) or `archive/work/<slug>/` (done), with
`__status.json` beside its files (`work_repository.py`, `work_state.py`). Where the directory
is decides the state. The `status` field is a label.

```mermaid
stateDiagram-v2
  [*] --> active: work start (status "open")
  active --> active: work update sets any label except "done"
  active --> done: work done moves the directory to archive/
  done --> active: work reopen, or work start / switch on its name
```

- **Archive** moves the directory first, then writes `status: done`. A crash between the two
  leaves an archived directory, which reads as done.
- **Reopen** writes the status first, then moves the directory back. A crash leaves an
  archived directory with an active label. The repeat finishes the move, and
  `repair_work_item` normalizes the label from the location.
- `"done"` is refused as an active label, so there is one way to finish an item.
