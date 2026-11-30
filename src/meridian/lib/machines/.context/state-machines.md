# A v3 machine call

A call has no stored state. `call.py` owns the near side's fd handshake and attachments.
Callers build `MachineRequest`; its encoder and decoder live together. Attachments
start SSH and supply its fds, then own the accepted bytes. `cli/machine_run.py` owns
acceptance and the child's lifetime. SSH is a new process per call. Before acceptance,
carried texts are validated. The receiver passes their JSON through an unnamed temporary
file descriptor, whose number it sets in the child's caller block, never trusting one
from the request. The Meridian child retains it across project re-entry; the launch gate
closes extra descriptors before a pty harness exec, and detached workers inherit none.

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

Buffered attachments have a stdout cap, capped stderr and a deadline. Streamed attachments
have neither a command deadline nor an output cap. Only `stdin.source=pass` forwards the
near side's remaining stdin. `text` is already in the request; `none` supplies `/dev/null`.

On the far side, stream stdout `POLLHUP`/`POLLERR` is hangup; stdin EOF is not. Hangup sends
SIGHUP to the child's own process group, waits up to the shutdown grace while the group
exists, then sends SIGKILL, all before reaping the child. A silent network loss can remain unnoticed on M until its TCP
connection fails; the streamed-call error names how to list, resume or cancel the session.
A buffered call instead reports the incomplete answer.

`effect=none` turns an unanswered call into `unreachable`; other commands report
`maybe_delivered`. A refusal never becomes an uncertain delivery. Request v2 has its own
compatibility receiver until 0.31.0 and does not enter this machine.
