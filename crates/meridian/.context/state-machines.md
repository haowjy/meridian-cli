# Daemon, process and intent states

## Launch and recovery

```mermaid
stateDiagram-v2
    [*] --> replayJournals
    replayJournals --> reconcileOpenLogs
    reconcileOpenLogs --> reconcileOpenLogs: BUSY / wait for handoff
    reconcileOpenLogs --> serving: every open log settled or admitted
    serving --> draining: executable identity changed
    draining --> [*]: sends settled
```

```mermaid
stateDiagram-v2
    [*] --> journaledStart: journal process recipe
    journaledStart --> held: create and lock log / launch holder
    held --> admitted: writer answer / replay
    held --> sweeping: holder died and lock free
    journaledStart --> sweeping: missing log in recovery
    admitted --> held: writer lost
    admitted --> warm: result published and journaled
    admitted --> closing: cancel requested / stop
    warm --> closing: deadline or capacity / close stdin
    admitted --> dormant: complete exit record
    closing --> dormant: complete exit record
    sweeping --> dormant: record cleanup and failed prompt
```

Cancel is a durable requested outcome even in `held`. The daemon does not
advance to dormant because it sent a control frame; loss of the writer alone
proves neither an exit nor a missing input.

## Intent and explicit wait

```mermaid
stateDiagram-v2
    [*] --> journaled: assign UUID and append
    journaled --> sent: input log commits
    journaled --> notSent: fenced log has no matching input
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
Replay leaves the ask open. Only a new caller request authorizes another answer.

```mermaid
stateDiagram-v2
    [*] --> waiting
    waiting --> checkpoint: timeout / keep pending
    waiting --> read: owner or non-parent
    waiting --> consumed: owed parent / append receipt
    consumed --> replied
    read --> replied
    checkpoint --> replied
```
