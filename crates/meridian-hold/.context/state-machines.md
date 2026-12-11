# Holder lifetime and writer fence

```mermaid
stateDiagram-v2
    [*] --> inherited: startHolder
    inherited --> isolated: makeSessionGroupAndSubreaper
    isolated --> listening: openSocket
    listening --> held: forkHeld
    held --> named: writeFirstLine
    named --> running: letHarnessExec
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

A short or failed append stays in the same append action until the complete
trailer is written. A separate stdin cursor advances through logged inputs;
it does not own the writer slot.
