# Holder lifetime and writer fence

```mermaid
stateDiagram-v2
    [*] --> inherited: startHolder
    inherited --> isolated: makeSessionGroupAndSubreaper
    isolated --> listening: openSocket
    listening --> held: forkHeld
    held --> named: writeFirstLine
    named --> running: letHarnessExec
    running --> running: rebind lost socket / keep current writer
    running --> running: path obstructed / log and retry
    running --> closing: close frame or cache deadline / drain queued stdin
    closing --> exited: harnessExits
    running --> exited: harnessExits
    exited --> cleaned: drain output and attempt group cleanup
    cleaned --> recorded: append status and cleanup result
    cleaned --> [*]: holderDies / status unknown
    recorded --> synced: syncLog
    synced --> unlocked: releaseLock
    unlocked --> [*]: remove socket
    held --> [*]: holderDies / gate EOF
    named --> [*]: holderDies / gate EOF
    running --> [*]: holderDies / stdin EOF
    exited --> [*]: holderDies / status unknown
```

```mermaid
stateDiagram-v2
    [*] --> vacant
    vacant --> open: reconnect / reply with log end
    open --> partial: startFrame
    partial --> accepted: finishFrame
    accepted --> logged: appendInput
    logged --> open: queue stdin
    partial --> vacant: discardPartialAtEof
    open --> vacant: drainOldWriter / EOF
```

Short writes resume at the unwritten suffix. Transient errors delay the
append; permanent log errors terminate the holder. A separate stdin cursor advances through logged inputs;
it does not own the writer slot.
