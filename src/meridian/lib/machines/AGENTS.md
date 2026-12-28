# Machines

Calls to other machines over plain SSH.

- `call.call_machine` is the only way to call: `NotSent` means no request bytes or an
  explicit refusal; `Unanswered` means a request may have run. The fd handshake owns
  ready → request → answer; attachments own bytes after acceptance. Forwarded commands
  stream, or attach a terminal when a person types at three terminal fds without session
  variables; `Stdin` `-` rules out a terminal. Internally issued reads and session
  messages buffer with a cap and deadline; a forwarded session message needs its
  answer here to save unsent text on the sending machine. The attachment alone
  binds stdin and terminal values. See
  [.context/state-machines.md](.context/state-machines.md).
- An `ssh` that exits 255 before the ready line gets its kind and text from
  `ssh.not_connected`, for the call and for discovery. It is the one place that reports a
  caller inside its session's sandbox as `sandboxed`; don't name the kind elsewhere.
- Nothing the user typed goes on the remote command line: it is always the cached absolute
  path, `machine`, `run`, matching `SAFE_PATH_RE`. The request and the discovery script go on
  stdin. A user-typed target goes to `ssh` only after `ssh_target_problem`, behind `--`.
- SSH uses the existing `LaunchGate` guardian, so even SIGKILL of the near-side caller
  ends its own SSH. Normal reaping disarms the guardian. Meridian stops only processes
  it started, through their handles. In stream mode,
  `machine run` watches stdout `POLLHUP`/`POLLERR`, never stdin EOF. On hangup it sends
  SIGHUP then SIGCONT to the child's group, waits `HANGUP_GRACE_SECONDS`, then SIGKILL while the child
  is unreaped. Both modes watch stdout for hangup; terminal mode also receives SIGHUP.
  Darwin terminal EOF uses kqueue. Resume a stopped terminal child group with SIGCONT. Observe leader
  exit without reaping before escalation (Darwin lacks `os.waitid`, so uses zombie status).
  A command that has consumed stdin can still be running normally.
- Terminal SSH uses the primary PTY launcher, `-tt -e none`, with stderr on its own pipe
  for connection-failure classification. Hold keys until acceptance: set raw with `TCSANOW`,
  never the default flush. Only the process handle's `reap()` restores the local terminal.
  On M, restore before the answer; give the child its own foreground process group, not
  a new session. Only checked `TERM` and `COLORTERM` cross; missing terminfo falls back to
  `xterm-256color`. Keep the recorded `PATH`, not a login shell's.
- Forwarded output is raw chunks on separate stdout and stderr streams, with no cap or
  command deadline. Exit 255 from the child becomes 254, a signal N becomes 128+N, and SSH
  exit 255 after acceptance means the connection was lost. Its command descriptor says
  what that means: `effect="none"` is `unreachable`, otherwise `maybe_delivered`.
- `machine run` puts a directory holding only `meridian` first on its child's `PATH`, never
  the install's script directory, whose `python3` would shadow the system's in hook rows.
  After it comes the `PATH` recorded from the last `meridian` a person typed in a terminal
  (`typed_path.py`), else SSH's. Only a person's command records: both ends a terminal, no
  session variable, not a project's environment (`uv run`). Record only `PATH`, never another
  variable. The SSH receiver `machine run` never records: its
  terminal doesn't make SSH's short PATH a person's shell PATH.
  `ssh -t host meridian …` still passes these tests and records SSH's PATH (#1185).
- Build and parse caller blocks only in `caller.py`, through `build_machine_caller` and
  `parse_machine_caller`. `MachineCaller.to_wire` encodes typed v3 fields (only v2 preserves raw received fields); `for_child`
  removes limits and adds `v` and `carried_fd` with values supplied by `machine run`.
- Carried texts are one JSON document in an unnamed temporary file, passed only to the
  Meridian child. `caller.carried_texts` is the one reader and seeks to zero each time:
  project re-entry uses `execv` and must retain that descriptor. The pty launcher's gate
  closes all extra fds before a harness exec; subprocess launch and background workers
  inherit no extra fds.
  Never put the document in an environment variable or create named transport files.
  A request-supplied `carried_fd` is refused as an unknown caller field. V2 callers
  keep their receiver-local prompt/reason paths until the v2 receiver is retired; the
  typed caller retains `request_version` so the shared reader preserves that meaning.
- The caller's limits are the variables with a `caller_limit` in `env_registry`; the caller
  block carries what its `send` gives (the variable's value, or for `max_depth`, which lives
  in config, the caller's) and `machine run` sets on its child what `receive` returns, so the
  registry entry is the only list and `machine run` names no variable. A limit it can't read
  refuses the request: dropped, it would leave the command less bound than its caller. The
  caller boundary gets this side's PID namespace: the caller's means nothing here, and none
  reads as "can't tell whether this runs in the sandbox".
  The caller's `kind` comes from its record on the calling side, never its environment.
- `machine run` believes the request because only SSH delivers it, with a clean environment.
  It refuses to run where `env_registry.has_session_env` is true: in a session, the request
  would be a local process's word for who is calling and with what limits, and a session
  could pose as a person at a terminal of another machine. This is not a security boundary
  (a same-user process can drop the variables, and an unsandboxed session can already write
  `~/.meridian`); a sandboxed session reaches `machine run` outside its sandbox only if a
  grant lets it out, and the grants cover only `spawn`, `message` and `inbox`.
- Send only request v3. A receiver lacking 3 is refused before any request byte. Unknown
  top-level or caller fields require a version refusal, not silent dropping. V2 is read
  only by `cli/machine_run_v2.py`, imported only by the receiver's first-byte dispatch;
  remove it in 0.32.0. V1 is not read. Only `machine run` supplies `v` in the child's caller.
- A `meridian …` command printed for the reader to run goes through
  `caller.command_for_reader`, the only place that decides `-C`; pass the project the hint is
  about and don't append options yourself. On a call from another machine it gets
  `--machine <this machine>` and `-C` with that project, since the reader is over there. A
  reader here gets no `-C` only when both hold: their shell resolves to that project, and no
  project was named for this invocation (`-C`, `--project`, a claim's re-run). A `meridian mars`
  hint also needs their working directory inside that project, since the command acts on the
  project they stand in. The options go
  last, where a harness's sandbox grant still matches the command's first words, except before
  `mars`, whose arguments are Mars's. For a hint about a named machine, pass `machine`:
  a hint about the reader's own machine needs no `--machine`. No lint guards this: most literal `meridian …` text is
  help or a session's prompt, which a syntactic rule can't tell from a reader's output.
- `resolve.other_machine` is the one place that turns references into another
  machine and refuses two machines: for the whole command, for `message`'s library path,
  for `inbox offer`'s session and for each `--from` source. `call_machine` refuses forwarding
  a command received from another machine. Only `ask_machine`'s in-process reads, checked
  against a descriptor with `effect="none"`, may make one call from there; their bare caller
  block carries `inside_call`, so the receiving read cannot call again. `inbox offer`
  refuses a third-machine session before reading it, since its notice would act there. Launch environment inheritance drops registry handles with `child=False` for harnesses
  and background workers, including `_MERIDIAN_MACHINE_CALL`. Don't decide either elsewhere. `machine run` also refuses to run
  under `_MERIDIAN_MACHINE_CALL`, with its own message.
- A command that needs a fact from another machine to go on here asks it through
  `ask.ask_machine`: one read, its JSON object back, `effect="none"`. `--from <machine>/<id>`
  asks `meridian spawn context <id>` (hidden, internal to the call), which resolves the source
  there as a local `--from` would and returns its payload, never its transcript. A read that
  fails there for anything but "not found", on an older build than this one, says to update it
  there, then what it said, with its kind kept: a new read must be one an older build refuses
  without acting.
- Way back (`cli/machine_back.py`): candidate targets are tested from the other machine over
  `/bin/sh -s` (script and candidates on stdin, none on the command line), then the other side
  runs `<path> machine add <target>` and the saved list is read again to say what happened.
  With no candidate answering there is no default.
- A write under the home that the call doesn't need (the path cache, a rename correction) goes
  through `home_write.best_effort`: a failure is a warning.
- The ready line is data from the other machine: check name, ID and `v` before using them.
- Keep connection, buffered-call and hangup limits together in `call.py`. A forwarded
  command has no hour limit; internal reads (`ask_machine`, `machine status`) and messages
  still have deadlines. A deadline or cap ends our SSH, which hangs the command up there.
- No connection is reused (no `ControlMaster`): a user may set it in `~/.ssh/config`.

- Inherited work from another machine is proved in `ops/work_join.py`, not by a slug match
  in the reader. `build_machine_caller` adds the work entry after a near-side sync pass
  only for a descriptor with `joins_work` and no typed `--work`. Keep that preparation out
  of transport: commands outside a work item and non-launches pay no pass.

- `here_project` identifies where the command is typed, separately from the session's
  `project_id`. When a command needs a project but has no typed project or owning Target, startup
  re-enters its one main
  checkout here through the same lookup as `--project`. `task_outside_main` is the caller's
  local `resolve_task_cwd` result, including a typed `--work`: true only when the
  project holding that folder (the folder or its nearest ancestor with a marker) is a linked
  worktree. A folder in no project, or a subfolder of a main checkout, is not refused; it is
  never compared with the typed project.
  A `joins_work` launch other than an exact continue needs a typed `--task-dir` when true, so it cannot silently edit this checkout.
- A plugin-held primary inherits the bridged terminal and stays in the bridge's
  foreground job. Reader-facing labels use `machine_label`; a source-tree lint guards literals.
- Check a change on two real machines with a scratch overlay on each:
  [.context/live-checks.md](.context/live-checks.md).
