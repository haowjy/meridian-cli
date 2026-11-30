# A v3 machine call

A call has no stored state. `call.py` owns the near side's fd handshake and attachments.
Callers build `MachineRequest`; attachments bind its wire fields as `WireRequest`.
The encoder and decoder live together. Attachments start SSH and supply its fds, then own the accepted bytes. `cli/machine_run.py` owns
acceptance and the child's lifetime. SSH is a new process per call. Before acceptance,
carried texts are validated. The receiver passes their JSON through an unnamed temporary
file descriptor, whose number it sets in the child's caller block, never trusting one
from the request. The Meridian child retains it across project re-entry; the launch gate
closes extra descriptors before a pty harness exec, and detached workers inherit none.

| State | Event | Next state / outcome |
|---|---|---|
| Connecting | Bad ready data, wrong identity, or no v3 support | `NotSent`; no request byte written |
| Connecting | No ready line | Discover again for a cached path; a discovered path fails as `NotSent` |
| Ready | Write the length-prefixed request | Request; track the first written byte |
| Request | Explicit refusal, even after a failed write | `NotSent`; nothing ran |
| Request | EOF, deadline, or bad/missing answer after a written byte | `Unanswered`; the command may have started |
| Answer | Accepted | Attached; warnings printed before the child's bytes |
| Attached | Child exits with n | Exited; `Answered(n)`, except child 255 becomes 254 |
| Attached | Child dies by signal N | Exited; `Answered(128+N)` |
| Attached | SSH exits 255 | Lost; `Unanswered`, output already streamed stays printed |
| Attached, buffered | Deadline or output cap | End our SSH; `Unanswered` (cap on a read is `too_large`) |

The ready line starts a fresh handshake deadline, bounded by a buffered call's total deadline.
Ctrl-C records whether a request byte was written; forwarded acting commands then warn
that they may have acted.

Buffered attachments have a stdout cap, capped stderr and a deadline. Streamed and terminal
attachments have neither a command deadline nor an output cap. The attachment binds the
request's stdin source: buffered accepts text or none, streamed adds pass-through, terminal
implies terminal stdin plus checked TERM and optional COLORTERM. A person's three terminal
fds with no session variables select terminal mode, unless a Stdin parameter is `-`.

Terminal SSH starts under the primary PTY launcher with separate stderr. The local terminal
goes raw with TCSANOW before the handshake, holding early keys until acceptance;
the configured interrupt character aborts before the answer (no bytes sent means nothing ran).
Other held keys are delivered only after acceptance;
window changes reach the PTY and SSH forwards them. The process handle restores it in reap
on every outcome. On M, raw mode precedes ready and TCSANOW restoration precedes the answer;
the child gets its own foreground process group while SIGTTOU is ignored. Only `stdin.source=pass` forwards the
near side's remaining stdin. `text` is already in the request; `none` supplies `/dev/null`.

On the far side, stdout hangup or SIGHUP is hangup in both modes; stdin EOF is not.
Darwin watches terminal EOF with kqueue; Linux watches POLLHUP/POLLERR. An EIO writing
the answer exits 129 without starting a child. The receiver ignores SIGINT, SIGQUIT and
SIGTSTP before restoring the terminal; the child resets them to default. As the terminal
job-control parent, the receiver resumes a stopped child group with SIGCONT, so Ctrl-Z
does nothing and later Ctrl-C still works. Hangup sends
SIGHUP followed by SIGCONT to the child's own process group, waits for the leader to exit without reaping it (or for the shutdown grace),
then sends SIGKILL to the group, all before reaping the child. Linux uses waitid with WNOWAIT;
Darwin observes the unreaped leader's zombie status because its Python lacks waitid. A silent network loss can remain unnoticed on M until its TCP
connection fails; an acting command's error names how to list, resume or cancel the session. A read reports
only the incomplete answer, regardless of attachment. Recovery hints use a typed session ID or
a streamed launcher `Spawn id:` line when available; the stream retains only a bounded
status tail, never the transcript. Terminal failures start on a fresh line after restoration.

`effect=none` turns an unanswered call into `unreachable`; other commands report
`maybe_delivered`. A refusal never becomes an uncertain delivery. Request v2 has its own
compatibility receiver until 0.31.0 and does not enter this machine.
