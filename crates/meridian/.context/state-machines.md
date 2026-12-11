# Daemon, process and intent states

## Launch and recovery

```mermaid
stateDiagram-v2
    [*] --> replayJournals
    replayJournals --> serving: reconcile cancels and register open runs
    serving --> draining: executable identity changed
    draining --> [*]: writes settled or three-second deadline
```

```mermaid
stateDiagram-v2
    [*] --> journaledStart: journal process recipe
    journaledStart --> held: create and lock log / launch holder
    held --> held: BUSY or admission timeout / retry with capped backoff
    held --> admitted: writer answer / fenced replay
    held --> sweeping: holder died and lock free
    journaledStart --> sweeping: missing log in recovery
    admitted --> settling: writer lost
    warm --> settling: writer lost
    closing --> settling: writer lost
    settling --> admitted: writer answer / fenced replay
    settling --> sweeping: holder died and lock free
    settling --> dormant: read complete exit record
    admitted --> warm: result published and journaled
    admitted --> closing: cancel requested / stop
    warm --> closing: holder deadline or daemon eviction / close stdin
    admitted --> dormant: complete exit record
    closing --> dormant: complete exit record
    sweeping --> dormant: record cleanup and failed prompt
    held --> faulted: invalid log or admission
    admitted --> faulted: per-run I/O or replay failure
    faulted --> faulted: re-follow on restart / admit only to stop
    faulted --> sweeping: lock free / replay exit or verify cleanup
```

The client start lock serializes successors; the old daemon releases its own
lock only on exit. Unfinished writes take the crash recovery path. While
serving, a run awaiting admission and replay is independently recovering.
Requests presenting its token or observing its recovering state retry, including
wait and repeated create. Unrelated creates proceed. A writer loss after admission
settles without revoking accepted waits. Faults are visible even while cleanup is
pending.

Cancel is a durable requested outcome even in `held`. The daemon does not
advance to dormant because it sent a control frame; loss of the writer alone
proves neither an exit nor a missing input. Reconcile a durable cancel against
all open descendant processes, not just active prompts. Cancel writes an in-band
interrupt for an active turn and closes stdin. If it is still open after two
seconds (Python's default kill grace), the holder gets a stop with that same
two-second TERM-to-KILL grace. A faulted run uses the peer-verified holder
connection for shutdown, not prompt or answer frames. Its fault stays visible
even after exit has been reconciled.

## Intent and explicit wait

```mermaid
stateDiagram-v2
    [*] --> journaled: assign UUID and append
    journaled --> sent: input log commits
    journaled --> notSent: fenced log has no matching input
    journaled --> unknown: process ends with untrustworthy log
    sent --> accepted: Claude acknowledges
    sent --> unknown: harness ends without acknowledgement
    notSent --> [*]
    accepted --> [*]
    unknown --> [*]
```

Only a fresh journaled intent authorizes a frame. After restart `sent` stays
unsettled while its holder is live. A result is separate from acceptance:
an accepted prompt can still fail. A Claude tool answer is accepted on its
matching tool result, not on receipt by the holder.
An unwritten answer is final as `not_sent` for that intent, not for the ask.
Replay leaves the ask open. A new intent, including an automatic deny, can
answer it. A complete input logged after withdrawal is unknown, not not-sent.

```mermaid
stateDiagram-v2
    [*] --> waiting
    waiting --> waiting: selected run is settling
    waiting --> checkpoint: timeout / no consumption
    waiting --> deliverable: report paths verified and reply encoded
    waiting --> refused: unreadable report or oversized reply
    deliverable --> read: owner or non-parent
    deliverable --> consumed: owed parent / append receipt
    consumed --> replied
    read --> replied
    checkpoint --> replied
```
