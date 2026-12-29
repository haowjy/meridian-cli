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

## Ending an OpenCode 2 server

Checked on OpenCode 2.6.7. OpenCode marks a session in its database
(`session_v2.time_suspended`) while it executes. Only an execution that succeeds, fails or
is interrupted clears the mark; one that ends with its server keeps it, also on SIGTERM.
OpenCode's background service (`opencode serve --service`), which a bare `opencode` and
most other `opencode` commands start, runs every marked session on when it starts,
whichever server it belonged to. Each subagent session has its own mark.

So V2 teardown (`_bring_to_rest`) cancels the jobs, interrupts every active session and
looks again until nothing runs, before it ends the server. An interrupt is answered before
the execution ends, which is why `send_cancel` alone is not enough. An unlisted session has
no mark left. Never add a path that signals a live V2 server without this.

The service has none of the launch's environment, so no `OPENCODE_CONFIG_CONTENT`. A
session on Meridian's reserved agent therefore fails there with `Agent not found` and does
nothing. What did run on, without Meridian's permissions, is a session on an agent the
service knows: a native subagent (denied unless the project installs agents natively into
OpenCode), or a primary whose user switched agents in the TUI.

Limits, with no fix from outside OpenCode:

- A server that gets no chance to stop its work keeps the marks: the runner or server is
  killed, the machine goes down, or the server hangs for the 5 seconds teardown allows (a
  cancelled spawn allows about 1 second). An interrupt from a later server does nothing.
  Only a further turn in that session clears its mark.
- A service that starts while a turn of ours runs takes that turn up as well.

`opencode service set disabled true` prevents both, but for all of the person's OpenCode,
so Meridian never sets it. Any `opencode` command Meridian or Mars runs must not start the
service: pass `--standalone` (`--version` starts nothing).

To check after an OpenCode update: in a scratch `HOME` with no network (the service has a
fixed default port), with a local scripted model and native agents on, cancel a spawn whose
subagent is in a shell command, then run `opencode serve --service`. The model must get no
request. Kill the runner instead of cancelling as the control: it gets two.

## agy stream-json

The init frame publishes its conversation ID through the launch's native identity
observer before the next event is read, so cancellation before a result keeps that ID.
Each stdin user message receives one result in order. The connection increments its
native task source before writing, and the shared hold observes each result. A mid-turn
message therefore keeps the process open after an earlier turn ends. POSTED proves only
the write, not model consumption. SIGINT ends the entire agy process, not just a turn.
Shutdown closes stdin, waits briefly, then terminates the owned process scope; native
background shell commands are not completion blockers.
