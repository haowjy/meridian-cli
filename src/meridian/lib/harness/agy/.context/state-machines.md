# State machine: an agy watcher

One sandboxed background command for one agy process and conversation. The `Stop`
hook writes the loop to a content-hashed Perl script under `watch/` (atomically, only
when missing, pruning older hashes) and asks the model to run it with system Perl,
because the sandbox hides Meridian and the plugin files. The command holds that
conversation's watch lock until it exits.

It wakes the model in one of two ways, tried in this order:

1. `agentapi send-message <conversation> <notice>`, agy's own command for messaging a running
   conversation. The turn starts and the watcher keeps running, so no model call goes to
   restarting it. agy puts its server's address and token in the environment of the commands
   the model runs, and nowhere else: hooks and MCP servers don't get them. That is why the
   watcher sends the notice itself. Never read, store or pass on that token.
2. Exiting, which agy answers with a turn. The last line gives the command to start it again
   in that turn's first response, which costs no extra call when the model does.

agy's terminal sandbox blocks its server, so sandboxed sessions always use the second way. So
does any send that fails, hangs, or is accepted without a turn starting within 10 seconds: the
watcher takes the busy mark or a cleared stamp as proof of a turn, never the exit status.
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
  wake --> watching: send-message started a turn
  wake --> [*]: no turn started, print notice and release lock
  orphaned --> [*]: release lock without notice
```

- `guard.sh` marks the conversation busy before each model call. `Stop` clears it when
  the turn ends and asks for a watcher if no command holds the lock. `executionNum` above 0
  marks the `Stop` of a continuation, which is not asked again.
- Esc leaves the busy mark behind: agy runs no `Stop` for a cancelled turn, and an Esc during
  the `Stop` hook kills it. `turn_running` (`agy/idle.py`) removes a mark that is left over, and
  `send-message` then wakes the session. It asks agy's conversation database how the last turn
  ended (`agy/turn_end.py`) and stores nothing itself, so a restarted sensor decides the same.
  The last turn is over and one of its steps ended after the mark: the mark is that turn's. The
  mark is newer than all its steps: either a woken turn is starting, whose first step agy stores
  only after the `PreInvocation` hook, or Esc came before the turn's next step. The mark then
  stays until that hook's 10 s are up, so after such an Esc a message can wait about 12 s.
- In the sandbox the watcher exits instead of waking the session, which agy ignores after Esc
  until the person types; it then shows the model the watcher's last line, so the model restarts
  it in that turn.
- When the last turn was cancelled, the hook opens a woken turn that carries a message or a child
  result with a note that the user stopped the work before it, because a woken model otherwise
  took that work up again. A turn the person typed gets no note: agy stores its prompt before
  the hook runs, so the cancelled turn is no longer the last. The exception is a prompt typed
  while agy holds back the exit of a background command after Esc: agy stores that prompt only
  after the hook. The hook therefore also requires a running watcher, which in the sandbox has
  exited by then.
  A typed `/compact` is a turn too, but asks the model for nothing: the turn before it decides
  whether the user stopped the work, and agy no longer holds exits back, so the watcher test is
  skipped. Its hook injects waiting messages, which the compaction then drops (its summary may
  quote them, but no model call follows), so `Stop` puts those back in the queue
  (`turn_queue.confirm`). `Stop` doesn't ask for a watcher after one: the ask would start a turn.
  The note is a `userMessage` step: Claude took the same text for tool output as a system message
  after a tool result. Idle prompts are skipped, since Gemini ignored that note beside a reminder.
- The sandboxed command polls empty stamps, never the inbox or the child results.
  The inbox owns its stamp. The MCP server polls for finished owed children of its
  held row only while the watcher runs and the conversation is idle. It writes an
  empty, per-process child-result stamp for a new batch; the ordinary inbox is
  unchanged. The stamp contains no child ID or report and grants no access.
- `PreInvocation` checks the child-result stamp outside the sandbox. It re-reads owed
  rows for its own conversation and delivers only finished results. It shares
  `spawn collect`'s byte budget and acknowledgement record, includes reports for
  current launches as well as past ones, and splits reports into steps under the
  40 KiB cap (`agy` truncates at 48 KiB) with the `spawn ack` instruction in its own step. If a wait took the results
  after the stamp, the hook no longer delivers them. A stale stamp can still wake
  the session in the time between the wait and the next poll. If the hook cannot read
  or record the delivery, it leaves the stamp for the next model call. The watcher
  ignores a stamp unchanged since its last wake, or, when it starts mid-turn, one a hook
  already had a chance to deliver.
- The hook removes the stamp after offering the batch or finding nothing to deliver.
  The server remembers the signaled launch keys for that hold so the watcher
  does not wake again for the same unacknowledged results. The stamp is not consumption:
  results remain owed until acknowledged or read by an observing command. On restart
  the server can offer unacknowledged results again.

## State reminder compaction

At registration the hook writes `terminal` in the process's `requests/<conversation>.json`.
The address is `current_mux_terminal` (`lib/platform/mux.py`): the tmux pane and socket, else
the herdr terminal. In tmux inside herdr the pane is the target, not the outer terminal. The
file keeps its `tmux_pane`, `tmux_socket` and `herdr_terminal` keys, so a hook from a newer
build can register with a sensor still running the older one. Without a `terminal` field, the sensor can still send a reminder but cannot
offer `compact-now`.

The sensor reads the newest `PLANNER_RESPONSE` that counted any before each prompt and adds its
`input_tokens` and `cache_read_tokens`. Under `min_warm_tokens` core skips the prompt and it stays
owed. The reminder does not offer `compact-now` below
`compact_min_tokens`, when no response has usage, or after a checkpoint with no new response, and
records the reason in the launch's `debug.jsonl` (`idle.compaction`).
It also requires the address to resolve to the registered agy process: the process birth matches, it is at or below the terminal's reported process,
its TTY matches, and its job is in the foreground. A launcher can be above agy even when
agy owns the screen (`meridian agy` keeps a parent). Before typing, the sensor checks
ownership again and requires the conversation's presence lock and an unchanged transcript
since the reminder's reply. It leaves tmux copy mode; in herdr, `hc read` already reads
the live screen regardless of a viewer's scroll position. `clear_box()` sends Ctrl-End
(leaving agy's own scrollback and moving to the bottom of the input box), reads the lowest
box bounded by horizontal rules, and if it is non-empty repeats End and Ctrl-U in a bounded
loop until the box is empty (raising `TerminalUnavailable` if it stops making progress).
An empty box can show the permission-mode placeholder (`Auto mode: …`, the default, or
`Plan mode: …`, cut to `...` when narrow); a single-line `<Name> mode: ` box reads as empty,
since Ctrl-U can't remove it. Any draft in the box is cleared and not restored. A skip after
`/compact` was typed leaves it in the box.

The sensor then rechecks idle and cache warmth, types `/compact` without Enter, verifies
the terminal again, and checks the exact box text and the active slash suggestion below it
(`require_compact_box`). The statusline can replace the menu's Escape hint, so the check
uses the navigation hint instead. It never presses Enter unless `require_compact_box`
confirms `/compact` is in the box.

The sensor looks for the `/compact` step it just submitted and agy's following
`CHECKPOINT`. It confirms compaction from the transcript, not from the terminal
command's exit code. If agy still shows that it's compacting or the pane can't be read,
the sensor keeps waiting, but stops after at most three minutes. A person's `/compact`
counts as a return and closes the idle stretch without arming. The sensor consumes
Meridian's own `/compact` without reporting a turn end: the sidecar would otherwise
cancel the attempt before its outcome arrives. That outcome ends the prompts silently and is
logged in the launch's `debug.jsonl`. An automatic checkpoint in an ordinary turn
doesn't change its idle accounting, whether the user typed or a wake started the turn.
A checkpoint seen outside a turn does not by itself arm or end a stretch.

## Ending idle prompts

The watcher wakes the session for each idle prompt as for a message; if it had to exit, `Stop`
can ask for another before the sidecar sees the turn end. The injection journal
(`proc_dir/injections/<conversation>.jsonl`) identifies a delivered prompt and its nonce even
when that turn has no text reply. When idle prompts end (after `compact-now`, `stop-waiting`,
the final ping, a cold deadline, or auto-compaction), the sidecar simply stops scheduling
further prompts: no end notice is queued, no extra wake turn runs, and the daemon watcher
stays up so messages and finished spawns can still wake the session.
