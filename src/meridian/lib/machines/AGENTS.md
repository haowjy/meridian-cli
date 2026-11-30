# Machines

Calls to other machines over plain SSH.

- `call.call_machine` is the only way to call: it prints nothing and returns `NotSent`,
  `Unanswered` or `Answered`. The split is the `meridian-ready` line: before it nothing was
  sent (safe to run again); after the first request byte, any outcome without a whole
  `meridian-result` line is `Unanswered`, one `try` with no exception let out.
- An `ssh` that exits 255 before the ready line gets its kind and text from
  `ssh.not_connected`, for the call and for discovery. It is the one place that reports a
  caller inside its session's sandbox as `sandboxed`; don't name the kind elsewhere.
- Nothing the user typed goes on the remote command line: it is always the cached absolute
  path, `machine`, `run`, matching `SAFE_PATH_RE`. The request and the discovery script go on
  stdin. A user-typed target goes to `ssh` only after `ssh_target_problem`, behind `--`.
- Meridian stops only an `ssh` or child it started, through its handle. `machine run` ends its
  child's process group at `limit` and when its stdin reaches EOF: without a terminal, killing
  the caller's `ssh` leaves the remote command running.
- A call `main` sends for a command (`cli/machine_forward.forward_or_parse`) passes back what
  the other side printed and its exit status untouched, stderr first: the two arrive apart, and
  a command's stderr mostly comes before its result. Meridian writes its own error only
  when there is no whole answer. Then the command's catalog descriptor says what it means:
  `effect="none"` is `unreachable`, anything else `maybe_delivered` with the descriptor's
  `repeat` sentence, or "check there before running it again".
- `machine run` puts a directory holding only `meridian` first on its child's `PATH`, never
  the install's script directory, whose `python3` would shadow the system's in hook rows.
  After it comes the `PATH` recorded from the last `meridian` a person typed in a terminal
  (`typed_path.py`), else SSH's. Only a person's command records: render mode `human`, both
  ends a terminal, no session variable, not a project's environment (`uv run`). Record only
  `PATH`, never another variable.
- Build and parse caller blocks only in `caller.py`, through `build_machine_caller` and
  `parse_machine_caller`. `MachineCaller.to_wire` preserves the request shape; `for_child`
  removes limits and replaces `v` with the request version supplied by `machine run`.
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
- Request version 2 carries `kind` and `limits`: an older machine must refuse it, not drop
  them. `machine run` still reads version 1, under its old trust, until 0.30.0
  (`.context/TODO`); it adds the request's `v` to `_MERIDIAN_MACHINE_CALL`, where the
  caller block can't set it.
- A `meridian …` command printed for the reader to run goes through
  `caller.command_for_reader`: on a call from another machine it gets `--machine <this machine>`,
  and `-C` with the project the caller passes, since the reader is over there. The options go
  last, where a harness's sandbox grant still matches the command's first words, except before
  `mars`, whose arguments are Mars's. No lint guards this: most literal `meridian …` text is
  help or a session's prompt, which a syntactic rule can't tell from a reader's output.
- `resolve.other_machine` is the one place that turns references into another
  machine and refuses two machines: for the whole command, for `message`'s library path,
  for `inbox offer`'s session and for each `--from` source. `call_machine` refuses forwarding
  a command received from another machine. Only `ask_machine`'s in-process reads, checked
  against a descriptor with `effect="none"`, may make one call from there; their bare caller
  block carries `inside_call`, so the receiving read cannot call again. `inbox offer`
  refuses a third-machine session before reading it, since its notice would act there. A `--bg` spawn's worker starts without
  `_MERIDIAN_MACHINE_CALL`. Don't decide either elsewhere. `machine run` also refuses to run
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
- Keep the time limits together in `call.py`. A forwarded command gets one limit,
  `CALL_LIMIT_SECONDS`; a command that must answer sooner bounds itself (`spawn wait` stops
  below it). The short limits are for calls a command makes to go on (`ask_machine`,
  `machine status`). Measured, none is tight: a new connection takes about 0.2 s and a read
  about 0.6 s.
- No connection is reused (no `ControlMaster`): a user may set it in `~/.ssh/config`.

- Inherited work from another machine is proved in `ops/work_join.py`, not by a slug match
  in the reader. `build_machine_caller` adds the work entry after a near-side sync pass
  only for a descriptor with `joins_work` and no typed `--work`. Keep that preparation out
  of transport: commands outside a work item and non-launches pay no pass.
