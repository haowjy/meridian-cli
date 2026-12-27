# meridian-engine

Starts one coding CLI, drives it, and after its program dies makes sure it is gone before the same
conversation opens again. It depends on nothing of Meridian's, because Meridian Flow's runner will
use it too. Only `crates/meridian` uses it yet: its shims drive CLIs with it, and its daemon and
command line plan a chat's TUI. Design: the Rust rewrite's
`engine.md` and `harness-adapters.md`.

## Driving it

`core.rs` decides, each CLI's module (such as `claude.rs`) translates, and neither does I/O: the host
feeds `core::Engine` lines, commands and a clock, and carries out what each step returns.

`contract.rs` holds what a CLI's module implements (`Harness`, `StdioAdapter`) and the helpers they share, and
knows no CLI. `adapter.rs`, above them all, registers the CLIs and re-exports what a host uses. `tui.rs` and
`tui/` hold what only a person's TUI needs, which a CLI without one leaves alone.

`LaunchPlan::connection` says what carries the lines. For a CLI that is a server the host adds a random password to its
environment and gives its stdout and the lines to `http::run`, which turns each line into a request and back. The
adapter still only reads and writes lines (`HttpRequest`, `HttpLine`), and the CLI still ends when its stdin closes.

**To add a CLI**, write its module and implement `Harness` in it, building the launch with `LaunchPlan::new`.
Then name it in `HarnessKind`, in `register!` in `adapter.rs`, as a `mod` in `lib.rs`, and in
`xtask/src/layers.rs` (its layer, `harnesses` and `pure_files`). Its tests are a module of `tests/adapters/`.

- **`LaunchPlan::new` refuses what the CLI's capabilities leave out**: a fork, skills, extensions, a missing
  program. A setting that the CLI would ignore in silence is refused in its own `plan_launch`, as
  `LaunchError::SettingUnsupported`.
- **Ask `SessionMode::rejects` before reporting `native.bound`.** A CLI may open another session than the one to
  resume, or go on in the one to fork.
- **A CLI with no setting for a system prompt** puts it ahead of the first message with `Preamble`.

- **Record a step's events before writing its lines.** A `message.sending` that isn't on disk before the
  write is a message that may be sent twice.
- **Record the step's events, not the adapter's.** The core adds the interrupt's ID and the text so far.
- **Only the adapter says a message can no longer start.** The core can't settle it at an execution's end:
  Claude starts it as its next one, and Codex may refuse it only after `turn/completed`, which means it
  can be sent again.
- **A message that starts an execution goes to Claude as `priority: "later"`**, or one Claude starts by itself
  in between would take it.
- **Every request a CLI makes gets an answer**, a refusal for one we don't know. It waits forever otherwise.
- **Only a result known to mean success completes an execution.** Claude sets `is_error` on some good reports;
  `outcome` in `claude.rs` says which.
- **Codex never gets an answer that outlives its request**, such as `acceptWithExecpolicyAmendment`.
- **An event's preview is scrubbed** of what names the account. Never report a line another way.

- **A fork during a tool call holds that call with a made-up result**: Claude's says that the session ended, Codex's
  that the user interrupted it. Neither is true, so the fork's first message has to say that its parent still runs
  the call.
- **A conversation keeps the system prompt it began with.** Codex ignores `developerInstructions` in a resumed or
  forked thread, and Claude a changed `--append-system-prompt` in a fork, both in silence.
- **A Codex fork needs its parent's rollout for good**, and without a model it runs on the configured one.

- **Claude reports background work as over only after the execution that answers it.** So one that ends while
  `background_running` is set followed work, and a host must count its reply.
- **A headless Claude goes to another session when it is sent `/clear`** or an alias of it. `claude.rs` sends no
  such message, and an `init` with another session ID ends the process: a spawn has one conversation for good.
- **Claude takes only the last `--settings`**, so a chat refuses the person's own beside Meridian's hooks.
- **A Codex TUI's conversations are read from its requests and their answers** (`TuiLink` in `tui/codex.rs`). A side
  conversation (`ephemeral`) and a subagent's (`parentThreadId`) aren't the person's and are left out; one
  whose request ID begins with `tui-dynamic-` is held but not shown. `thread/unsubscribe` ends nothing: an
  execution goes on in a conversation the TUI has left.
- **A Codex chat refuses the person's own sandbox and approval arguments** (`restricts` in `tui/codex.rs`). Meridian's
  tool runs outside Codex's sandbox and needs no approval, so what it starts wouldn't be narrowed by them.
- **`codex app-server` picks its own port and says so on stderr** (`tui_server_port`). One that Meridian
  picked could be taken before Codex binds it.
- **`agy` names no message back**, so order alone ties a `user_input` step and a `result` to ours. That holds
  because one message is written at a time, and none while an execution runs.
- **`agy` exits after an interrupt and after every result but `SUCCESS`.** Until then its adapter holds what it
  is given and hands it back as refused, because `agy` would lose it.
- **`agy`'s conversation is bound at its first execution, not when it opens.** It can be resumed without a message in
  it, and a resume gets no system prompt.
- **`agy` lists a denied action in every later `result` of the process**, once for each kind. So only a new entry, or
  an execution that ends on a tool the model never answered, was denied.
- **Pi gets every message as `prompt` with `streamingBehavior: "steer"`**, idle or busy. After its `steer` and
  `follow_up` commands, an idle Pi keeps the message and runs nothing.
- **An interrupt of Pi has an order**: the last message's reply, `clear_queue`, a no to each open question, `abort`.
  Otherwise it does nothing, leaves a message for the next execution, or waits for a person. The next message is
  held until `abort` is answered.
- **Pi goes back to a session only by its full ID and from the directory it was saved in.** By path it begins a new
  one where the file is missing, and from another directory it asks on its stdin and exits with 0.
- **Pi says nothing of a system prompt file or a skill that it can't read.** The host reads the file before it plans the
  launch, and a file without its text is refused. The adapter asks Pi which skills it loaded before the first
  message. Launches that name skills leave out the user's own, since of two with one name Pi drops the later.
- **Pi has no permissions of its own**, so a lockdown needs an extension that asks. It runs with `--no-extensions`
  beside those that the launch names: one of the user's could start an execution after the last has ended.
- **`acp.rs` names no agent.** What differs between them is asked of their capabilities or given by the launch. One that
  needs a case of its own needs an adapter of its own.
- **An ACP prompt's reply is only its own end.** Text of work that an agent starts by itself comes after it with nothing
  that says when it is over, so it is logged and is no execution. A permission request then still needs its answer.
- **An ACP agent never gets a second prompt while one is open**: one answers the first as finished and works on.
- **An ACP agent isn't offered files or a terminal.** With a terminal, one leaves a cancelled command running in it.
- **An ACP conversation's model and effort are set again after a resume**: one goes back to its expensive default.
- **An OpenCode status says little.** A path that isn't a route answers 200 with a web page, and withdrawing a message
  answers 204 whatever became of it. `opencode.rs` checks what a reply holds, and believes only
  `session.inbox.cancelled` or a look at the inbox and the transcript.
- **OpenCode repeats no event after its stream was lost**, and a piece of text doesn't say where it belongs. The
  adapter then holds what comes and reads how things stand (`Look`), and every event and every part of the transcript
  is told by its ID, so it can come twice. A new event that matters needs its counterpart in `on_transcript`.
- **An OpenCode request that failed is never repeated by `http.rs`.** `unsent` means that the server can't have it all,
  `unanswered` that it may have acted on it.
- **OpenCode keeps a message that its execution didn't take**, and runs it with the next one, even in a later process.
  The adapter withdraws its own (`msg_meridian_`) and leaves the rest: a fork's notice is one of them.
- **OpenCode's system prompt is an instruction entry of the session** (`…/instructions/entries/meridian`), so the
  conversation keeps it in the bare CLI, a resume and a fork, as with Codex. A config agent would be missing in the bare
  CLI, and the `instructions` of a config are declared void there, after which the model distrusts them.
- **A lockdown of OpenCode is a policy in `OPENCODE_CONFIG_CONTENT`**: it lasts as long as the process and leaves the
  user's `deny` rules. A session's own `permissions` would override those, and stay. The project's config is left out
  then, with its `deny` rules, MCP servers and plugins, as Claude's is: a policy in it would come first and could allow
  everything. The user's own config can still lift the lockdown with an `experimental.tool.auto` policy. A host that has
  the variable in the environment loses what is in it.
- **`HarnessKind::Fake` obeys the same core as the real ones.** `crates/meridian`'s `fake_agent` speaks for it,
  so its spawn tests exercise joining, interrupts and permission requests as they are.

`tests/adapters/` replays recordings of real CLIs (`tests/fixtures/README.md`). Record a new
one when a CLI's protocol changes instead of editing an old one.

`tests/core_trace.rs` holds the core by itself to the Quint model in `specs/`: over generated
conversations, against the model written again in Rust, and over histories Quint made. A change to what the
core decides changes both and the model. `PROPTEST_CASES=20000` searches longer than the 256 it runs by default.

## Starting and cleaning up

- **An attempt's file is permanent.** `record.rs` links one file into place, a CLI's record or a
  cleanup's claim. Never replace, delete or write to it: a child held up for an hour still has to
  find it.
- **The program that starts a CLI writes its record**, on every system, while the new process is held:
  suspended on Windows, waiting for one byte on a pipe on Unix. Only that byte lets the child exec.
  The pipe closing without it, which a claim or the program's death does, ends the child.
- **Between fork and exec** (`become_cli` in `platform/unix.rs`, and what else is marked
  async-signal-safe) nothing may allocate, lock or panic. Build it before the fork, in `Child`.
- **The child closes every descriptor itself**, right after the fork. Close-on-exec is too late: a
  held child would keep its dead shim's lock, and the writing end of its own go pipe or of another
  launch's, whose child would then wait forever.
  Even 0 to 2 may hold one of those, where the program that starts the CLI has closed its own.
- **A PID is only used with its start time**, and is checked again just before each signal.
- **Tools aren't in the CLI's process group.** Claude and Codex give each a session of its own, so
  they are found by parentage while the CLI lives, and by `MERIDIAN_ATTEMPT_ID` after. The second
  kind is listed and never killed.
- **Never wait for an exit with a blocking `waitid`**: macOS ends it, with success, when a suspended child goes
  on. `waitpid` waits for the exit alone.
- **Looking for tools reads every process on the machine**, 20 to 50 ms for a thousand in a debug
  build. So a grace wait looks every 300 ms, and cleanup only while it kills.
- **A tree is frozen, then killed with the CLI last**, so a cleanup killed halfway can be run again.
- **On Linux a process whose first thread has exited reads as a zombie** while its other threads
  run. It is dead only when no other thread is left.
- **On Windows every process is created by `windows_process.rs`**, which names the handles it
  inherits. `std::process::Command` would also pass on another launch's pipes.
- On Windows the job does all of this, and only its last handle must stay in the program that owns it.

`tests/gate.rs` is the gate, run on all three systems by `rust.yml`. Its processes are
modes of `tests/support/fake_cli.rs`, and each ends by itself within 30 seconds. The
`MERIDIAN_ENGINE_PAUSE_*` variables, which hold a launch still, work in debug builds only.
