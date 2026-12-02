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
  a wake. Esc can leave the busy mark behind; agy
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
ownership again and checks for the `? for shortcuts` footer and an empty prompt box:
a bare `>` or agy's `> Auto mode: …` placeholder. It also needs the conversation's
presence lock and an unchanged transcript since the reminder's reply. Before typing
or pressing Enter in tmux, it checks `pane_in_mode` and skips if copy mode or another
pane mode is active. It types `/compact` without Enter, then reads the prompt box again
and presses Enter only if agy's slash menu is visible and the prompt line shows exactly
`> /compact`. A keystroke that changes the prompt box between typing and that re-read
can leave `/compact` in the person's prompt box: Meridian sends no Enter and does not
erase or retry. The re-read and Enter are not atomic. Meridian sends no Enter after
the deadline.

The sensor looks for the `/compact` step it just submitted and agy's following
`CHECKPOINT`. It confirms compaction from the transcript, not from the terminal
command's exit code. A person's `/compact` counts as a return and closes the idle
stretch without arming. A standalone checkpoint or Meridian's `/compact` ends the
prompts without arming or recording a return. For a checkpoint within a normal turn,
the turn still arms the idle schedule and its `compacted` flag ends the stretch's
prompts. The sidecar logs the compaction outcome in the launch's `debug.jsonl`.
