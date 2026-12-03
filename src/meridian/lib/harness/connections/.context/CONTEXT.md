# Harness connection contracts

Pi injected prompts use `streamingBehavior: "followUp"`, valid both busy and idle,
and wait for their matching RPC response. A rejected inject is reported to its sender
without terminating the spawn; initial-prompt rejection is fatal. One receive task runs
independently of event consumption so a completion nudge cannot block its own receipt.
A timeout after a write leaves delivery uncertain; do not replay it.

Codex's owned thread is the one returned by start, resume or fork. App-server helper
thread announcements are not ownership changes: treating one as the TUI's thread
would send to the wrong thread or disable the route. The connection records helpers
before its own ID is known and latches a TUI move only on evidence of another
non-helper thread. OpenCode similarly detects another parentless session, with V2
fork and inbox events providing additional evidence.

## OpenCode runtime requests

The SSE drain dispatches permission requests in background tasks: a reply POST can
stall, and waiting inline would stop event consumption. Pending requests are registered
before dispatch; unknown IDs fail rather than falling back to a session ID.
Meridian's reply path validates the decision and any selected native override
(`response` or `reply`) before posting. Invalid input raises and leaves the request
pending so the caller can correct it. Managed primaries answer in the native TUI;
the Meridian control socket has no permission-reply command.

V2 also surfaces each question form as a runtime request (`request/opened` with
`request_type: "user_input"`, closed on `form.replied` or `form.cancelled`), injected
straight onto the stream: the person answers forms in the TUI, so they skip the handler
and the journal. The stream is live-only, so a reply sent while it was closed never
arrives. After every reopen V2 lists the location's open permission requests and forms
(`/api/permission/request`, `/api/form`) and closes the pending ones no longer listed,
or all of them when the listing fails. A request left open for good would keep the
primary `waiting` and, for a permission, its liveness key would block stall detection.

A single startup deadline covers backend launch through session creation. Failed
startup cleanup retains the lifecycle gate until publication is settled, even after a
foreground timeout, so stop or another start cannot race a child between owners.

Injection uses the committed native session agent, model and variant, falling back to
the last native user message when fields are absent. Unsent TUI changes are invisible,
and reading then posting is not atomic against simultaneous TUI submission. Continue
preserves native choices. See [OpenCode delivery](../../.context/CONTEXT.md).

## agy stream-json

The init frame publishes its conversation ID through the launch's native identity
observer before the next event is read, so cancellation before a result keeps that ID.
Each stdin user message receives one result in order. The connection increments its
native task source before writing, and the shared hold observes each result. A mid-turn
message therefore keeps the process open after an earlier turn ends. POSTED proves only
the write, not model consumption. SIGINT ends the entire agy process, not just a turn.
Shutdown closes stdin, waits briefly, then terminates the owned process scope; native
background shell commands are not completion blockers.
