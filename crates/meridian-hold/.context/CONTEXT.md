# Run log and local writer

Launch `meridian-hold LOG_FD SOCKET -- PROGRAM [ARG...]`. The launcher supplies
the working directory, environment, normal stdio descriptors and the path
in an owner-checked 0700 socket directory. It chooses one new log and socket per harness process; never
relaunch against a completed run. Do not unlink an existing socket to claim it.

**Ownership.** Only the daemon holding the daemon lock creates run logs. It uses
exclusive creation (0600), opens read/write, takes the exclusive flock, then
makes that fd (>=3) inheritable **only in the holder child**. A daemon crash
between creation and flock leaves an empty, unlocked, never-launched run. Keep
the launcher's copy until an admission reply, or until observing the holder
child exit; close, do not unlock the shared open file description. On a timeout,
a connection alone is not an answer. See the launcher in `tests/kill.rs`.

**Start fence.** Isolate the holder with setsid; on Linux enable subreaping.
Mark the inherited log close-on-exec and append-only on writes. Bind, fork,
place the held child in its own process group, append the identities, and only
then release one byte down a pipe. Direct fork keeps the process single-threaded
and avoids Command::spawn's exec handshake. The child closes both the log and
its copy of the release writer *before* reading the gate: a dead parent yields
EOF, never permission to exec. All harness stdio is piped. Exec failure is
exit 127. No socket admission occurs before release. If the socket path is
removed, the holder recreates and verifies the directory and rebinds without
losing the current writer. A replaced socket inode is removed only if a
nonblocking connection probe is refused. A foreign inode or a failed rebind
is logged; the holder retains its listener and writer and retries the path
check instead of abandoning the harness.

## Reading from a byte offset

Read the regular file, not the socket. Readers use independent file handles,
take no lock and need no registration or replay buffers in the holder. A slow
reader therefore exerts no backpressure. Only complete records count:

```text
<seq> SP <kind> SP <original length> TAB <bytes> TAB ! LF
```

Numbers are unsigned ASCII decimal. Sequence starts at 1; payload length is
in **bytes**, excluding the terminating LF. Split at the **first** TAB, consume
the stored byte count, then verify the three-byte trailer: TABs, CR, NUL and
non-UTF-8 are valid data. `out` and `err` store min(length, 1 MiB); other
kinds store the full length. Only LF-terminated output lines are records.
A reader at a partial tail keeps its previous offset and waits. If the
launcher supplied a torn fragment before start, the holder appends `?\n` to
invalidate it: merely adding LF could complete a record that never committed.

| Kind | Bytes |
|---|---|
| start | `holder_pid holder_birth harness_pid harness_birth pgid`; space-separated ASCII. Holder PID also names its session and its own group; pgid names the separate harness group (on Windows, `harness_pid`). Linux birth is `boot_uuid:start_ticks`; Darwin is `seconds:zero-padded_microseconds`; Windows is `ft:<u64>` (64-bit `FILETIME` from `GetProcessTimes`). |
| in | Accepted stdin payload without LF; no truncation. Acceptance does **not** prove delivery. |
| out, err | Harness stdout or stderr. Cross-stream order is handling order, not a reconstructed emission time. |
| close, stop | Empty. |
| signal | Requested signal number in ASCII decimal. |
| exit | `code N group RESULT` or `signal N group RESULT`; last record. RESULT is `clean` only for a verified empty group, otherwise `left`. |

Appends reach the kernel before acting; short writes resume at the unwritten
suffix. No per-line fsync or machine power-loss guarantee. ENOSPC stalls all
appends and eventually the harness's output pipes. Only ENOSPC, EINTR and
EAGAIN are retried; any other log write or sync error ends the holder with a
stderr diagnostic. Exit is synced before the
holder closes the log.

## Writing

Connect a Unix stream. Read one ASCII line: `BUSY\n` (disconnect; retry) or
`OK VERSION SEQ END HOLDER_PID HOLDER_BIRTH HARNESS_PID HARNESS_BIRTH PGID\n`.
VERSION is 2 for holders that accept a cache deadline. Version 1 has the same
greeting fields and run log, but does not accept that frame. END is the byte just past the last committed record, SEQ its sequence. After
admission, read through END to classify old inputs. Reading on socket EOF or
on connection *before* admission is too early.

Requests are a 4-byte big-endian body size (1..16 MiB inclusive), followed by
that many bytes. First byte is the opcode:

| Opcode | Remaining bytes | Effect |
|---|---|---|
| I | Any bytes except LF | Append in; write the payload plus LF to stdin in FIFO order. |
| C | None | Refuse further inputs and close stdin after queued lines. |
| D (v2) | Eight-byte big-endian Unix timestamp in milliseconds (u64) | Schedule the same close at the prompt cache deadline. An earlier deadline wins; writer EOF or reconnect does not reset the timer. |
| S | One nonzero unsigned byte | Signal the harness group immediately. |
| T | Four-byte big-endian grace in milliseconds (u32) | TERM the group, escalate to KILL after the grace if the leader is still running. Disconnect does not cancel or extend the deadline. |

No per-request success reply. Bad length gets `ERR length\n` and disconnect
(the next frame boundary is unknown). Unsupported opcodes, bad payloads or
input after close get `ERR request\n`; a failed signal gets `ERR signal\n`.
A failed stop escalation reports the error to stderr and to the requesting
writer if still connected. Neither refusal discards the later exit status.
Keep parsing after a refused frame of known length. All replies are
nonblocking: if the entire short reply cannot be sent, disconnect. Add new
opcodes/kinds, never reinterpret an existing one; an incompatible exchange
requires a new protocol version. A daemon must handle the advertised version,
not infer it from its own build. It must keep speaking v1 for as long as a
v1 holder can be alive, and must not sweep a live holder whose greeting it
does not parse. The daemon sends D before publishing a successful result,
so a holder can retire a reported idle harness even if no daemon returns.
An old v1 holder still needs the daemon to enforce the deadline. D does not
time-limit a turn that has not produced a successful result.

**Handoff fence.** Receive one frame at a time; log it before reading another.
On EOF only the partial frame is discarded. No worker can append an old
input after a new writer's admission reply. The same log doubles as the
stdin queue: a byte cursor delivers accepted lines, in order, independently
of admission or output drains. It keeps no per-line heap queue. A harness
that ignores stdin cannot hold the writer slot hostage; immediate signals
can still terminate it. After a broken pipe there is no retroactive failure
reply to a different writer. Harness acknowledgement belongs in its output.

**Exit fence.** Observe the leader's exit without reaping it. Drain the bytes
already queued on each output pipe; do not wait for a descendant to close its
copy. For exit cleanup, TERM the group, allow a fixed 200 ms grace, then KILL.
Reap the reserved leader, then probe for an empty
group before recording exit.
A numeric group ID is never signalled after reaping its leader. On Linux,
reap exited adoptees without signalling or waiting for workers outside the group; no other thread reaps and releases their PIDs. macOS has no equivalent
for detached descendants. A killed holder closes stdin, but a running harness
need not exit on EOF; its logged identity is the launcher's recovery target.
If the holder dies before logging exit, status cannot be recovered.

## Proofs

`cargo test -p meridian-hold --locked` uses a shell harness, not a model API.

| Invariant | Test |
|---|---|
| Torn frame is never delivered; reconnect sees complete old inputs despite stalled stdin; delivery remains ordered | killed_writer_fences_complete_and_partial_frames |
| Only one writer; unknown requests refused; stop escalates | concurrent_writer_refused |
| Lock does not leak across exec; recorded group is the harness group; loss of holder gives stdin EOF | killed_holder_releases_lock_and_stdin |
| Neither torn identity nor complete identity before release can run user code after holder death | killed_during_start_never_execs |
| Exit is final even with no client; a surviving group member cannot keep the output pipe open forever | exit_without_writer |
| Stalled reader cannot block output; long records keep a bounded prefix | stalled_reader_cannot_block_output |
| Short write followed by ENOSPC propagates backpressure; recovery loses/duplicates no lines and a stalled exit append retains the lock | full_disk_retries_short_append |
| Permanent append failure releases the lock and stdin with a diagnostic | fatal_append_releases_lock_and_stdin |
| Refused TERM or KILL and stop racing a zombie leader preserve exit status | stop_signal_failure_does_not_lose_status, stop_racing_exit_preserves_status |
| A surviving group member prevents cleanup certification | failed_group_cleanup_is_recorded |
| A Linux worker that starts its own session survives | adopted_detached_worker_survives |

## Windows

Launch `meridian-hold LOG_PATH PIPE_NAME -- PROGRAM [ARG...]`.

**Ownership (two-byte `LockFileEx` handoff).** Windows does not share Unix `flock` across inherited handles cleanly, so ownership uses two non-blocking exclusive 1-byte `LockFileEx` (`LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY`) locks at fixed high offsets past any log data:
- Byte A (`u64::MAX - 2`, `0xFFFF_FFFF_FFFF_FFFD`): held by the launcher.
- Byte B (`u64::MAX - 1`, `0xFFFF_FFFF_FFFF_FFFE`): held by `meridian-hold`.

The launcher creates/opens `LOG_PATH` with `FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE`, locks byte A, and starts `meridian-hold`. `meridian-hold` opens `LOG_PATH` with the same share mode (non-inheritable), locks byte B, then probes byte A: if byte A is already free, the launcher died before handoff and `meridian-hold` aborts without starting the harness. After receiving its first `OK 2 ...` admission reply (or observing holder exit), the launcher drops byte A. Any client checks liveness by probing both byte A and byte B non-blocking: `ERROR_LOCK_VIOLATION` on either means the launcher or holder is alive.

**Start fence and Job Object.** `meridian-hold` binds the named pipe (`PIPE_NAME`, `PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED`, `FILE_FLAG_FIRST_PIPE_INSTANCE` on the initial instance, `PIPE_REJECT_REMOTE_CLIENTS`, unlimited instances so a concurrent writer receives `BUSY\n` and is disconnected while the active writer remains connected). It creates a Job Object without breakaway so descendants cannot escape cleanup, creates overlapped internal stdio pipes whose child ends are restricted via `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` (the log handle is never inherited), spawns the harness with `CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP`, assigns it to the Job Object, records `start` (with `ft:<u64>` birth times), and only then calls `ResumeThread`.

**Signals and exit fence.** Protocol v2 framing (`I`, `C`, `D`, `S`, `T`), log format, and handoff fence match Unix. `S 9` calls `TerminateJobObject`; `S 2`/`S 15` attempt `GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, harness_pid)`; `T` appends `stop`, attempts graceful stop, and escalates to `TerminateJobObject` after the grace period. When the harness process exits (`GetExitCodeProcess`), the holder cancels pending output reads (harvesting completed bytes), drains already-buffered bytes via `PeekNamedPipe`, calls `TerminateJobObject` and polls `JobObjectBasicAccountingInformation.ActiveProcesses == 0` up to 200 ms (`clean` vs `left`), appends `exit` (`code N group RESULT`), flushes (`FlushFileBuffers`), and releases byte B.

Windows proofs live in `tests/windows.rs` (`cargo test --locked -p meridian-hold` on Windows): `start_fence_and_io_frames`, `concurrent_writer_refused_and_stop_escalates`, `launcher_dead_before_handoff_aborts`, `lock_handoff_and_alive_check`, `job_object_cleans_up_descendants`, `cache_deadline_closes_stdin`, `close_frame_drains_queued_inputs`.
