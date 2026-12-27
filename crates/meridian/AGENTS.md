# meridian

`meridian-next`: Meridian's daemon, its shims and its command line, built beside Python Meridian. It has
its own home, `$MERIDIAN_NEXT_HOME` or `~/.meridian-next`, and never touches Python's: it reads
`MERIDIAN_HOME` only to refuse a home that is the same directory. Design: `processes.md` and `state.md` in
the Rust rewrite's design folder.

A **shim** is the process between the daemon and one CLI, as containerd's is for a container: it starts the
CLI, holds its input and output, writes its log, and runs on when the daemon restarts. The small `meridian`
put first on a CLI's `PATH` is a launcher (`Home::launchers`), not a shim.

- **The shim's part of `wire.rs` is frozen from the first release**: what its stdin carries, the greeting,
  the commands and the log's lines. A shim keeps its build while daemons are replaced, so either side
  may be the older one. Add a name; never change or reuse one.
- **The frozen events alone decide every outcome**, so a reader skips one it doesn't know. A CLI's
  shim takes the five commands and a server's only `SERVER_COMMANDS`; check `ShimHello::commands` before
  sending any other.
- **A shim is started from the daemon's own running file** (`platform::running_image`), never from the
  installed path, which may hold another build by then. macOS can't run a file that was replaced, so
  there it can still happen. The shim is told the installed path only to start a daemon from.
- **The shim logs that it took a command before it acts on it**, and the daemon journals
  `cli.authorized` before it sends `start`. Swapping either order lets a crash run something twice, or
  leaves a CLI nobody knows of.
- **The shim is the engine's host** (`meridian-engine`'s `core::Engine`): all it adds is the log, the pipes
  and the connection. A step's events are in the log before its lines go to the CLI, and one step is one
  write. An event exists once, in the engine's `events.rs`; `LogEvent` adds only what a shim alone knows.
- **After `harness.exited` an assignment ends only with its process.** Until cleanup is done nobody can say why the
  CLI died, and the lines just before it look like an ordinary failure.
- **The daemon leaves by itself once the path it was launched from holds another file** (`image.rs`), and
  finishes handing out launches first: no other daemon has those environments. It watches that path with its
  links, never the resolved one, and never takes one from a client.
- **A message to a closing CLI isn't accepted until the old CLI is gone.** So when the daemon is replaced
  meanwhile, the client asks the next one again, environment included, and nothing is lost. One whose client
  leaves first is dropped, with nothing journaled.
- **The daemon learns what a CLI did only from the log**, never from the connection, which says no more
  than "read it". So a restarted daemon catches up the same way.
- **A dropped connection means nothing; a free lock on the log means a dead shim.** After one, the log
  is read to its end before the process is declared ended.
- **`daemon/state.rs` decides and does no I/O.** What it says must follow from the journal, the log and,
  for a cancel, the journal of the thread it was asked of, so that a restarted daemon says the same.
  `start` and `close` are worked out there; every other command is journaled before it is sent.
  `tests/state_trace.rs` holds it to that, and to what the engine's core says, over generated lives of a
  thread. The module is public only for that test.
- **One journal line is one step.** Facts that must not be seen apart go in one `record` call, with the
  client's request key. An execution's text is written to `answers/` before the line that names it.
- **A thread is marked open in the index before its journal is written**, since a start reads only those.
  `Thread::append` is the one place that writes a journal, and does both.
- **Clients are answered once the open threads' journals are read; logs come after.** A log is read in
  pieces of 2 ms, one piece at a time for all threads (`Daemon::take_in`), because one long log would
  hold up everyone. Until `Thread::behind` is false the state is old: a request about that thread waits
  (`caught_up`), all but a cancel, and nothing is decided from it (`follow_up`).
- **What follows from a change is worked out from how things stand** (`Daemon::follow_up`: assignments that end,
  cancels that are complete), never in the path that saw the change. A write can fail, and that path runs
  once. Only a process's own end is tried again by its supervisor.
- **No text from an agent goes on the wire uncut.** A line there has 4 MiB at most, and one that is
  longer never arrives. `daemon/room.rs` cuts what a reply carries and names the file with all of it.
- **Who may do what is checked in `daemon/requests.rs`, with `limits.rs`**, after the request's last `await`
  and before anything is journaled: a cancel, or a link that leads elsewhere, makes an earlier answer old.
  A bad token is refused, never taken for the owner. A Python session inside one of our processes presents
  both and gets the narrower of the two.
- **A note is marked with its sender** (`Caller::introduction`). Nothing else tells an agent that it isn't
  its user speaking.
- **The daemon is one thread, and that is its lock.** Deciding and journaling may have no `await` between
  them, and no `RefCell` borrow may be held across one.
- **No environment is written to disk or to a log.** It goes from the caller to the shim's stdin.
- **One thread per process, not one per core**, in both runtimes: memory per running agent is what this
  has to win on.
- **A file is put in place with `platform::rename`**, never `fs::rename`: on Windows a virus scanner may hold it
  for a moment.
- **A chat's CLI has the terminal to itself** (`chat.rs`). `meridian-next` starts it, waits beside it and
  relays nothing, so the CLI runs on when `meridian-next` is killed. Its environment is made there, and only
  that of a chat whose TUI has a server goes to the daemon, for the server's shim. Of any other chat's, only the
  `MERIDIAN_*` variables that a launch reads go. A shell with job control takes the terminal back once `meridian-next` is dead, and
  Claude then exits: only a relay could prevent that.
- **A chat has no assignment, and its TUI no shim** (`State::is_chat`). The daemon waits for the process its
  record names (`follow_tui`) and never ends it. How it exited only `meridian-next` can say, being its
  parent, so without that the code stays unknown, and the chat's end counts as `ok`. It may say so after the
  process has ended (`chat_exited`). The wait has a thread of its own: chats last for days, and
  would use up the runtime's few blocking ones.
- **Codex's TUI is a client of a server, and that server has the shim** (`shim/server.rs`,
  `ProcessState::has_server`). It runs what the agent calls, so it gets the person's environment, and the
  TUI's own record is `<n>.tui.pid`. The process ends once both are gone: the daemon closes the server after
  the TUI, never before.
- **A server's shim never leaves by itself** (no `ALONE_LIMIT`): the person's TUI would lose its conversation
  to a daemon that is away. A TUI that disconnects means nothing either, as it may come back.
- **The proxy writes down a conversation before the TUI hears of it**, and changes no message. The daemon reads
  that log before it refuses a call or opens a chat again (`learn_conversation`, `catch_up_chats`), so
  a call can't be earlier than its conversation. It passes on none of the TUI's headers: one of them turns on
  compression, and then the proxy could read nothing.
- **Every user of the machine can reach the proxy and the server behind it**, so both take only who has the
  process's proxy secret. Codex gets its hash as an argument, and the TUI the name of the variable that holds it.
- **The proxy secret is not the token, and only the TUI's own environment has it.** The token says who calls, and
  what the agent runs has to have it; Codex also writes the server's environment into its shell snapshots. With
  the secret, those could drive the person's TUI.
- **A chat's token and proxy secret are never journaled**, though the answer to `chat_start` is: they are made
  again for a repeated request.
- **A chat is begun again under the same native ID when the harness has saved no session yet**
  (`is_session_saved`), as Claude does until there is a message. The client looks, as it has the person's
  environment.
- **A TUI moves between conversations, and its process stays the thread's that started it.** That thread's
  journal says what the process has `held` and what it has `shown`. Held decides who a call may act as, shown
  only what counts as open: never use one for the other. A late hook may be wrong about the screen.
- **A thread can have more than one running process** (`State::moved_on`): once its TUI shows another
  conversation, the chat can be opened again. Find a chat's process by its number (`State::running_process`), and
  write about one with `Thread::record_of`. `State::process` is the last one, which may not be the one meant.
- **Whether a chat is open is asked of all running TUIs** (`Daemon::open_in`), never of its own process, which
  may be elsewhere. A chat that began in another chat's TUI has none: its `thread.created` carries the recipe.
- **Every call from a TUI names its conversation** (`Origin::conversations`), and one that names none is
  refused, even when the TUI has been in only one: hooks may be off, and then nobody knows that it moved.
  Limits come from the process, whichever conversation is named.
- **`meridian-next mcp` never takes the conversation from its environment**, which names the one that Claude
  started the server in, for good. Codex names it in the call's `_meta`. Claude names only the call there
  (`claudecode/toolUseId`), and its `PreToolUse` hook has reported before which conversation that call is from.
- **The `PreToolUse` hook never answers about the call.** Any answer, even one that only changes the input, has
  a say in the person's permissions.
- **`tool_calls` is the one thing only the index has.** A call is asked for once, right after its hook, or when
  the person has answered its permission prompt. Losing the table refuses that call and nothing else.
- **A Python session inside one of our processes calls as that process's own thread**, since the conversations
  its harness names are its own and not ours.
- **A Claude conversation is reported only by a child of the recorded TUI**, which the daemon asks the system
  about. So the hooks run without a shell (`args` in the hook's settings), and the `meridian` tool can't report one.
- **`command.rs` prints no answer**: it returns it, because the `meridian` tool's stdout is a protocol.
  `listing.rs` lays out the lists.
- **An operation is a variant of `ClientRequest` and a row in `registry.rs`**, and its tests hold the two
  together. The row says who may ask, also with `--force`, and whether the thread's log is read first, and `Daemon::permit` holds the caller to that right before the operation
  acts: don't check it again in a handler, which adds only what follows from the limits of a running process.
  Operations from before the registry keep their old `op` on the wire, since an older client knows no other.
- **A refused request is journaled in the thread that asked** (`Daemon::note_refusal`), once and then each time
  its count has doubled. For that its error has to be `PermissionDenied`, as `limits::refused` makes it.
- **A list never reads a journal** (`daemon/views.rs`): what it shows has to be a column of the index first.
- **Configuration comes from `Daemon::project_at`, for a directory, or `Daemon::project_of`, for a thread**, which
  look at the files' times and give the last valid reading. A thread that began outside any project stays
  outside, wherever its person is now. Take it once for each request, and never keep it across one: that is how a
  setting applies live. The caller's `MERIDIAN_*` variables go on top with `Project::with_variables`, for that
  request alone; an agent's never change what is the user's own to set. Where there never was a valid one, launches are refused, and `config show` still works.
- **What only narrows (`[spawn]`) counts from the project's files for everyone**, and so do `[timeouts]`. A
  sandboxed agent can edit those files, so its `[context]` and `[env]` come from the user's alone (`daemon/context.rs`, `Project::env_for`).
- **Where a `[context.*]` path leads is decided by `schema::place_context`** and nowhere else. The user's own may
  lead anywhere, a project's only to what is below its root, and one in a clone only to what is in that clone.
- **`[env]` goes only into processes that are being started**, below what the caller has set, and never sets a
  variable of Meridian's own. Like any environment, it isn't journaled.
- **A setting that holds a secret says so in its row of `KEY_CATALOG`** (`secret`), or `config show` gives it to
  every agent.
- **Mars is asked only for a thread with an agent**, in the caller's environment and never the daemon's
  (`daemon/launch.rs`). It may take seconds: afterwards the caller is identified, and a repeated request looked
  for, again. What it answers is kept in `inputs/` and stays the same until the model changes or
  `config reload --force` has asked for a new one, so that the prompt cache survives. The harness and the
  conversation never change with it.
- **An agent's sandbox narrows its limits for good, and one that can't be enforced is refused.** What else of its
  profile isn't applied yet is said in `Accepted::warnings`: take a name off that list once it is.
- What differs between systems is in `platform/`, and nothing outside asks which one it is on.
