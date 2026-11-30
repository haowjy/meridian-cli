# A v3 machine call

A call has no stored state. `call.py` owns the near side's fd handshake and attachments.
Callers build `MachineRequest`; attachments bind its wire fields as `ReceivedRequest`.
The encoder and decoder live together. Attachments start SSH and supply its fds, then own the accepted bytes. `cli/machine_run.py` owns
acceptance and the child's lifetime. SSH is a new process per call.

| State | Event | Next state / outcome |
|---|---|---|
| Connecting | No ready line, bad ready data, wrong identity, or no v3 support | `NotSent`; no request byte written |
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
goes raw with TCSANOW before the handshake, leaving early keys queued until acceptance;
window changes reach the PTY and SSH forwards them. The process handle restores it in reap
on every outcome. On M, raw mode precedes ready and TCSANOW restoration precedes the answer;
the child gets its own foreground process group while SIGTTOU is ignored. Only `stdin.source=pass` forwards the
near side's remaining stdin. `text` is already in the request; `none` supplies `/dev/null`.

On the far side, stream stdout `POLLHUP`/`POLLERR` or terminal SIGHUP is hangup; stdin EOF is not. Hangup sends
SIGHUP to the child's own process group, waits for the leader to exit without reaping it (or for the shutdown grace),
then sends SIGKILL to the group, all before reaping the child. Linux uses waitid with WNOWAIT;
Darwin observes the unreaped leader's zombie status because its Python lacks waitid. A silent network loss can remain unnoticed on M until its TCP
connection fails; an acting command's error names how to list, resume or cancel the session. A read reports
only the incomplete answer, regardless of attachment.

`effect=none` turns an unanswered call into `unreachable`; other commands report
`maybe_delivered`. A refusal never becomes an uncertain delivery. Request v2 has its own
compatibility receiver until 0.31.0 and does not enter this machine.
