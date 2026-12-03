# State machine: an agy watcher

One sandboxed background command for one agy process and conversation. The `Stop`
hook passes the loop inline to system Perl because the sandbox hides Meridian and
the plugin files. The command holds that conversation's watch lock until it exits.
Only agy wakes the model, in response to the exit of a command the model started.

For `meridian agy`, the parent does not own the hold or the watcher. The project
hook and the user-wide MCP server share the same process key: agy's PID and birth token. Before reaping agy, Meridian reads the MCP
server's published rows in that process directory. It prints a resume command only
if they identify one chat; no first prompt means no row, and multiple chats after a
conversation switch are ambiguous. The notice sweep can delete the process directory
once the PID/birth no longer matches.

```mermaid
stateDiagram-v2
  [*] --> watching: model starts command and it acquires the lock
  watching --> watching: session busy or no new work
  watching --> wake: idle and unoffered inbox or child-result stamp
  watching --> orphaned: parent process gone
  wake --> [*]: print notice and release lock
  orphaned --> [*]: release lock without notice
```

- `guard.sh` marks the conversation busy before each model call. `Stop` clears it when
  the turn ends and asks for a watcher if no command holds the lock, including after
  a wake, unless the conversation is quiet after a failed compaction. Esc can leave the
  busy mark behind; agy
  will not wake for a background command again until the person types.
- The sandboxed command polls empty stamps, never the inbox or the child results.
  The inbox owns its stamp. The MCP server polls for finished owed children of its
  held row only while the watcher runs and the conversation is idle. It writes an
  empty, per-process child-result stamp for a new batch; the ordinary inbox is
  unchanged. The stamp contains no child ID or report and grants no access.
- `PreInvocation` checks the child-result stamp outside the sandbox. It re-reads owed
  rows for its own conversation and delivers only finished results. It shares
  `spawn collect`'s byte budget and acknowledgement record but includes reports for
  current launches as well as past ones. If a wait took the results
  after the stamp, the hook no longer delivers them. A stale stamp can still wake
  the session in the time between the wait and the next poll. If the hook cannot read
  or record the delivery, it leaves the stamp for the next model call. The re-armed
  watcher ignores the unchanged stamp if a hook already had a chance to deliver it.
- The hook removes the stamp after offering the batch or finding nothing to deliver.
  The server remembers the signaled launch keys for that hold so a re-armed watcher
  does not wake for the same unacknowledged results. The stamp is not consumption:
  results remain owed until acknowledged or read by an observing command. On restart
  the server can offer unacknowledged results again.

## State reminder compaction

At registration the hook writes `terminal` in the process's `requests/<conversation>.json`.
The address comes from inherited `HC_TERMINAL_ID` for herdr or `TMUX_PANE` and the socket
path in `TMUX` for tmux. In tmux inside herdr the pane is the target, not the outer
terminal. Without a `terminal` field, the sensor can still send a reminder but cannot
offer `compact-now`.

The sensor offers `compact-now` only when the address resolves to the registered agy
process: the process birth matches, it is at or below the terminal's reported process,
its TTY matches, and its job is in the foreground. A launcher can be above agy even when
agy owns the screen (`meridian agy` keeps a parent). Before typing, the sensor checks
ownership again and requires the conversation's presence lock and an unchanged transcript
since the reminder's reply. It leaves tmux copy mode; in herdr, `hc read` already reads
the live screen regardless of a viewer's scroll position. It reads the input box twice
and touches nothing if the draft changed. Ctrl-U clears to the start of the
current logical line; repeating End and Ctrl-U clears the lines and the breaks between
them. A shrinking draft or rows uncovered by its scroll indicator are not new text.
If clearing stalls, the sensor reports a failure; if new text appears, it stops
without waking the model. It types `/compact` without Enter, then checks the slash menu
and exact command before pressing Enter. These reads and keystrokes aren't atomic.
herdr holds viewer keys during a batch, but can delay the batch until the viewer
stops typing and still runs it if its client disconnects. A batch of Ctrl-U,
`/compact` and Enter can therefore submit part of a new multi-line draft without
a chance to recheck. If interrupted, Meridian doesn't erase or retry the command.

After a confirmed compaction, the sensor retypes the visible draft without Enter,
only into an empty box in the same idle conversation. It leaves agy's hidden-row
indicator out of the draft. A screen capture can't separate wrapping from line breaks
or recover text scrolled out of view. herdr's named keys can't retain every character;
tmux pastes the text so a leading `?` doesn't open agy's shortcuts. Restoring the
draft is best effort.

The sensor looks for the `/compact` step it just submitted and agy's following
`CHECKPOINT`. It confirms compaction from the transcript, not from the terminal
command's exit code. While agy shows `Compacting conversation…`, the sensor keeps
waiting for that checkpoint. A person's `/compact` counts as a return and closes the idle
stretch without arming. A standalone checkpoint or Meridian's `/compact` ends the
prompts without arming or recording a return. For a checkpoint within a normal turn,
the turn still arms the idle schedule and its `compacted` flag ends the stretch's
prompts. The sidecar logs the compaction outcome in the launch's `debug.jsonl`.

The watcher exits to deliver the reminder. `Stop` still asks for another watcher
when the model chooses `compact-now`: otherwise there would be no watcher to deliver
a skip notice or wake for messages after a successful compaction.

If an idle compaction fails, the sensor queues one quiet notice with the skip
reason and asks the model to relay it. Before changing the inbox stamp it stores the
transcript offset at `quiet/<conversation>` in the private PID/birth directory. The
stamp wakes agy through the watcher that exits for it; `Stop` sees the quiet marker
and doesn't ask for another. If another native task wakes agy first, the hook leaves
the notice queued until the watcher exits. The notice has no cache deadline: the wake
costs a model call either way. The hook doesn't inject the notice into another process
or after a typed prompt, and doesn't retry it. No notice is
queued for a user return, a changed draft, a running turn, or a conversation or
transcript that can no longer establish that the attempt still belongs to it.

While quiet, inbox messages and finished spawns wait for typed input. The hook
checks only the transcript past the recorded offset; an explicit user step clears
the quiet marker before the typed turn's `Stop`. The sensor clears the mark when the TUI drops
the conversation's presence lock (including on `/clear`); a fresh registration clears
its own mark, and a different PID/birth never inherits one.
