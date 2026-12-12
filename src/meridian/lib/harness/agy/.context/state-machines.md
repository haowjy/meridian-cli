# State machine: an agy watcher

One sandboxed background command for one agy process and conversation. The `Stop`
hook writes the loop to a content-hashed Perl script under `watch/` (atomically, only
when missing, pruning older hashes) and asks the model to run it with system Perl,
because the sandbox hides Meridian and the plugin files. The command holds that
conversation's watch lock until it exits.
Only agy wakes the model, in response to the exit of a command the model started.
The watcher uses `IsDaemon true`: a non-daemon watcher makes agy 1.5.19+ resume
every 30 minutes, so each extra turn resets the cache-warning clock.

For `meridian agy`, the parent holds the row's launch lock but not the watcher. The project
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
  a wake, unless the conversation is quiet after idle prompts ended. Esc can leave the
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
The address is `current_mux_terminal` (`lib/platform/mux.py`): the tmux pane and socket, else
the herdr terminal. In tmux inside herdr the pane is the target, not the outer terminal. The
file keeps its `tmux_pane`, `tmux_socket` and `herdr_terminal` keys, so a hook from a newer
build can register with a sensor still running the older one. Without a `terminal` field, the sensor can still send a reminder but cannot
offer `compact-now`.

The sensor reads the newest `PLANNER_RESPONSE` before the reminder and adds its
`input_tokens` and `cache_read_tokens`. It does not offer `compact-now` below
`compact_min_tokens`, when usage is missing, or after a checkpoint with no new response, and
records the reason in the launch's `debug.jsonl` (`idle.compaction`).
It also requires the address to resolve to the registered agy process: the process birth matches, it is at or below the terminal's reported process,
its TTY matches, and its job is in the foreground. A launcher can be above agy even when
agy owns the screen (`meridian agy` keeps a parent). Before typing, the sensor checks
ownership again and requires the conversation's presence lock and an unchanged transcript
since the reminder's reply. It leaves tmux copy mode; in herdr, `hc read` already reads
the live screen regardless of a viewer's scroll position. Ctrl-End leaves agy's own
scrollback and moves to the bottom of its input box. The sensor captures the visible
rows in the lowest box bounded by horizontal rules, regardless of what appears
below it. It reads again before editing and skips compaction if a scroll indicator
shows any hidden lines. With the conversation idle and the draft stable, it types
a period and checks that the only change was the added character, either appended
to the last visible row or wrapped onto a new one. A space would be invisible
because the terminal capture trims trailing blanks. If the box shows only the
period, the original draft was empty: a mode or command hint was replaced.
If the check fails, the sensor leaves the period where it landed and does not clear
the box.

Ctrl-U clears to the start of the current logical line; repeating End and Ctrl-U
clears the lines and breaks, including the period. Clearing stops as soon as a press
stops making progress. The sensor types `/compact` without Enter, then checks the
exact box text and the active slash suggestion below it. The statusline can replace
the menu's Escape hint, so the check uses the navigation hint instead.
These reads and keystrokes aren't atomic.
herdr holds viewer keys during a batch, but can delay the batch until the viewer
stops typing and still runs it if its client disconnects. A batch of Ctrl-U,
`/compact` and Enter can therefore submit part of a new multi-line draft without
a chance to recheck.

Recovery starts as soon as the sensor proves the period landed. Before Enter it
uses agy's Undo to reverse the observed clears, whether they were partial or complete.
From an unsubmitted `/compact`, the first Undo goes straight to the last nonempty
step of the clear: typing the slash command creates no Undo entry.
Once Undo reaches the draft with the period, the sensor deletes only that last
character. It won't replace new text or type into another conversation.

Entering `/compact` discards agy's Undo history. If the box is empty after the
attempt to press Enter, the sensor puts back the rows captured before the period.
A capture can't tell wrapped rows from deliberate line breaks; recovery retypes
both as line breaks. herdr's named keys can't retain every character and are paced,
so the timeout grows with the batch. tmux pastes so a leading `?` doesn't open agy's
shortcuts.

The sensor looks for the `/compact` step it just submitted and agy's following
`CHECKPOINT`. It confirms compaction from the transcript, not from the terminal
command's exit code. If agy still shows that it's compacting or the pane can't be read,
the sensor keeps waiting, but stops after at most three minutes. A person's `/compact`
counts as a return and closes the idle stretch without arming. The sensor consumes
Meridian's own `/compact` without reporting a turn end: the sidecar would otherwise
cancel the attempt before its outcome arrives. That outcome ends the prompts and is
logged in the launch's `debug.jsonl`. An automatic checkpoint in an ordinary turn
doesn't change its idle accounting, whether the user typed or a wake started the turn.
A checkpoint seen outside a turn does not by itself arm or end a stretch.

## Ending idle prompts

The watcher exits to deliver each idle prompt. Both the state reminder and the
keepwarm ping ask the model to restart it in that turn. If the model doesn't,
`Stop` can still ask for another before the sidecar sees the turn end. The injection journal
(`proc_dir/injections/<conversation>.jsonl`) identifies a delivered prompt and its nonce even
when that turn has no text reply. The sidecar
ends the prompts after the final delivery
or another ending, such as a warning that sent neither a ping nor a reminder. `Stop`
doesn't make that decision: the turn can still leave prompts owed.

Before queuing the last notice, the sensor checks that the conversation is still in
the terminal and matches the open stretch's last user turn. For an idle compaction it
checks for typed input after Meridian's `/compact`, which isn't a user return.
Before changing the inbox stamp it writes the transcript offset to
`quiet/<conversation>` in the private PID/birth directory. The notice goes through
the watcher, which exits, so `Stop` sees the marker and doesn't rearm it. The notice
asks the model to relay what happened and gives it the usual watcher command in
case it needs to hear about work sooner. If compaction failed it includes the reason;
it also says if a draft was put back after failure.

If a native task wakes agy first, the hook leaves the notice queued until the watcher
exits. The notice has no cache deadline and isn't retried. The hook doesn't inject it
into a different process or after a typed prompt.

While quiet, inbox messages and finished spawns no longer wake agy. The hook
checks only the transcript past the recorded offset; an explicit user step clears
the quiet marker before the typed turn's `Stop`. The sensor clears the mark when the TUI drops
the conversation's presence lock (including on `/clear`); a fresh registration clears
its own mark, and a different PID/birth never inherits one.
