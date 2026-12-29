# meridian-engine

Starts one coding CLI, drives it, and after its program dies makes sure it is gone before the same
conversation opens again. It depends on nothing of Meridian's, because Meridian Flow's runner will
use it too. Only `crates/meridian` uses it yet: its shims drive CLIs with it, and its daemon and
command line plan a chat's TUI. Design: the Rust rewrite's
`engine.md` and `harness-adapters.md`.

## Driving it

`core.rs` decides, each CLI's module (such as `claude.rs`) translates, and neither does I/O. The host is the program
that uses this crate, such as the shim in `crates/meridian`: it feeds `core::Engine` lines, commands and a clock, and
carries out what each step returns.

`contract.rs` holds the two traits of a CLI's module and the helpers they share, and knows no CLI. `Harness` says what
the CLI can do (`HarnessCapabilities`) and plans its launch. `CliAdapter` follows one running process of it.
`adapter.rs`, above them all, registers the CLIs and re-exports what a host uses. `tui.rs` and `tui/` hold what only a
person's TUI needs, which a CLI without one leaves alone.

`LaunchPlan::connection` says what carries the lines. The host adds its `variable` to the CLI's environment, and its
`start` (`connection.rs`) gives a sender for the lines to the CLI. For a CLI that is a server those go through
`http::run`, which turns each line into a request and back. The adapter still only reads and writes lines
(`HttpRequest`, `HttpLine`), and the server's process still ends when the host closes its stdin.

**To end a CLI that runs, the host gives `Input::Close` and goes on until a step says `close_stdin`.** The adapter may have a
last thing to do (`on_close`): Codex's stops a turn that runs and hands its thread back, for at most 12 seconds. OpenCode's
stops all that runs in its server, subagents too, for at most 10. Both give up by the clock, so ticks have to come
meanwhile. **Never end an OpenCode server another way while something runs**: OpenCode's background service would run that on later, without
our policy. Limit: after a SIGKILL or a reboot it does so, and nothing from outside prevents it
([.context/clis.md](.context/clis.md#opencode)). **Of a CLI that
ended by itself the host says `Input::Ended`** before it ends what is left, or the engine goes on sending to it.

**What a launch may touch is `LaunchRequest::sandbox`** (`sandbox.rs`), and each CLI's module turns it into its settings and an
`EnforcementReport` in one place (`claude/sandbox.rs`, `codex/sandbox.rs`, `agy/sandbox.rs`). **When you change a setting, change
what the report says of it**: nothing but the live test notices a report that says too much. The host gives the facts that the
report depends on: the CLI's version, and what `setup::read_user_setup` finds in the user's files, for which it needs the
environment that the CLI will get. **Set `LaunchRequest::sandbox` whole, and `task_dir`, before that call**: it is
where all of the sandbox is checked, and for a Claude with a policy it also reads what Claude
is given in place of the user's settings, which it doesn't load (`UserSetup::carried`), and without that it refuses the launch. It holds what
signs the user in, so nothing may write it down: read it in the process that plans the launch. Show the person the report's `notes` too,
and a line for each of its `weaknesses`. **A new limit says what a person can do about it** (`EnforcementReport::limit`). The host decides by the report before the launch, and an adapter checks the rest
(`checked_later`) before it opens a conversation. The engine never refuses for a weak report. **Under `Approvals::Deny` the engine denies every permission request
itself**, for all CLIs (`Engine::denies_requests`), so a host can make one for a CLI that it starts only with `Engine::new`, which takes
the request. **An axis is `Native` only where `tests/live_sandbox.rs` shows it**,
on that system and from that version on; for anything else say why not, to a person. What holds, what the words mean (ledger,
stand-in, litter, reopened) and why the settings are as they are:
[What a sandbox policy holds](.context/clis.md#what-a-sandbox-policy-holds). **Beside the policy a `Sandbox` holds what only the host can give**: the ledger's directory; `temp_dir`, a directory of this launch alone
with a [short path](.context/clis.md#temporary-files), which is no root of the policy; and `server`, an MCP server by which the agent
reaches the host ([how, and which name it can't have](.context/clis.md#how-an-agent-under-a-policy-reaches-its-host)). Name a server
only for a CLI that takes one (`HarnessCapabilities::takes_server`): for any other `plan_launch` refuses the launch. What Claude no longer gets, and how it gets the rest:
[What Claude leaves out](.context/clis.md#what-claude-leaves-out-and-gets-from-us). A person's TUI takes no policy yet.

**Name an agent's `task_dir` where it isn't `cwd`**, and call `read_user_setup` then too, also without a policy: a CLI may have to be told that
it may edit there ([what each does](.context/clis.md#an-agent-that-works-elsewhere-than-its-cli-starts)). Without a policy its error
is no reason to stop: launch without the setup, and the CLI asks before it edits there.

**Before you change a CLI's module, read its section in [.context/clis.md](.context/clis.md).** What was found of a CLI
goes there.

**To add a CLI**, write its module and implement both traits in it, building the launch with `LaunchPlan::new`.
Then name it in `HarnessKind`, in `register!` in `adapter.rs`, as a `mod` in `lib.rs`, and in
`xtask/src/layers.rs`, whose lists `cargo xtask check-layers` holds the crate to: the CLIs' layer, `harnesses` (who may name
it) and `pure_files` (no I/O). `project_files` names what it runs, or reads as settings, in the project's directory, and for a file a
content that sets nothing: trace what it opens there, since its documentation leaves some out. `users_places` names
where it keeps the user's settings and sign-in, with the variable that moves it. To open it for a person in their terminal, implement
`Tui` for it in a module of `tui/`, name it in `tui_of`, say in `HarnessCapabilities::chat_client` which program follows such a chat, and put what Meridian runs inside it into `clients/`, where `chat.ts` has all
that isn't the CLI's own. A CLI that takes no plugin for one launch, but another directory for its settings, gets that (`tui/agy.rs`). A CLI with a server needs nothing inside it: what Codex's two halves say to each other is read in `tui/codex.rs`
and `tui/codex/talk.rs`, and what a chat's client does with that is the same for any such CLI (`shim/chat.rs` in `meridian`). Its tests are a module of `tests/adapters/`, its sign-in and sessions go into
`tests/support/live_cli.rs`, and what you found of it into `.context/clis.md`.

**A new CLI's report says `Unsupported` until it takes a policy.** For that, its module turns the policy into settings and starts the
report with `LaunchRequest::report_from`, which takes the version that the live test ran (`SHOWN`). `read_setup` says what the
user's files open again. On Linux `MountPoints` in the plan says which protected files have to be held, and what the CLI
leaves behind. Then the CLI goes into `CLIS` in `tests/live_sandbox.rs`.

- **An adapter never sees a `\\?\` directory of Windows that works without it.** `adapter.rs` and `start_cli` take it off
  with `resolve::plain_path`, for every host. Give a directory that enters elsewhere to that function too: Pi can't
  start in one, and OpenCode's `cmd.exe` then works in `C:\Windows` and reports success.
- **`LaunchPlan::new` refuses what the CLI's capabilities leave out**: skills, extensions, a missing program. A setting
  that the CLI would ignore in silence is refused in its own `plan_launch`, as `LaunchError::SettingUnsupported`.
- **Ask `SessionMode::rejects` before reporting `native.bound`.** A CLI may open another session than the one to
  resume, or go on in the
  one to fork. If it returns a reason, fail with that and take nothing more from the process.
- **Every CLI can fork, one of them in two runs** (`HarnessCapabilities::forks_apart`): `agy` forks only as an ACP
  server. `Harness::fork_launch` gives the launch to plan for that server. The server calls no model, and the session that it
  binds is the fork. The host then ends the server, and starts the CLI itself to resume that session (`shim/fork.rs` in `crates/meridian`).
  `LaunchPlan::enforcement` of such a fork is the report of the CLI that goes on with it, since every turn runs there. So a host gives
  the same policy to both launches, and hands its engine over with `Engine::go_on_with`, which takes the second request.
- **A fork keeps all that goes into its prompt's beginning**, or the provider's cache misses. `Harness::forks_cold`
  says for which CLIs and models it misses whatever the host does.
- **A CLI with no setting for a system prompt** takes it from a file that it sends with every request, if it has such a place
  (`LaunchPlan::own_files`, as `agy`). Only without one does it go ahead of the first message with `Preamble`: a summary
  can drop it there. The host gives each conversation a directory of its own for such files (`LaunchRequest::own_dir`), the
  same at every launch.

- **Record a step's events before writing its lines.** A `message.sending` that isn't on disk before the
  write is a message that may be sent twice.
- **Record the step's events, not the adapter's.** The core adds the interrupt's ID and the text so far.
- **An adapter that can't write a message now says so in `readiness`** and never holds one. While a message waits,
  the core calls `on_message_waiting` after every step, where an adapter opens its conversation, and the message can
  still be withdrawn. A process that can't be used any more is `Readiness::Never`, with why: the core fails what waits.
- **While an adapter is behind on what the CLI did (`Readiness::Behind`), the core sends it nothing that addresses what
  runs.** That may be over already, and an interrupt would then stop what came after. The core keeps the interrupt and the
  answers, and sends those that still apply once the adapter is level. An adapter only says that it is behind: it needs no
  care of its own in `on_interrupt` or `on_answer_permission`, except that one that knows that the CLI took an interrupt
  doesn't send it again.
- **`execution.started` waits while a message is on its way that may be part of that execution**, since it names its
  messages. Once that message was taken, refused or given up, the adapter reports the start in its `finish`.
- **`message.saved` alone says that a CLI has a message for good**, and each adapter reports it at the event after which its
  CLI has written it down. A CLI that is killed right after `execution.started` mostly loses the message, so a message
  whose execution failed before it was saved is unknown. Only a completed or a cancelled execution proves it too. To find
  the event for a new CLI, kill it with SIGKILL at each and look for the message in the resumed conversation.
- **An answer that the CLI refuses goes into `refused_answers`.** The engine then denies the request by the same rules as
  any answer. An adapter that sends its own denial would send it while it is behind.
- **An adapter that catches up settles first what became of the execution it knew**, which runs on, ended or is gone, and
  then tells the later ones, oldest first.
- **An adapter waits for nothing without a time.** `owes` names from its state all that the CLI owes: a reply, an
  interrupted execution's end, how things stand after a lost connection. `Owed` gives each a time of its own, which ends only
  when that very thing comes, and what is overdue ends the process. With one timer for all, each new request would start it
  again, and an interrupt could wait forever.
- **Only the adapter says that a message it was given can no longer start.** The core can't settle it at an
  execution's end: Claude starts the message as its next execution, and Codex may refuse it only after
  `turn/completed`. After a refusal the core sends it again.
- **Every request a CLI makes gets an answer**, a refusal for one we don't know. It waits forever otherwise. The
  exception is a conversation shared with a person's TUI (`Engine::attached`): there the first answer wins, so one
  that isn't ours is left to the TUI.
- **What a CLI doesn't say proves nothing.** A message was refused, taken, or nobody knows. Only an error that is known to
  mean that nothing was taken is a refusal, after which the core sends it again. After any other it stays sent until
  what follows tells, and is `message.unknown` at the last. A field that may be absent is read with `text_if_any`: one
  that is there and can't be read is a change of the protocol. What a transcript tells is checked like an event.
- **Only a result known to mean success completes an execution.** Claude sets `is_error` on some good reports;
  `outcome` in `claude.rs` says which.
- **No diagnostic shows what opens the person's account.** Each event passes `HarnessEvent::scrubbed`: private fields
  go out of JSON by their names, and out of free text go words that are an e-mail address or begin like a key or a
  token. An account's name in free text stays, since a rule that guessed at it damaged messages that say what to do.
  `HarnessEvent::unknown` does the same to a preview before it cuts it. What the model or the person wrote stays as it
  is, and so does the input of the tool that a permission is for.

- **A fork during a tool call holds that call with a made-up result**: Claude's says that the session ended, Codex's
  that the user interrupted it. Neither is true, so the fork's first message has to say that its parent still runs
  the call. Say outright that the shown result isn't real: a small model that was only told "it has not failed" went by
  what it was shown (`Copied::introduction` in `crates/meridian`; `tests/live_forks.rs` there asks each CLI).
- **Most conversations keep the system prompt they began with**, and a CLI drops a changed one in silence.
  `HarnessCapabilities::new_instructions` says how each takes another, and `LaunchRequest::instructions_changed` has the
  adapter do it ([.context/clis.md](.context/clis.md#a-system-prompt-that-changed)). Set that only where the text did
  change, or nobody knows: it can cost the provider's cache. Give every launch the present text all the same, as Codex has
  only that from its next summary on.

- **`Harness::asked_fields` names what in a permission's detail says what is to be done.** A person sees only its beginning, and
  the model writes the other fields: without this a long description would push the command out of sight.
- **`HarnessKind::Fake` obeys the same core as the real ones.** `crates/meridian`'s `fake_agent` speaks for it,
  so its spawn tests exercise joining, interrupts and permission requests as they are.

`tests/adapters/` replays recordings of real CLIs (`tests/fixtures/README.md`). Record a new
one when a CLI's protocol changes instead of editing an old one.

The `live_*` tests run the real CLIs, and only when asked (`--ignored`; `--no-fail-fast` goes on to the next file after
a failure). Each starts its CLI with `LiveCli` in `tests/support/live_cli.rs`, which fails where the CLI is missing
and deletes the sessions at the end. A new CLI says there where it keeps its sign-in and its sessions. A shell
command that has to wait comes from `wait_and_say`, since `cmd.exe` has no `sleep`, or from `wait_to_say` where the test
says when it ends: how fast the model answers then doesn't matter.

`tests/core_trace.rs` holds the core by itself to the Quint model in `specs/`: over generated conversations, against
the model written again in Rust, and over histories Quint made. A change to what the core decides changes the model,
its copy in that test, and the histories. `PROPTEST_CASES=20000` searches longer than the 256 it runs by default.

`tests/recovery/` holds the catching up of OpenCode and of Codex's shared thread to what a simulated server did, in
orders made at random: what it does, takes in, sends, repeats and loses. **When you change how an adapter catches up, run
it with `PROPTEST_CASES=200000` and `--release`**, a minute or two: the 500 of a plain run find a common mistake and may
miss a rare one. If it fails, look for the rule that is wrong, and don't add a case for that order. Where a server may do
a thing, the simulation lets it, so a new finding about a server belongs there too. It compares what is open and whether
the server is done after every step, not only at the end. To see that a rule is needed, take it out and run it: a rule
without which nothing fails is needless, or the simulation doesn't do what it is for.

## Beside a person's TUI

`Engine::attached` gives an adapter for a conversation that a person has open in Codex's TUI. The host makes the
connection and starts no process, so it signals none: `harness.exited` means that the attachment is over. Its
settings and executions are the person's. An execution goes through the same functions as in a process of our own, so
the states that only this mode has are the adapter's too (`Link::Lost`, `Link::Unsaved`, `Reply::Lost`,
`Permission::repeated`). What becomes of a lost connection is in `codex/attached.rs`. How it answers
and what it takes for proof that a message arrived is in `Session` in `codex.rs`.

`tests/live_codex_tui.rs` runs it beside a real TUI in a private tmux server, and needs a Codex login:
`cargo test -p meridian-engine --test live_codex_tui -- --ignored`.

A person's OpenCode has a server of its own too. What the requests between the two mean is in `tui/opencode.rs`, and the proxy between
them in `crates/meridian`, which alone does HTTP as a server.

A person's Codex chat gets its reports through the shim of that server, by what goes between it and the TUI. That rests on much that
Codex documents nowhere, and `tests/live_codex_chat.rs` asks it of the real server, without a login. Run it after each update of Codex.

An OpenCode chat gets them the same way, by requests of the shim's own beside the TUI's (`tui/opencode/`): `gate.rs` says when one may be
sent and what its answer proves, `talk.rs` where the person is and whether they have stopped it, by the TUI's requests and a stream of events that is
the shim's own. `tool.rs` has the `meridian` tool of its agent, which goes by the variable of OpenCode's configuration, and why no
permission rule goes with it. `tests/live_opencode_chat.rs` in `crates/meridian` asks the real server for
what that rests on, in a home of its own and with a scripted model. Run it after each update of OpenCode.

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
  build. So a grace wait looks every 300 ms, and a cleanup only while there is something left to kill.
- **A stand-in is there until the last CLI that needs it is gone** (`platform/mount_points.rs`). It is an empty file or directory that
  the engine lays where a protected one is missing, since on Linux a sandbox can't protect a path with nothing there. What is
  laid and who needs it is in one file, the ledger, which no agent can reach. An entry is written before the disk changes and
  removed after. Keep nothing of that in the repositories, and follow no link there: agents write in them.
  [Why there are any](.context/clis.md#protected-files-that-arent-there).
- **A tree is frozen, then killed with the CLI last**, so a cleanup killed halfway can be run again.
- **On Linux a process whose first thread has exited reads as a zombie** while its other threads
  run. It is dead only when no other thread is left.
- **On Windows every process is created by `windows_process.rs`**, which names the handles it
  inherits. `std::process::Command` would also pass on another launch's pipes.
- On Windows a job object holds the whole tree and ends it when its last handle closes, so no process but the owner may
  get one.

`tests/gate.rs` is the gate, run on all three systems by `rust.yml`. Its processes are
modes of `tests/support/fake_cli.rs`, and each ends by itself within 30 seconds. The
`MERIDIAN_ENGINE_PAUSE_*` variables, which hold a launch still, work in debug builds only. So does
`MERIDIAN_ENGINE_KILL_AT_STEP`, with which `tests/stand_ins.rs` kills a program after each change that it makes to the stand-ins.

## Whose tool a process is

`agent_behind` says which CLI's agent runs a process, and `platform::is_persons` whether a person does.

- **Parents tell** (`platform::lineage`), and what isn't found that way has detached itself. A CLI's job on Windows
  doesn't tell: Git Bash takes its programs out of a job that lets them go, as a TUI's does.
- **On Unix a parent's number is believed only when the child still names it after the parent was read.** Start times
  can't stand in for that: macOS takes them from a clock that people set. Windows names a dead parent for ever, so there
  the start times have to do.
- **On Windows a parent that has ended still counts while it can be opened.** `env -i` in Git Bash always leaves one in
  between, and Git Bash holds on to it.
- **A terminal alone doesn't show a person**: Codex and `agy` open one for each of their tools. What counts is who opened
  it, the CLI or a terminal program. On Windows that is the parent of the console's host, and an ordinary console, such as
  the hidden one a tool gets, is nobody's terminal.
