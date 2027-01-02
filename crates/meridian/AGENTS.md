# meridian

`meridian-next`: Meridian's daemon, its shims and its command line, built beside Python Meridian. Both can
use one home at the same time, `$MERIDIAN_NEXT_HOME` or else `$MERIDIAN_HOME`; what they share there is in
[formats.md](.context/formats.md). Without either variable the home is `~/.meridian-next`, and Python's usual one
(`transport::usual_home`) is refused for now. `meridian-next import` brings Python's past sessions over from there (`daemon/import.rs`), and only reads it. The design pages are
`processes.md`, `state.md` and `hub.md` in `work/rust-rewrite/design/` of the docs repository (`meridian context work`).

A **shim** is the process between the daemon and one CLI, as containerd's is for a container: it starts the
CLI, holds its input and output, writes its log, and runs on when the daemon restarts. The small `meridian`
put first on a CLI's `PATH` is a launcher (`Home::launchers`), not a shim.

This page has what every change needs. What concerns one subject is in the pages of `.context/` below, and what concerns one
module is said at its head: read both before you change it.

## Read before you change

| What | Page |
|---|---|
| Anything another build or Python Meridian reads or writes: a file in the home, a fact, a log event, a field, a value, a CLI | [formats.md](.context/formats.md) |
| When and in which order something is journaled; a thread's Work, or the store of its conversation | [journal.md](.context/journal.md) |
| What `import` writes, who may replace a journal, what an old ID means | [importing.md](.context/importing.md) |
| Messages, reports, `spawn wait`, permission requests, who counts as cold | [delivery.md](.context/delivery.md) |
| `--task-dir`, a project's root, or any code that takes a thread's directory | [places.md](.context/places.md) |
| What happens before a CLI starts, what its agent is told and given, or which instructions a conversation has | [starting-a-cli.md](.context/starting-a-cli.md) |
| `--fork`, `--from`, successors, a new field of `Recipe` or option of a launch | [forks-and-from.md](.context/forks-and-from.md) |
| What a person, an agent or another machine may do, and how deep spawns go | [callers.md](.context/callers.md) |
| Settings, `[env]`, agents and skills from Mars, anything that asks git | [configuration.md](.context/configuration.md) |
| A person's chat, in any CLI | [chats.md](.context/chats.md), then [OpenCode's](.context/chats-opencode.md) or [`agy`'s](.context/chats-agy.md) |
| `hub` commands, trust, draining, a new way to start work | [hub.md](.context/hub.md) |
| An operation that crosses to another machine, or a field that names a thread | [other-machines.md](.context/other-machines.md) |
| What starts or stops a daemon | [service.md](.context/service.md) |

## Where a change goes

**A command is a module in `command/`** that has its words, its part of the usage, how its arguments are read and what it does. One
that asks a question and says the answer is its arguments and `question!` (`command/lists.rs` is the shortest). It touches:

1. `command/<name>.rs`, and for a new file its `mod` and its line in `ALL`, both in `command.rs`. For a new `config` command,
   update the hint for an unknown subcommand in `Command::parse` too.
2. `ALSO` in `command/args.rs` for a short form or another name of an option. Whether an option takes a value is said only where the command reads it
   (`Args::value`, `optional_value` or `flag`). An option that both a chat and a spawn take is read in `command/start.rs`. One of Python Meridian's that isn't
   built is in `NOT_HERE`, with what to use instead: an agent that learned it there can't ask.
3. `OLD` in `command.rs`, where Python Meridian called it something else that agents use (`command/old.rs`). An old name has a parser of its own, so that it can
   print what they take out of it, and goes one release later.
4. `listing.rs`, for what a new kind of answer looks like to a person.
5. `daemon/briefing.rs`, if agents should know of it without looking: that text is all that they are told of Meridian's commands.
6. `skills/`, if agents need judgment that `-h` has no room for, or a guide there names what you change. `src/skills.rs` has them in the program, and says for each
   when to read it, which is what `briefing.rs` tells every agent. They are separate from Python Meridian's in `src/meridian/mars/skills/`, which go with it: nearly
   all that those say of commands, sandboxes and harnesses is otherwise here.

**An operation of the daemon**, if none does what the command needs, is a variant of `ClientRequest` with its name (`wire.rs`; `target_mut` too if it is about a
thread), its row and its sample in `registry.rs`, and an arm in `Daemon::perform` (`daemon/requests.rs`) that calls the module whose subject it is. A new kind of
answer is a variant of `ClientResponse`.

So a new command with an operation of its own touches its module and `command.rs`, `wire.rs`, `registry.rs` and `daemon/requests.rs`, beside the code that does the
work. The compiler checks the dispatch arm and the test of `registry.rs` checks the rows and samples. Clippy says of a
command that isn't in `ALL` that its `COMMANDS` is never used. Nothing checks that `target_mut` names its thread.

**A work item is its files, so the commands read and change those themselves** (`works.rs`). They ask the daemon only who the caller is and
where its contexts are (`context`), and tell it only what a session itself goes by (`thread.place`).

**A command that reads much reads it itself.** The daemon is one thread, so it only says where something is: `session log` asks it which
CLI, store and ID a session has (`spawn.show`), finds and opens that in `transcripts.rs`, and makes its page in `session_log.rs`. All that touches the CLI's files is
off the thread that the `meridian` tool's other calls share.

**A CLI's own session ID means a thread only to what reads a conversation** (`thread.of_conversation`). `Daemon::resolve`, which every command goes by, doesn't know it:
any program behind ACP chooses such IDs itself, so `spawn cancel p999` could reach another thread that has `p999` for one.

**A command that asks no daemon and isn't for the agent's `meridian` tool stays out of `ALL` in `command.rs`**, as `mars_command.rs` does: whatever
that parses, the tool runs too.

**`daemon/requests.rs` only takes requests in and passes them on.** What they do is in the module of their subject:
`chat_start.rs` and `spawn_start.rs` begin a chat and a spawn, `clearance.rs` lets a CLI start, `converse.rs` takes a message, `deliver.rs` gives a thread
what it is owed, `chats.rs` hears the clients of people's chats, `describe.rs` says how a thread stands, `control.rs` interrupts, cancels and lets
finish, and `follow.rs` is `attach`. A chat outside of the daemon is `chat.rs`, which starts the TUI, and its client: `shim/chat.rs`, or `chat.ts` in the engine.

## Deciding and writing down

- **The daemon is one thread, and that is its lock.** Deciding and journaling may have no `await` between them, and no
  `RefCell` borrow may be held across one.
- **One journal line is one step.** Facts that must not be seen apart go in one `record` call, with the client's
  request key. An execution's text is written to `answers/` before the line that names it.
- **The daemon learns what a CLI did only from the log**, never from the connection, so a restarted daemon catches up
  the same way. A dropped connection means nothing. A shim holds the lock on its
  log for as long as it lives, so a free one means that it is dead.
- **What follows from a change is worked out from how things stand** (`Daemon::follow_up`: assignments that end,
  cancels that are complete), never in the path that saw the change. A write can fail, and that path runs once. Only a
  process's own end is tried again by its supervisor.
- **`daemon/state.rs` decides and does no I/O.** What it says must follow from the journal, the log and, for a cancel,
  the journal of the thread it was asked of. `tests/state_trace.rs` holds it to that, and is the only reason the
  module is public.
- **A private file is written whole by `transport::replace_private`** and nothing else, over a temporary file of a
  fixed name, so that a killed program leaves one such file at most. Use it only in Meridian's own directories. Beside a
  person's file, that name could be a file of theirs: `replace` and `write_beside` take a new name each time.

## One place for each decision

- **`Daemon::next_step` is the one place that decides what a thread is given next, or that its assignment ends**, and its
  code is the order. It begins with the thread's `Opening` (`openings.rs`), which says whether and by which process
  anything can be given: look for that there, never at the assignment or the process again. What each kind puts in the
  message is in the file of its `Purpose`: `held.rs`, `deliver.rs`. Only `converse.rs`, for what
  somebody says to it, sends anything else. A new kind goes into `Given`.
  `State::ending` says for each purpose whether one that was lost fails the assignment.
- **`Daemon::receives` is the one place that decides what becomes of a message** (`converse.rs`): held for the chat that shows the
  thread, refused with its text kept, into the open assignment, or it starts the CLI again. All that keeps a message from a
  session is decided there or in what it calls, and nothing is journaled before it has answered.
- **Nothing starts a CLI but by a `Cleared`, and `Daemon::clear` alone makes one** (`daemon/clearance.rs`), so what was asked
  of a CLI is about the recipe and the environment that start. What decides about a launch goes there, and not into one
  of the ways to begin one. Each of them only says how to look at what is asked for, and what it goes on from (`Before`), and writes nothing
  before it has a `Cleared`: a recipe's texts come with it (`Texts`).
- **A state is made for a reader** (`describe::Reader`), and `Daemon::describe` is the only way to one that is shown.
  Text that hasn't arrived, held or sent, is in it only for those who may read it (`withhold`). `stands` has all of it.
  For another reader, make the state again.

## Who asks

- **An operation's row in `registry.rs` says who may ask**, also with `--force` and from another machine, and `Daemon::permit` holds the caller to it right before the operation acts:
  don't check that again in a handler, which adds only what follows from the limits of a running process. That is
  `may_control` for everything done to a spawn, whichever machine runs it.
- **Who asks is settled in `daemon/callers.rs`, and what they may do in `Daemon::permit` (`requests.rs`), `control.rs` and
  `converse.rs` with `limits.rs`**, after
  the request's last `await` and before anything is journaled: a cancel, or a link that leads elsewhere, makes an
  earlier answer old. A bad token is refused, never taken for the owner. A Python session inside one of our processes
  shows its own identity and that process's token, and gets the narrower rights of the two.
- **After an `await` ask again who asks and what they may do**: `identify_again`, or `admit` where a local caller
  needs no second look. Trust and `[hub]`, with what it lets other machines do, may have changed.
- **Configuration comes from `Daemon::project_for`, or `Daemon::project_of` for a thread.** Take it once for each
  request, and never keep it across one: that is how a setting applies live. The caller's `MERIDIAN_*` variables go on
  top for that request alone (`Project::with_variables`).

## What goes out

- **A code belongs in `Refusal`, not only in the text** (`wire::refused_as`). A refused request is journaled in the
  thread that asked (`Daemon::note_refusal`), and for that its error has to be `PermissionDenied`, as
  `limits::refused` makes it, or one with a code.
- **A text that gives a command calls the program by `Audience::program`**: `meridian` for an agent of ours, whose `PATH`
  has it by that name, and `meridian-next` for the person, whose `meridian` is the Python one.
- **Text for a person's terminal goes through `plain.rs`**, as `Reply::new` and the tables in `listing.rs` do. The
  JSON has it as it came. A command returns its answer (`Reply`) instead of printing it, because the MCP server
  (`mcp.rs`) runs the same code, and its stdout is a protocol.
- **No text from an agent goes on the wire uncut.** A line of the protocol that is longer than 4 MiB is
  dropped whole, so `daemon/room.rs` shortens the text in a reply and names the file that has all of it.
- **A file that an agent may have named or put there is read by `files.rs` alone.** It opens the file once, never waits for a pipe, and
  asks what was opened where it is (`read_in`), if that matters. Never look at the path first: a link can lead elsewhere by
  the time you open it. A file that is replaced meanwhile is opened again, and never counts as missing: settings would fall back
  to their defaults. (On Windows opening it can itself say so for a moment.)
- **A secret goes in `secrets/`**. The daemon's key, which signs every token and every shim's
  key, is there, and only the daemon reads it (`DaemonKey`).
- **No environment is written to disk or to a log**, nor are a chat's token and proxy secret, though the answer to
  `chat.start` is journaled. An environment goes from the caller to the shim's stdin, and `[env]` only into processes
  that are being started.

## The system underneath

- **What differs between systems is in `platform/`**, and nothing outside asks which one it is on.
- **One thread per process, not one per core**, in the daemon and in the shim: a shim runs for each
  agent, so its memory counts many times.

## Tests

- **A test that kills something waits for what has been done, not for a time** (`Relay` in
  `tests/support/machines.rs`), and fails when no kill fell on a step. With fixed times, every kill on
  a slow machine comes before anything has happened. Nor may a test depend on the login session it runs in: `status`
  lists `ends_at_logout` in some and not in others.
- **A test that joins a hub passes `--no-service`**, or it makes a real service of whoever runs it, as
  `tests/service.rs` does on purpose. When a run of that was killed before it cleaned up, look for `meridian-daemon-*`
  in `systemctl --user list-unit-files`, `~/Library/LaunchAgents` or `schtasks /query`.
- **Stop and wait for the owners of files before deleting their directories.** `Home` waits for its shims before
  stopping the daemon, and `Hub` drops and waits for its child before its data directory. Both report deletion
  failures. When checking for leftovers, use an empty temp directory outside the source tree: some tests require
  directories that don't belong to any project.
