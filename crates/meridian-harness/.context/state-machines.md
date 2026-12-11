# The Claude machine's states

`src/claude/machine.rs`. Three parts move independently: the process with its turn, each
ask, and each intent. Every transition below is driven by a log record except where an
intent is named.

## The process and its turn

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Generating: command_lifecycle started
    Generating --> Waiting: can_use_tool
    Waiting --> Generating: tool_result or control_cancel_request
    Generating --> Compacting: system status compacting
    Compacting --> Generating: system status cleared
    Generating --> Idle: result
    Waiting --> Idle: result
    Generating --> Idle: holder truncated stdout (turn.ended error)
    Waiting --> Idle: holder truncated stdout (turn.ended error)
    Idle --> StdinClosed: holder closed stdin
    Generating --> StdinClosed: holder closed stdin
    StdinClosed --> Exited: exit record
    Idle --> Exited: exit record
    Generating --> Exited: exit record (turn.ended error)
    Waiting --> Exited: exit record (turn.ended error)
    Exited --> [*]
```

Generating, Waiting and Compacting are the `phase` of a running turn. A `started` for
another message while a turn runs joins that turn: `result` lists every message it
answered in `user_message_uuids`. The outcome is `interrupted` when `terminal_reason`
starts with `aborted` (an `interrupt` request or SIGINT), `error` for any other error
result, else `ok`. A closed stdin is shown from the turn states for brevity; the turn
itself carries on until `result`.

## An ask

```mermaid
stateDiagram-v2
    [*] --> Open: can_use_tool
    Open --> Answering: answer line logged
    Open --> Withdrawn: control_cancel_request
    Answering --> Answered: tool_result for its tool_use_id
    Answering --> Withdrawn: control_cancel_request (answer unknown)
    Open --> HarnessExited: exit record
    Answering --> HarnessExited: exit record (answer unknown)
    Answered --> [*]
    Withdrawn --> [*]
    HarnessExited --> [*]
```

An answer intent for an ask that is not open, or already has an answer, is not sent.
A logged answer to an already withdrawn ask is unknown: the log proves it was
sent but Claude no longer accepts it.

## An intent

Named as in `specs/intent.qnt`; `journaled` is the daemon's state, before the machine
sees the intent.

```mermaid
stateDiagram-v2
    [*] --> requested: intent, holder writable (write the line)
    [*] --> not_sent: intent, stdin closed or harness exited
    requested --> sent: its line in the log
    requested --> not_sent: Restarted, or exit record first
    sent --> accepted: queued for its uuid, control_response for its request_id, or its ask answered
    sent --> unknown: exit record, or its ask withdrawn
    accepted --> [*]
    not_sent --> [*]
    unknown --> [*]
```

`requested` is in memory only: after a restart an intent whose line is not in the log
is not sent, and is never written again. Asking for an intent again reports where it
stands and writes nothing.
