# meridian

`meridian-next`: Meridian's daemon, its shims and its command line, built beside Python Meridian. It has
its own home, `$MERIDIAN_NEXT_HOME` or `~/.meridian-next`, and never touches Python's: it reads
`MERIDIAN_HOME` only to refuse a home that is the same directory. The design pages are
`processes.md`, `state.md` and `hub.md` in `work/rust-rewrite/design/` of the docs repository (`meridian context work`).

A **shim** is the process between the daemon and one CLI, as containerd's is for a container: it starts the
CLI, holds its input and output, writes its log, and runs on when the daemon restarts. The small `meridian`
put first on a CLI's `PATH` is a launcher (`Home::launchers`), not a shim.

Below is what somebody who works elsewhere in this crate would break without noticing. What concerns one module
is said at its head: read that before you change it.

## What was promised to other builds and other programs

- **The shim's part of `wire.rs` is a promise once `meridian-next` is released**: what its stdin carries, the
  greeting, the commands and the log's lines. A shim keeps its build while daemons are replaced, so either side may be
  the older one. Add a name; never change or reuse one.
- **Only the log events in that promise may decide an outcome**, so a build can skip any other that it doesn't know. A
  CLI's shim takes the commands in `COMMANDS`, that of a server only `SERVER_COMMANDS`; check `ShimHello::commands`
  before sending any other.
- **A build refuses a start that it can't read all of**, from a program on its own machine and from another one: `NewSpawn`,
  `ChatStartRequest` and what else a start is made of have `deny_unknown_fields`, and so has every type inside them, as it doesn't reach into those. Leave out a new field there where it has no value
  (`skip_serializing_if`), or an older build refuses every start. Starts are journaled too, so raise
  `STATE_VERSION` where an older build would misread one that has the new field. Everywhere else on the wire an unknown field is skipped: what an older
  build must not overlook there needs a new operation.
- **A code belongs in `Refusal`, not only in the text** (`wire::refused_as`). A refused request is journaled in the
  thread that asked (`Daemon::note_refusal`), and for that its error has to be `PermissionDenied`, as
  `limits::refused` makes it, or one with a code.
- **`config/edit.rs` is the one place that writes to the person's `config.toml`.** Never write the file from parsed
  settings.

## Deciding and writing down

- **The daemon is one thread, and that is its lock.** Deciding and journaling may have no `await` between them, and no
  `RefCell` borrow may be held across one.
- **The shim logs that it took a command before it acts on it**, and the daemon journals `cli.authorized` before it
  sends `start`. Swapping either order lets a crash run something twice, or leaves a CLI nobody knows of.
- **One journal line is one step.** Facts that must not be seen apart go in one `record` call, with the client's
  request key. An execution's text is written to `answers/` before the line that names it.
- **A thread is marked open in the index before its journal is written**, since a start reads only those.
  `Thread::append` is the one place that writes a journal, and does both.
- **The daemon learns what a CLI did only from the log**, never from the connection, so a restarted daemon catches up
  the same way. A dropped connection means nothing. A shim holds the lock on its
  log for as long as it lives, so a free one means that it is dead.
- **`daemon/state.rs` decides and does no I/O.** What it says must follow from the journal, the log and, for a cancel,
  the journal of the thread it was asked of. `tests/state_trace.rs` holds it to that, and is the only reason the
  module is public.
- **Clients are answered once the open threads' journals are read; logs come after.** A log is read for 2 ms at a
  time, one thread's after another's (`Daemon::take_in`), because one long log would hold up everyone. Until
  `Thread::behind` is false the state is old: every request about that thread but a cancel waits (`caught_up`), and
  nothing is decided from that state (`follow_up`).
- **What follows from a change is worked out from how things stand** (`Daemon::follow_up`: assignments that end,
  cancels that are complete), never in the path that saw the change. A write can fail, and that path runs once. Only a
  process's own end is tried again by its supervisor.
- **A file is put in place with `platform::rename`**, never `fs::rename`: on Windows a virus scanner may hold it for a
  moment.
- **A private file is written whole by `transport::replace_private`** and nothing else, over a temporary file of a
  fixed name, so that a killed program leaves one such file at most. Use it only in Meridian's own directories. Beside a
  person's file, that name could be a file of theirs: `replace` and `write_beside` take a new name each time.

## What a thread is sent

- **`Daemon::next_step` is the one place that decides what a thread is given next, or that its assignment ends**, and its
  code is the order. It begins with the thread's `Opening` (`openings.rs`), which says whether and by which process
  anything can be given: look for that there, never at the assignment or the process again. What each kind puts in the
  message is in the file of its `Purpose`: `permissions.rs`, `held.rs`, `deliver.rs`. Only `converse.rs`, for what
  somebody says to it, sends anything else. A new kind goes into `Given`.
  `State::ending` says for each purpose whether one that was lost fails the assignment.
- **`Daemon::receives` is the one place that decides what becomes of a message** (`converse.rs`): held for the chat that shows the
  thread, refused with its text kept, into the open assignment, or it starts the CLI again. All that keeps a message from a
  session is decided there or in what it calls, and nothing is journaled before it has answered.
- **One function decides whether a thread is too cold to be woken** (`Daemon::holds_back`). A spawn then refuses the
  message, also while its assignment is open, and keeps only the text: nothing but `--wake --held` sends that. Only a chat
  has messages held for it that go by themselves, for `HELD_DAYS`: that they have expired follows from when they were
  journaled, and isn't journaled itself. A cold spawn isn't ended for that: it would lose the reports that it
  waits for.
- **Who carries a session's work on is told to whoever sends it a message that it doesn't take** (`daemon/successors.rs`), and written
  nowhere. While one of them is open, a cold chat refuses too: its person may have left it for good. A fork doesn't count for
  that, as it was told that the work stays with its parent. `--wake` means this very session, so nobody else's work keeps it from that.
  To name them never fails a message or loses its answer, whatever is wrong with their projects or journals: that is logged.
- **Never offer a command that has two sessions do the same work** (`sent.rs`). While a successor is open, nothing says how the addressed
  one is continued, and with several no `command` in the JSON picks one. The sender's machine may be the one that knows of a successor, so
  a refusal has that advice in its field `how`, apart from the `message`, and whoever shows it leaves it out. A message that is held or
  sent is on its way: then successors are only named, with no command. A spawn below any session of the chain only helped it, so it is
  never named.
- **A state is made for a reader** (`requests::Reader`), and `Daemon::describe` is the only way to one that is shown.
  Text that hasn't arrived, held or sent, is in it only for those who may read it (`withhold`). `stands` has all of it.
  For another reader, make the state again.
- **What runs below a thread, what it is owed, and what keeps its assignment open are three questions**
  (`running_below`, `all_owed_to`, `holds_of`). A report is owed from the message that asked for it, also when another
  thread has adopted the spawn since. So never cancel a spawn because a report of it is owed.
- **What became of a report is in the journal of the thread that is owed it** (`receipts.rs`), never in the spawn's. An
  intent names its reports before anything is sent. Its text is fixed then: don't rebuild it from how things stand
  later. A resend is a new intent.
- **An offer to a person's chat is an intent too, and also carries held messages and permission requests**
  (`offers.rs`). It belongs to the conversation that is owed them, whichever process shows that. Only the chat's client,
  or the end of the process that took it, says what became of it: no clock does. `specs/chat_delivery.qnt` is its model.
- **While a client is asked what became of an offer, no report that was in it is offered again** (`Daemon::in_question`): the
  proof may be about to come. Only an open `spawn wait` gets it then, as its agent asked for it.
- **Whether a chat takes something now, and why not, is `Daemon::held_up`.** Everything that shows or refuses it asks that.
  A chat works, is free, or waits for its person, whose next prompt alone opens it (`ChatWord::Waits`): after an Esc, an
  error or a "no", and before their first prompt since it was opened. So `--wake` can't promise a turn there.
- **A chat has no assignment, and is given something only while its client says that it can be** (`chats.rs`: `Ready`, or
  the person's `Prompt`). Which conversation is meant follows from what the TUI last reported to show, never from the
  client's word. An offer is journaled before it is sent, and has to fit into `deliver::LONGEST` with its mark.
- **Whether a message is for a chat is asked of the screens** (`Daemon::shown_in`), never of the thread's kind: a person
  can open a spawn's conversation in a chat. It is then journaled as held, whatever the chat does at that moment, and
  `follow_up` alone gives it.
- **`follow_up` runs after every change**, so it may cost only what is still open: `Index::owed_to` keeps the reports that
  aren't over in memory, and reads the others once.
- **A message has arrived once it is saved** (`Message::is_saved`), and not when an execution begins with it.
- **An open `spawn wait` goes first** (`waits.rs`). It claims its reports before its first `await`, journals them before
  it answers, and counts them as given once the client says `Printed`. A command that prints reports calls
  `Reply::confirm` when it is done, or they are sent again.
- **Only an agent that could do a thing itself unasked allows it for its spawn** (`permissions::may_allow`,
  `Harness::may_hold_back`), in every process that has its conversation: another chat can open that, with other limits.
  That a CLI never asks doesn't show this: it may refuse instead.
- **What only a person may answer is shown to them in their chat, and never told to an agent** (`Daemon::ask_persons`): at the
  highest conversation above the spawn that a chat with a client shows. It isn't an offer, so it isn't journaled and nobody proves
  that it arrived. The client gets all that is open each time that this changes (`ChatAnswer::Permissions`), and
  what it was told holds as long as its connection. On what a request says of itself see `Harness::asked_fields`.
- **A text that gives a command calls the program by `Audience::program`**: `meridian` for an agent of ours, whose `PATH`
  has it by that name, and `meridian-next` for the person, whose `meridian` is the Python one.
- **Whether a thread is cold comes from `State::cold_at`**, never from `is_warm_or_live`: a process that runs and does
  nothing keeps no cache warm. Every execution's end writes `idle.marked`, at the time of the log's line. A chat's client says when
  its turn ended, and that writes it.

## Where an agent works, and where its CLI starts

- **A thread records three paths**: `project_root`, absent outside of any project; `task_dir`, where its agent works; and
  `cwd`, where its CLI's process starts. In a project `cwd` is the root, for a linked worktree the main checkout. There
  the CLIs find what Mars lays, and no worktree or other repository gets its hooks run by being a start directory.
- **Ask which of the two a new piece of code means.** Limits, lists, and what a spawn gets by default go by `task_dir`.
  Only what the CLI itself looks up goes by `cwd`: its skills, hooks, trust and saved sessions.
- **`choose_cwd` in `places.rs` alone picks `cwd`, once, for a new thread.** Whatever goes on with a thread or forks it takes
  the thread's own `Places`: most CLIs find a session only from the directory it began in. Threads from before `cwd` and
  `task_dir` were two have one directory for both, and stay there.
- **An agent's own shell stands in `cwd`, so its directory never says where the agent works.** A request carries it as
  `caller_dir`. `Daemon::base` says which project an agent is in and where what it starts works by default, and
  `Daemon::placed` adds what the request names. The project never follows from `--task-dir`. The one exception is a start
  from another machine that names a directory, as nothing else says there which project is meant.
- **Whoever told an agent where it works says where its children go, and `Daemon::told_by` alone says who that is.** For
  Claude, Pi and `agy` it is the process, which is told once for all of its conversations. For a chat with a server (Codex, OpenCode) it is the conversation's
  own thread, whichever TUI shows it, as its history keeps what it was told first. Limits are always the process's, so a child
  may be refused where the agent works.
- **Who tells such a conversation is decided once, before it opens** (`Daemon::chat_instructions`), from the ID that the
  request goes on with: the thread that has it, or else the TUI's own. The places are checked as for `--continue`. The log
  says the decision with the conversation (`told_by`), and `Daemon::visit` records that thread's recipe. Decide nothing by
  what the CLI answers: by then the agent has its text. OpenCode opens one without a request, so there it is the first that has the
  agent do something, which waits (`shim/opencode.rs`).
- **Only a start that is made for a conversation changes what it goes by** (`goes_on_by` in `callers.rs`): `--continue`, `attach --tui` or a spawn's next
  process. A TUI that was started to show it gives it that launch's recipe, though its thread's last one is older. One that comes to it by `/resume` gives it its
  own thread's, with the instructions that it is known to hold. Never read `State::process`'s recipe for this yourself: what `attach --tui` gave isn't in there.
- **A conversation there that no thread has goes by the TUI that opens it first**, for its text and its children. Its
  history gets that text, as it may tell of another directory: a copy made by `codex fork`, a session of a bare `opencode`, or the chat of another
  Meridian home. If this TUI's agent is told nothing, the history gets that. Limit: where two TUIs open the same one at the
  same moment, each tells it its own, and the journal has the one whose log was read last, which may not be the last in
  the history.
- **Limit: a Codex that is frozen for longer than `ASK_LIMIT` may still write the text that nobody waits for any more.** If
  the session went on elsewhere meanwhile, that older text is then the last one in its history, and the journal doesn't know.
- **Limit: a chat's proxy from an older build gives no changed instructions** until its window is started again. Nothing is
  recorded as held then, so that start gives them.
- **Limit: a Claude conversation that `/resume` opens in another chat's window has its own first text**, while its children
  go by the window's directory. A window that was started with changed instructions tells it the same as its own agent,
  and Claude's hook then tells the person how to open it with those of its own (`Daemon::goes_by_another`).
- **`places.rs` alone looks at such a directory.** A saved one that is gone, or that now leads somewhere else, is refused:
  never follow it, as the agent was told of the old one. So a path stays a `Place`, saved or named just now, until it is
  looked at for the last time. Don't take the bare path out before that, and don't look at one that the request doesn't use.
- **A session's `MERIDIAN_PROJECT_DIR` is its `project_root`** (`child_environment`), for a command that works without the daemon and
  runs outside of any project. An agent can change it, so the daemon never asks for it, but of a Python session.
- **An agent whose two directories differ is told so** (`Places::instructions`). The text is kept in `inputs/`, so that a fork
  gets the same bytes. It names the instruction files of the task directory and doesn't quote them: in a worktree the CLI
  has mostly loaded the same file from the main checkout, and a quote would leave out imports and rules.
- **Each thread has a directory for a CLI that reads its instructions only from files**, `threads/<handle>/instructions`
  (`LaunchRequest::own_dir`, given by the shim). The engine replaces what is in it at every launch, so keep nothing there.

## What a conversation goes by

- **Which instructions a conversation has is journaled with its thread** (`State::instructions_held`, by the name in
  `inputs/`), and `State::may_lack` alone says from that whether the next process has to give them anew. Unknown counts
  as lacking, so a kill between giving them and the record gives them twice and never not at all. Older journals say it too: it
  follows from their recipes.
- **To have none is known like any other text**, under an empty name (`Recipe::instructions`), and an agent is told when its
  instructions are taken away. Never take an absent name for that: it means that nobody knows.
- **Only the start of a thread's first conversation says what that holds.** Any other start may fail, or go on with one that
  has another text, so it counts once the CLI said it. A CLI's log says it with the name that was sent
  (`HarnessEvent::InstructionsHeld`): the recipe may be another by the time the log is read.
- **How a CLI is given them is the adapter's** (`NewInstructions`). The daemon names no CLI for it, and sets
  `LaunchRequest::instructions_changed` only where they are lacking: a session that changed nothing starts as ever and keeps
  its cache. So a text that is made for a launch must be the same each time: no date, number or path that changes.
- **A CLI is asked for its version only where the option for it may be needed** (`Launching::may_lack`).
  One that is too old, or doesn't say, starts without it, and whoever asked is told that the old ones may stay. Decide and
  ask about the recipe that is started, never the one before it.

- **Nothing starts a CLI but by a `Cleared`, and `Daemon::clear` alone makes one** (`daemon/clearance.rs`), so what was asked
  of a CLI is about the recipe and the environment that start. What decides about a launch goes there, and not into one
  of the ways to begin one. Each of them only says how to look at what is asked for, and what it goes on from (`Before`), and writes nothing
  before it has a `Cleared`: a recipe's texts come with it (`Texts`).

## Forks

- **New and forked spawns begin on one path** (`Daemon::begin`). A fork differs in what it is given (`daemon/fork.rs`):
  its parent's recipe, `Recipe::fork`, and a note ahead of its task. A request holds a new spawn, a continued one or a
  fork as a variant of `SpawnFrom`, each with only the fields that it allows, so it can't give a fork another recipe.
- **A fork is held to its parent's limits by what `spawn --continue` uses** (`Places::must_be_there`, `Limits::and`).
  Don't work out permissions in `fork.rs` itself.
- **A fork takes its parent's `Recipe` whole**, so a field that you add to `Recipe` is frozen with it. Whatever changes
  the beginning of the prompt loses the provider's cache, and with it what a fork is for. So all that is the fork's own
  goes into its first message, and an option that would change that beginning is refused (`FIXED_IN_A_FORK`).
- **Until `Recipe::resume` is set, a fork has no conversation**, and its thread's native ID is empty: never put the
  parent's there. From the first `native.bound` on, `resume` wins over `fork`.
- **`Daemon::fork` awaits nothing after its last look at the parent** (`to_copy`), so nothing changes between that and the
  fork's journal: whether the caller may copy the thread, its recipe, and whether it is in a tool call (`Execution::tools`).

## Sessions that start from earlier ones

`--from` starts a new thread that is told where earlier ones stand (`daemon/from.rs`). It copies nothing of a conversation; a fork
does that.

- **What it is told of a source is what `spawn show` answers anyone who asks**, so it learns nothing that its caller couldn't ask
  for. Whatever you add to `Source::account` has to pass that. Never add a text of a turn, a message that hasn't arrived, or a
  path below `state/`. So the state is made for a `Reader::Successor`, and another machine makes it for a reader who isn't there
  (`Rest::of`). All that is taken from a source goes through `harmless` or `one_line`, or it could end the block.
- **Only what was chosen for the first source is taken over** (`State::chosen`), and only on this machine and in one project. What
  a spawn or a chat then starts with is settled in one place (`Daemon::settle`). A recipe therefore says what was chosen:
  `harness_chosen`, `model_override`. An agent in it always was. `recipe.model` doesn't say it: that may come from a profile. A new
  option of a launch goes into the recipe, `Chosen` and `Inherited`.
- **Limits, `--program` and `--arg` are never taken over.** Those are the caller's, as for any new thread. Nor are `--skills`: they are
  for the one session that they were named for.
- **With an agent or skills, Mars decides what of it is used**, and what it skipped isn't recorded as chosen (`Profile::inherited`).
- **A chat gets its account as a held message** (`HeldMessage::handoff`), with its person's first prompt if that comes within
  `HELD_DAYS`: a later one would be misled by it. A spawn gets it ahead of its task.
- **Every directory outside of a project has the same project ID, so equal IDs don't mean one project.** Ask `Project::is_of`
  whether a thread belongs to it, or `Project::shared_id` for one on another machine.
- **What a session came from is written on it alone**: `from_threads`, `forked_from`, and `moved_from` for one that its person went on
  in, as with `/clear`. The other way round is the index's table `successors`. A chat that shows a spawn's conversation isn't its
  successor.
- **`moved_from` needs the CLI's word that the conversation begins** (`ReportConversation::begins`). A person who goes to an older one with
  `/resume` does other work there, also when Meridian has never seen it. So whatever tells of a new CLI's conversations has
  to tell the two apart, and says nothing where it can't.

## Who may do what

- **Who asks is settled in `daemon/callers.rs`, and what they may do in `daemon/requests.rs` and `converse.rs` with `limits.rs`**, after
  the request's last `await` and before anything is journaled: a cancel, or a link that leads elsewhere, makes an
  earlier answer old. A bad token is refused, never taken for the owner. A Python session inside one of our processes
  shows its own identity and that process's token, and gets the narrower rights of the two.
- **No token means the person only where the system doesn't show an agent behind the caller**
  (`Daemon::must_show_token`, once for each connection, before anything else). A caller below one of our CLIs is refused
  with the code `token_missing`, and so is a Python session there that shows only its own identity. Who works at a
  terminal there is a person and passes, and so does what has detached itself, such as a tmux server that an agent
  started. Look at a new CLI's tools for this: if it opens their terminals through a helper process with a session of
  its own, what runs there passes for a person. Commands that ask no daemon, `hub serve`'s own among them, see only the
  environment.
- **An operation is a variant of `ClientRequest` and a row in `registry.rs`.** The row says who may ask, also with
  `--force` and from another machine, and `Daemon::permit` holds the caller to it right before the operation acts:
  don't check that again in a handler, which adds only what follows from the limits of a running process. That is
  `may_control` for everything done to a spawn, whichever machine runs it.
- **After an `await` ask again who asks and what they may do**: `identify_again`, or `admit` where a local caller
  needs no second look. Trust and `[hub]`, with what it lets other machines do, may have changed.
- **A message from an agent is marked with its sender** (`Caller::introduction`). Nothing else tells an agent that it
  isn't its user speaking.
- **Only a limited agent is held to its grants and its network** (`Caller::is_limited`: a sandbox of `workspace-write` or
  less). In a wider one its shell does all that the user can, so a check there would only be in its way.
- **An agent starts spawns only where its profile or its skills say so** (`mars::gives_spawns`, the rule of the released Meridian). What they
  say is in `Recipe::cap`, with the sandbox and the network of the profile. A thread with no profile may spawn, unlike in the
  released Meridian.
- **What the caller gave and what the profile allows are kept apart, and only `Recipe::limits` puts the two together.** `Recipe::given` and
  `State::granted` never have the cap in them. So a profile that is read anew (`config reload --force`, which is the owner's alone)
  can allow more than the one before, as a new session would get, and never more than the caller gave.
- **An agent that a build before the cap started is held to the limits of its last process** (`Recipe::with_cap`), and so may start spawns
  until its profile is read anew.
- **A limited agent says what is to be done and never how it is run.** It names no program and no argument
  (`Caller::may_say_how`), and nothing that it starts, wakes or has asked, Mars included, gets its environment: take that from
  `Environment::of`, never from the request. Each of the three would run what it likes outside of its sandbox. A new field
  that decides how something runs goes into `NewSpawn::how`, or `ClientRequest::how` for what isn't a new spawn: this
  machine's requests and another one's (`Daemon::starter`) are both held to these.
- **A limited agent's note wakes no thread of others that may do more than it** (`Caller::may_rouse`): that would work by its words and with
  all of its own rights. It is held for the user, `--wake` or not. One that runs gets it, since a spawn has to answer its parent.
- **A login shell and Mars run only for what isn't refused already** (`Daemon::may_begin`, `Daemon::woken`). Both are asked
  again after them, since an answer from before an `await` is old.
- **What an agent can write decides nothing about its rights.** Its project is the one its thread was started in
  (`Daemon::base`), never what the files around its directory say. What only narrows (`[spawn]`) counts from
  the project's files for everyone, and so do `[timeouts]`; the `[context]` of a limited one comes from the user's
  alone. `[workspace.*]`, which the owner's own next launch would obey, is never
  read from `meridian.toml` (`UserAndLocal` in `config/schema.rs`): a sandboxed agent can write that.
- **`[env]` of `meridian.toml` counts only as its owner has said yes to it** (`Agreed` in `config/schema.rs`), in every project, since a clone
  brings one too, and no list of harmless variables is ever complete. The config layer reads it into `CompiledConfig::project_env` and nowhere
  else, and `Daemon::configuration` alone merges it, by the record of `daemon/confirmed.rs`. So get a project's configuration from
  `Daemon::configuration`, never from `ConfigStore`.
- **A start asks its owner where it would refuse or go without, and nothing foresees that** (`unanswered` in `daemon/confirmed.rs`): `confirmed_for_mars`,
  `check_project` and `Daemon::clear`. The error becomes a question about that one part of that one place (`ask_instead`), and the client
  makes the same request again after the answer. **So nothing lasting may be done before the start is past these checks**: no line in a journal, no
  handle, no request key. The place that an answer about `mars.toml` is kept under is worked out in `mars_place` alone, for the start and for `config confirm`. **A value of any of the three goes into `PartReview` and into no error, warning or log.**
- **A command that asks no daemon and isn't for the agent's `meridian` tool stays out of `command.rs`**, as `mars_command.rs` does: whatever
  that parses, the tool runs outside of the agent's sandbox.
- **Configuration comes from `Daemon::project_for`, or `Daemon::project_of` for a thread.** Take it once for each
  request, and never keep it across one: that is how a setting applies live. The caller's `MERIDIAN_*` variables go on
  top for that request alone (`Project::with_variables`).
- **A setting that holds a secret says so in its row of `KEY_CATALOG`** (`secret`), or `config show` gives it to every
  agent.

## What must not get out

- **A secret goes in `secrets/`**, which every sandbox closes. The daemon's key, which signs every token and every shim's
  key, is there, and only the daemon reads it (`DaemonKey`).
- **No environment is written to disk or to a log**, nor are a chat's token and proxy secret, though the answer to
  `chat.begin` is journaled. An environment goes from the caller to the shim's stdin, and `[env]` only into processes
  that are being started.
- **An enrollment token stays on the machine that enrolls.** Never send it or suggest it as an argument, and print it
  only in `token create`.
- **No text from an agent goes on the wire uncut.** A line of the protocol that is longer than 4 MiB is
  dropped whole, so `daemon/room.rs` shortens the text in a reply and names the file that has all of it.
- **A limited agent can't read `state/`, and nobody on another machine can, so no text for them names a file there** (`Rest`): what a limited
  agent is told by itself names the command that shows it, and an answer to that command has the text in it. Where that has no more
  room either, neither names anything.
- **A file that an agent may have named or put there is read by `files.rs` alone.** It opens the file once, never waits for a pipe, and
  asks what was opened where it is (`read_where`), if that matters. Never look at the path first: a link can lead elsewhere by
  the time you open it. A file that is replaced meanwhile is opened again, and never counts as missing: settings would fall back
  to their defaults. (On Windows opening it can itself say so for a moment.) What the
  `meridian` tool is told to read goes through `read_for_agent`, since that program isn't in the agent's sandbox.
- **Text for a person's terminal goes through `plain.rs`**, as `Reply::new` and the tables in `listing.rs` do. The
  JSON has it as it came. `command.rs` returns its answer instead of printing it, because the MCP server
  (`mcp.rs`) runs the same code, and its stdout is a protocol.

## What a sandboxed agent may touch

An agent in `workspace-write` or `read-only` is a limited one. `sandbox.rs` and `git.rs` make a policy of its grants (`Limits`),
and its CLI's own sandbox holds it to that.

- **Its launch is planned twice, by the same `Confinement::plan`**: by the daemon before anything is on disk (`Daemon::clear`), so that whoever
  asks hears what doesn't hold, and by the shim for the CLI that starts (`shim.rs`, `plan`), which refuses by itself if things have changed.
  The policy in between is journaled and sent, and **what signs the user in never is**: `UserSetup` stays in the program that read it.
- **A limited caller's agent starts only where the policy is shown to hold, and an owner's in any case, with what doesn't said in
  `warnings`** (`Confinement::must_hold`). That stays so when the owner sends the thread a message, until they take it over with `--continue`.
- **A shim that doesn't say `CONFINES` in its hello never gets a limited CLI started** (`serve_shim`): a build that doesn't know the policy
  skips the field.
- **Its shell can't open the daemon's socket**, since a caller without a token is the owner. It asks through the MCP server that the policy
  names, which its CLI starts outside of the sandbox. So what that server or the daemon does for it is up to `limits.rs`, and no sandbox.
- **Its temporary directory is named by its launch's key** (`sandbox/temporary.rs`), so a daemon that starts knows which were left and deletes
  them. Nothing else may be made in `/tmp` for an agent, or it has to be found again the same way.
- **Grants say where an agent may work, and the policy what its CLI's sandbox is told** (`Confinement::new`). Whoever
  starts a CLI calls `Confinement::plan` with the request that it runs, and takes the plan from there: a report from
  `plan_launch` with a policy of your own would be about another launch. It refuses where the CLI doesn't hold what
  `Bounds::must_hold` names, and says the rest in `warnings`.
- **Two policies that are right can be wrong together.** On Linux a Codex writes wherever a link leads that another agent
  put in the place of one of its roots. `Confinement::can_lead_astray` says so for two of them: ask it both ways before a launch,
  against every agent that runs.
- **What works in a linked worktree may also read the main checkout** (`grants_around` in `limits.rs`): git's own files are there, and
  without that grant nobody could commit, nor give its child what it needs to.
- **A sandbox without a word about the network has none**, also under a caller that has one (`network_of` in `daemon/launch.rs`). What a profile names
  only narrows what the caller has.
- **An agent may be given less than its caller has, never more**: `Grants::and` narrows, and `covers` is defined by it.
  `Limits::new` makes every grant one to read where the sandbox only reads, so nothing else has to.
- **A new file in the home is closed to agents by itself.** To open one, name it in `OPEN` in `sandbox.rs`, with the
  reason. No grant may lie in a closed directory, since neither Claude nor Codex can reliably open one inside it.
- **A secret that is a file by itself isn't safe on Linux**, `config.toml` among them: once it is replaced, a command
  that already runs can read the new one. In `secrets/` it is.
- **What a CLI runs or obeys is named by its adapter** (`Harness::project_files`), and Meridian's own files by `UNTRACKED` in
  `config/load.rs`. Never list one here. `meridian.toml` and `mars.toml` stay open, since agents work on them for their owner. What
  a launch takes from them counts only as the owner has confirmed it (`daemon/confirmed.rs`).
- **Whatever a launch takes from a place that an agent can write is held by something, or has a reason not to be**:
  [.context/launch-inputs.md](.context/launch-inputs.md) lists all of it. Read it before a launch reads something new, or a project may set
  something new. `whatever_a_project_sets_is_judged_by_what_an_agent_could_do_with_it` in `tests/config.rs` fails for a key nobody has judged.
- **What skills bring along is Mars's to say, and its text is passed on as it is** (`prompt_surface.system_instruction` has the skills in it
  already). A recipe has them as they were asked for (`Recipe::skills`), so that Mars says it anew when a thread is built again.
- **Mars is asked by `Daemon::ask_mars` alone** (`daemon/launch.rs`), for an agent and for skills alike. It compares what Mars reads with what the owner has
  confirmed. `ONLY_AT_A_SYNC` in `mars_settings.rs` names what needs no confirming. When Mars reads something else at a launch, change that list.
- **A `meridian.local.toml` that git tracks is ignored whole** (`git::tracks`, asked by `config/load.rs`): a clone brought it. That is the one
  place where git is run, without what the repository's settings would have it run. Git's answer isn't among what is watched
  for changes, so a new one counts from the next `config reload`.
- **Ask `git::Kind` what a directory is to git, never whether there is a `.git`**: an empty one is what holds the place for an
  agent, or what a killed launch left. `git::Signs` has git's whole rule.
- **No agent, nor several together, may make a repository of a root** (`Making::keep_from_becoming_a_repository`): git would run what
  its settings name at the owner's next `git status`. Before you change what is kept there, read git's rule and not the attack that you
  know. `root_is_never_a_repository_of_the_agents` in `tests/confinement.rs` asks the real git about every state that agents can
  bring about, by the policies that they are given: add a new sign to its lists.
- **No agent writes where the user's own programs keep their settings, nor around that**, so none is given the home or
  `~/.config` to write (`users_places` in the engine's `setup.rs`). Claude, for one, takes `env` from `~/.claude.json` whatever
  settings are left out. `plan` refuses such a grant instead of closing each file, since no ordinary work needs one. A worktree there
  is a checkout like any other, if its repository has it (`is_inside`): Codex's app makes them in `~/.codex`.
- **What an agent can write is never proof.** A `.git` file opens a repository only if that repository has the worktree
  at this place, and the agent was given it (`Making::open_worktree`).
- **After a change to a policy, or an update of a CLI, run `tests/live_confinement.rs` and `tests/live_limited.rs`** on Linux
  and macOS. They run the real CLIs on a scripted model: the first by the policy alone, the second through `meridian-next`. The second
  asks the real `mars` too: the one on `PATH`, or the one that `LIVE_MARS` names.

What it doesn't hold, and a person has to be told (`docs/sandboxing.md` does, with what is refused and what to do then, so a change
to either belongs there too):

- **Claude commits nothing in any linked worktree**, since the main checkout with its `.git` can only be read, and in one inside the main
  checkout (`trees/x`, `.claude/worktrees/x`) it writes nothing at all. The report says `Partial`: a limited agent's is refused, and an
  owner's starts with a warning.
- Hooks in the tree, by `core.hooksPath`: git runs them at the owner's next commit, and they are files like any other.
- A launcher that goes by a file in the project, as asdf does by `.tool-versions`: whoever writes that file chooses which program
  is run for `claude` or `git`, outside of the sandbox too.
- A git whose environment has `GIT_COMMON_DIR` or `GIT_OBJECT_DIRECTORY` for good. The first decides for every repository where its settings
  are. With the second git doesn't ask for `objects`, so where the owner has a directory `refs` at the root, two agents can make a
  repository of it.
- A link that the agent puts in `.git/logs`: the owner's next commit adds its line to the file that it leads to.
- A protected name deeper down, or a repository that the agent makes there (`../meridian-engine/.context/clis.md`).
- What the user runs from elsewhere: a directory on their `PATH`, or a file that their `.bashrc` or a CLI's settings name. A
  link in the place of such a file is followed, one inside `~/.claude` isn't.
- **`git clean` in a checkout where a sandboxed agent works**, on Linux: what holds the place of a missing file is on the disk, and is
  deleted. A command that runs then can make what was kept, such as a repository at the root (`-fdx`) or `.codex` (`-fd`). The next
  command finds it closed again.
- What the CLIs give their model to read, such as `AGENTS.md`: another agent's instructions can be written.
- A file that first appears in Python Meridian's home, or in this one's beside `OPEN`, while an agent runs: it can be read
  until the next launch.

## Chats

- **A chat's client may never cost the person anything**: their prompt waits less than 500 ms for it, their draft is left alone,
  no turn begins after an error, nor after an interrupt or a "no" but in `agy`, and when it breaks the CLI goes on without it. In Claude and Pi the client is
  Meridian's plugin; for a CLI with a server behind it, which is Codex or OpenCode, it is the server's shim (`shim/client.rs`). For `agy`,
  which has neither, it is `meridian-next chat` itself (`chat/agy/client.rs`), with the same client. **Which of the three a CLI has is said once**,
  in `HarnessCapabilities::chat_client`, and the daemon hears nobody else for that chat, whatever they can prove (`Daemon::chat_of_shim`,
  `Daemon::own_tui`).
- **OpenCode takes a turn of ours in beside the person's**, where Codex refuses it. So all of the person's requests to a conversation pass
  its `Gate` (engine, `tui/opencode/gate.rs`): no turn of ours begins while one of them is unanswered, and they wait while OpenCode owes the
  answer to a post that may begin one. It goes by requests and answers. Events come too late for that.
- **What the person sends to an OpenCode conversation passes in the order in which it came, and waits for half a second in all** (`Client::let_in`).
  It comes to the gate once its whole body is here: an Esc once waited for good behind a prompt that was still being sent. From then on one deadline counts
  for all that it waits for, so never give a step in there a limit of its own. A prompt is held up while something is to go along with it, and whatever comes
  behind it ends that: an Esc once overtook the prompt, which then began a turn after it. Only the answer to a prompt or a `/command` is
  waited for, as an Esc needs its turn, also if that was sent before the Esc came. Never wait for any other: a `!command` is answered only at its end.
- **A prompt on its way to OpenCode has an owner** (`Theirs` in `shim/opencode/client.rs`), which tells the chat if OpenCode doesn't take it, however that
  comes. Without that the chat counted as running for good.
- **After a post without an answer that may begin a turn, an OpenCode chat starts nothing by itself until it has a new server** (`Talk::lost_one`):
  OpenCode may begin that turn at any time. Reports go along with the person's prompts then, and `live` and `spawn show` say so. One that only
  went along with a prompt begins nothing, so it changes nothing.
- **What runs in an OpenCode server the shim reads from a stream of events of its own** (`Link::listen`), from before the first TUI until the server ends. A
  TUI's stream only passes: one that read slowly and then closed once hid that a turn ran, and the conversation was opened a second time beside
  it. While the shim's own is broken off, `activity.known` says so in its log, and `must_be_free` refuses whatever may be at work there.
- **In an `agy` chat a message without content begins the turn, and its hook puts the text in** (`Client::wake`, engine `tui/agy/talk.rs`). The text
  can't be in the message: whether the person has written or gone elsewhere meanwhile is known only once the hook asks. Until then the text is held in
  memory, the next call of the model there takes it, whoever began that turn, and every other way out proves that it didn't arrive.
  A long text goes in as parts. Its last line names it and is what is looked for, so no cut goes through that.
- **What `agy` has saved says how a turn ended, whether the person's prompt was in it and what became of a report** (`chat/agy/saved.rs`), never what the
  hook was told or that it printed something. **The hook and the look each second read the same (`Talk::look`), and `Talk` hears of every turn since the last
  that it was told of, in their order.** Whoever takes only the newest forgets that the one before failed. **Each kind of row counts by itself**: where only
  the texts can't be read, the turn has ended all the same, its report is unknown, and nothing is given until all can be read again. An `agy` that went on after a kill asked the hook before
  it saved the prompt, so the prompt is looked for once more at the end of the turn; without that the chat waited for a person who was there.
- **A turn whose hook nobody answered counts like any other, by its end** (`Talk::looks`). Meridian's program may start late or stand still, and `agy` goes on
  without it. So the client looks at rest too. It once looked only while it knew of a turn, and a report then waited for a person who had written. **A call
  counts only while its hook still waits, asked after the database was read** (`waits` in `chat/agy/client.rs`): later the turn may be over in what was read, and
  would be taken for one that runs.
- **What counts begins where it is known who had the turns** (`Talk::show`). The conversation that `agy` was started with counts from what was read before the launch (`Talk::goes_on`). One of which nothing
  is saved when it is first seen, as after `/clear`, counts from its first turn, and so does one in which none has ended by the first look. Every other one counts from that look on. Don't take a file that is newer than the
  launch for a conversation of this `agy`: another one may have made it, and then a turn of ours began where the person had written nothing. Limit: a turn that is over before the first look, in a conversation
  that `agy` wasn't started with, isn't known of, the first of a new chat too. The looks come each 250 ms until the first conversation is known and each second later, and a turn with a real model takes
  longer. So the client has to stand still for that, and the chat then waits for the person and says so.
- **It reads each second until neither the question nor what is saved has changed for ten, and again once it does** (`saved::stamp`: size and time of `<id>.db-wal`, or of the database where that is
  gone). It goes on reading while the last read of all failed, whoever made it
  (`Talk::is_unreadable`), as files that can be read again don't change by that. So an idle chat costs a few microseconds a second, and nothing hides in a database that `agy` has closed. The ten seconds have to stay: SQLite writes to the log, waits for the disk
  and only then shows that to whoever reads. A look in between has the new stamp and the old state, and a chat that never looked again hung. `-shm` would tell exactly, but to open and close it in
  this process takes away the locks of a connection that is open there, and a probe that did so crashed.
- **All reads go through `saved::read`, which leaves no file in the person's home.** A plain connection to a database that nobody has open makes two beside it that it can't remove, so it is opened as
  `immutable=1`. While the log is there the database's own time doesn't count, as `agy` changes that too when it closes one, and a look came right then. And SQLite isn't let wait for a lock: it would
  wait until the database is closed, and then make the two. Limit: if `agy` closes it at the instant of a read, which takes a person who quits during a turn or within ten seconds after it, they
  stay until it opens that conversation again. To take them away we would have to open the person's database for writing, which can hold up an `agy` that opens it then.
- **What is saved is read once more right before `agy` is sent a message** (`Talk::may_begin`): none is sent after an error, during the person's prompt or where nothing can
  be read. Limit: a turn that fails between that and the message is followed by an empty one of ours, whose hook gives it nothing.
- **What a chat lacks is worked out in one place from all that it could lack** (`Client::lack`), as good news of one thing once hid that another was missing.
- **What `agy` didn't take waits for the person's prompt** (`Talk::settle_open`), as the next try would go the same way. An Esc doesn't: the next report comes by
  itself and says that the stopped work stays stopped.
- **The way to wake `agy` is known to `meridian-next chat` alone** (`chat/agy/way.rs`), and never on disk, in a log, an argument or the daemon. On Linux `agy`
  tells nobody its token, so it gets one at its start, in the environment, in the place of any that the person has there. Elsewhere it writes its own into a
  file, and would write ours too, so there it is read from that. `command.rs::environment` leaves all of these variables out of whatever it hands on.
  It doesn't go by `for_itself`, which would lay a hash of the token beside it for all that `agy` runs.
- **Whoever connects to the hook's socket gets what is held for the conversation on the screen, once, and proves nothing by it.** The report then waits for the
  person's next prompt. The same user's programs can connect, a sandboxed agent's shell too, as they can to the daemon's socket, which already gives them any
  spawn's report. A shell in `agy`'s sandbox reaches neither the token nor `agy`'s server.
- **A chat's client whose CLI has no shim starts the daemon itself** (`shim/client.rs::start_alone`). Without that a report whose daemon was killed waited until
  somebody's command brought the next one.
- **The client's rules are written twice, and one list of cases holds both to them**: `chat.ts` in the engine's `clients/`, as a plugin
  runs in the CLI, and `shim/chat.rs`. Change both, and add the case to `clients/cases.json`. `cargo xtask check-clients` also plays
  2000 made-up orders of events in both.
- **That a chat takes nothing of ours, and that it does again, is told when it changes, whatever goes on** (`Chat::set_lack`, `Waits` with `only_why`).
  It depends on no turn, and an `agy` whose ends of turns can't be read never says that one is over: while it was told only at rest, `spawn show` promised
  reports for good. Whether a turn runs there may be unknown, so `Waits` without `since_ms` claims no rest, and `live` says "open". What else a chat lacks
  is told at rest: until then its person's next prompt brings everything, as `spawn show` says. `chat.ts` has no such word, as a plugin is told of turns
  by its CLI, which also puts the text in.
- **Whatever changes how a chat stands names its conversation, and does nothing for one that isn't on the screen** (`Chat`, and
  `News` of `tui/codex/talk.rs`): a late answer in one conversation once stopped the reports of another.
- **What a plugin submits is a line without content**, and the text goes in when the CLI stores the row: look at `insert` before you
  give a text to a CLI any earlier. Codex needs none of that: it refuses a turn of ours while another runs, so the text is in the request.
- **The shim's client stays for as long as the server does**, over every connection of the TUI's and every daemon: only the server's end
  proves that nothing more is written. So it looks into the thread's file once more before `server.ended` goes into the log. A server
  that couldn't be ended may still write, so then the client says only what it found (`Client::leave`).
- **The daemon asks what became of an offer as soon as a client connects**, which is before Codex's TUI has opened the conversation that it
  goes on with. The client looks once that is open: "unknown" at once would give a report twice that is in the file.
- **In Codex the person is asked to approve in every turn**, also in one that a report began; a "no" stops reports until their
  next prompt.
- **Limit: a message that goes along with the first prompt of a new Codex conversation is listed as one that may have arrived, if the
  server is killed before the thread has a file**, and waits for somebody to send it again (`held.rs`). A file that isn't found proves
  nothing, wherever it is looked for.
- **What a client shows of permissions fits the conversation on the screen**: the daemon's answer names it, and may come after the
  person has gone to another one.
- **What a plugin shows the person** (`Cli.show`) **is in no conversation, stays until it is taken away, and takes no key.** It gets
  text without control characters and decides nothing but the look and the person's own time of day. Codex has no such place: there a
  request is shown once, as an item that only the TUI hears of (`Talk::notice`), and it scrolls away. In OpenCode it is a box in the
  corner, put into the TUI's events, which the person can close.
- **Which row or turn is Meridian's a plugin knows by where it came from, never by its text.** A person may quote our line, and
  such a prompt was once taken for ours and swallowed.
- **A client says `not_arrived` only after a look that would have found the last write of whoever had the offer.** What a CLI
  has in memory is what it loaded, so read what it saved afresh, or say `unknown`. The report goes again without a mark after that
  word.
- **A plugin is an argument of each launch, and nothing is installed** (`daemon/plugins.rs` writes out what the engine's
  `tui_plugin` has for the CLI), so a conversation that is resumed without Meridian runs nothing of ours. A written-out
  directory never changes.
- **`agy` takes no plugin as an argument, so each launch has a directory in the place of the person's `~/.gemini`** (`procs/<n>.links`,
  by `chat/agy/links.rs`): Meridian's plugin, `config/plugins.json` that names it, and a link to everything else that is theirs. What a new version of `agy` keeps in there needs
  nothing from us. **It is made once and never written to, linked anew or deleted**: another launch gets another one, so a window that is
  open keeps the plugin of its build, and nothing of ours ever goes through a link into the person's files. `platform::link` makes only
  links that a recursive delete takes away without what they lead to: a symlink, and on Windows a junction or a hard link. Don't clear
  these directories away: a conversation names files by their paths in them.
- **`agy` may move a person's files only in their own home, so a chat has `agy agents` set that up before it lays a link**
  (`set_up`, only while something of `agy_tui::IS_SET_UP` is missing). In a chat it would move their rules, skills and hooks into the launch's directory, and save the
  conversations there. A directory that `agy` makes only once it needs it, and whose content has to last, belongs into `agy_tui::LASTING`. Where that command
  doesn't do it, the chat isn't opened. Limit: what a later `agy` moves when it first runs after an update isn't known beforehand, as `agy` notes nowhere
  which version ran last. In a chat such files would end up in the launch's directory, with links to them from the person's home, and the person is told at the end. Nobody deletes that
  directory. `live_agy_chat` fails with an `agy` that has another migration: then have it done in `set_up` too.
- **What stands directly in the launch's own directories (`agy_tui::OWN`) and is no longer the link that was made counts for that launch alone**, and the
  person is told when the chat ends (`Links::differs`), as `agy` has no place for a notice before that. There is no list of what `agy` changes, so a new
  kind of file is told too. It is so for what `agy` saves by a rename: plugins turned on or off, MCP servers, permissions "for all projects",
  and the first global hook. Don't copy it back: another `agy` may have saved something there meanwhile.
- **Of two plugins with one name `agy` drops one, without a word, so ours has a name that nobody else's has**: the chat's and its process's
  (`lay`). Its directory has the same name in each chat, `agy_tui::PLUGIN`, as `agy` leaves something in the person's home for each name of a server.
  By that one a plugin is turned off, so a chat isn't opened where `config/config.json` does that to ours, or where the person has a plugin installed
  in such a directory. Limit: one of theirs in a directory of that name that `config/plugins.json` names, with a server called `meridian`, can take our tool's place. To
  find it we would have to look for plugins as `agy` does.
- **A file of theirs that can't be linked stops the chat**, by name and with what to do (`unlinked`): without it their hooks or permissions could be missing.
- **Nothing in `agy` says which conversation is on its screen, so `meridian-next chat` looks** which lock it holds (`chat/agy/client.rs::look`). It
  proves with its shim key that it speaks for the chat, since it is the TUI's parent and not its child. Limits: a call of the tool in
  the first quarter of a second of a chat is refused and has to be made again, and once `meridian-next` is killed nobody tells of a
  change of the conversation.
- **A look costs by what `agy` has open, not by how many conversations there are** (`platform::open_in`): about 1 ms on Windows and 0.1 ms on
  Linux and macOS with 5,000. On Windows it asks about `agy`'s own handles, and a question about a pipe can hang there, so it takes only
  handles opened to read and to write, and runs on a thread that nobody waits for (`look_for`).
- **A plugin reaches the daemon through `meridian-next chat-bridge`** (`bridge.rs`), its own child and so the TUI's, by
  which the daemon knows it (`Daemon::own_tui`). The token is in its environment alone.
- **A chat has no assignment, and its TUI no shim** (`State::is_chat`): `meridian-next` starts it and relays nothing
  (`chat.rs`). The TUI of Codex or OpenCode is a client of a server, and that server has the shim (`shim/server.rs`),
  which lets the TUI in (`shim/proxy.rs`) and passes on what the two say (`shim/codex.rs`, `shim/opencode.rs`).
- **OpenCode's own user has two passwords**: the TUI's opens only the proxy, and the server's never leaves the shim and the server's
  environment, from which OpenCode takes it before it runs anything. The built-in terminal's WebSocket has a ticket in its address and no
  password, so that address is never logged or put into an error.
- **OpenCode keeps the tabs of a window by the address of its server, so a chat's proxy has the same one each time** (`shim/opencode/address.rs`): a
  port and a path that follow from the home and the chat's handle. The path is what keeps two chats apart, as they can come to the same port. Change
  either and everybody's tabs are gone, without a word. If the port is taken, the chat opens on another one without them. Limit: a conversation
  begun with `/new` is a chat of its own, so `--continue` of that one brings back only its own tab, and `--continue` of the chat whose
  window it was brings back all.
- **What a person runs inside an OpenCode chat, by `!command` or in the built-in terminal, has the chat's token and names no
  conversation**, so Meridian refuses it there (`Daemon::holder`). Don't take the one on the screen: an agent that takes the name out of its
  environment would act as that one.
- **A subagent of an OpenCode chat acts for the person's conversation that its parents lead to** (`HarnessEvent::SubagentHeld`), by the tool and by its
  shell. Only OpenCode knows the whole chain, so the shim follows it (`Link::hold_subagent`), and the daemon is told where it ends. In the process's `held`
  a subagent is an entry of its own with that conversation's thread.
- **What Meridian sets for a chat's server reaches all that its agent starts**, so the server also has what was there before (`for_itself`), and every
  launch begins from that (`as_it_was`, in `with_configured`). Never work out the person's value from ours. Limit: an `opencode` that somebody runs inside
  the chat has the chat's model and starts the tool's server too, whose calls are refused.
- **Limit: a person who has comments in `OPENCODE_CONFIG_CONTENT` can't open an OpenCode chat**, and is told so. Meridian has to read that to add its tool.
- **Limit: a chat whose server or shim was killed counts as running until its TUI is quit**, which nothing of Meridian's can do. The
  conversation can be opened again after that.
- **`attach --tui p1` opens a chat that shows p1's conversation from its first journal entry on** (`Daemon::start_chat`: the thread, its process and
  `process.shown` in one). It is the same as `--continue p1`, and as a person's own `/resume` of p1 in a chat, so what is said here of a conversation on a screen
  holds for it. p1's journal gets nothing: it stays a spawn, and is one again when the TUI ends, however that comes. Don't make the TUI p1's own process, or add
  a state for the time in between. The chat has no conversation of its own unless the person begins one there.
- **A spawn whose assignment is open is never opened in a TUI**, also where it only waits for an answer or for its own spawns: closing its CLI would fail
  that. `Daemon::out_of_the_way` refuses it, waits for a CLI that is only closing, and is asked again right before the journal entry.
- **A TUI moves between conversations, and its process stays the thread's that started it.** That thread's journal
  says what the process has `held` and what it has `shown`. Held decides who a call may act as, shown only what counts
  as open: never use one for the other. A hook that arrives late can name a conversation that isn't on the screen any
  more.
- **A thread can have more than one running process** (`State::moved_on`): once its TUI shows another conversation,
  the chat can be opened again. Find a chat's process by its number (`State::running_process`), and write about one
  with `Thread::record_of`. `State::process` is the last one, which may not be the one meant.
- **Whether a chat is open is asked of all running TUIs** (`Daemon::open_in`), never of its own process, which may be
  elsewhere. A chat that began in another chat's TUI has none: its `thread.created` carries the recipe.

## The hub

- **A hub is a server where one person's machines find each other.** A *home* is one Meridian state directory, and to
  a hub one machine, with an ID in `machine.json` and a signing key in `hub/device.key`. A *copy* or *clone* is a
  second home with the same ID and key. When both run, the hub shuts both out (*quarantine*) until its owner runs `hub
  unquarantine`. A machine that *drains* starts nothing new. A machine's *kind* is `machine`, a computer of the
  owner's, or `sandbox`, a throwaway one.
- **`src/hub/` holds the protocol and the hub server** (`meridian-next hub serve`), and may not import `src/daemon/`.
  The daemon's side of the connection is `daemon/link.rs`.
- **Nothing a hub says is authority, and none of it decides which machine is meant.** A machine is named by its ID, or
  by a name that this machine holds: its own in `machine.json`, and those in `trusted-peers.json`
  (`Daemon::machine_called`). What the hub calls it is only shown. A name that means two is refused.
- **Whatever changes the device key or `[hub]` holds what `Daemon::change_hub` returns** meanwhile, and only
  `follow_hub` starts the link. Else a mere `hub status` during `leave` connects with the key that is being given up,
  and the hub takes that for a copy of the home.
- **A request that depends on what `config.toml` says at this moment calls `reread_user_configuration` first.** All
  others go by the files' modification times, which miss a change made a moment ago.
- **Only the owner changes anything about the hub.** A new `hub` request is for the owner alone unless it only reads,
  and none has a `remote_scope`. `token create`, `revoke` and `unquarantine` go to the hub, which can't tell who asks,
  so the command line refuses an agent those.
- **Draining is checked where work begins** (`takes_new_work`), right before the process is journaled. A new way to
  start or wake a CLI has to check it too. `drained` is worked out, never stored.

## Other machines

- **A request to another machine is an ordinary request on a connection of its own** (`daemon/forward.rs`), and the
  other one answers it as it does a local client's (`daemon/remote.rs`). A new operation crosses once its row has a
  `remote_scope`. Before you give it one, take out in `make_portable` what means something on one machine only, such
  as a directory, or an environment, which is also secret. An agent's grants cross as places in the project
  (`PortableLimits`), and every part of its limits is required: a build that doesn't know one would let it do more.
- **The ID that a project has is its owner's word, not its file's**, since an agent can write `meridian.toml`, and grants mean a
  place in whichever project has the ID. It is in the same record as what Mars goes by (`daemon/confirmed.rs`): what a project
  had when a limited agent that may write there was first started, also that it had none. Before that nothing is kept, compared or
  refused, since an agent without limits does all that its user can (`Daemon::remember_projects`). Later another ID counts for a
  limited agent, and for a machine that asks, once the owner has run `config confirm` there. What turns an ID into a root asks
  `Daemon::may_be`.
- **Whom a request is from is settled by the connection** (`Via`). What such a caller may do is said by `Policy` in
  `daemon/remote.rs` and nowhere else. **What makes an agent run here for another machine asks it in the scope `Spawn`**,
  and once more right before the CLI begins (`may_run_for`): by default a sandbox's agents start nothing here
  (`hub.sandbox_may_spawn`). A message from another machine wakes no ended thread at all. Whoever changes that has to
  ask the same. Another machine's agent that starts nothing is `Authority::Stranger`: never
  read "no limits came with it" as "it is the owner".
- **Whether a machine is trusted is read when it matters and never remembered.** Whatever ends a trust also calls
  `Daemon::end_dealings`.
- **Whatever another machine, or the hub in its name, makes this one keep counts against that machine until this one
  has let go of it** (`daemon/guests.rs`). Something new that is kept for one, or waits for it, needs its place there.
- **Between machines a bare handle is a thread of the machine that answers, and `<machine ID>/p42` one of another.**
  Only the daemon whose client asked turns IDs into names (`name_threads`). A new field that names a thread has to be
  in `ClientResponse::names_mut`, or a client is given a handle that means another thread here.
- **A spawn on another machine is an ordinary thread here**, `p9`, and one there, `p7`. The process of `p9` is
  supervised by asking that machine (`daemon/run_there.rs`), where a shim would be. Parents, lists, waits, cancels and
  drain work by `p9` alone, so give none of them a second path.
- **`desk/p7` means `p9` while `p9` runs, and desk's own `p7` before and after.** `Daemon::started_there` alone says
  so.
- **Whoever owes another machine something asks until it is answered, and the answer is the acknowledgement**
  (`daemon/courier.rs`). What was accepted is asked after once more whenever either machine comes back, since one may
  have been set back to an older copy. `specs/remote_spawn.qnt` is the model of `run_there.rs` and `run_for.rs`:
  compare any change to them with it, as its scenarios show what each rule prevents.
- **What another machine said of a spawn of ours belongs to its thread here** (`Thread::said`) and goes when that is
  over. It is never journaled, since it settles nothing.
- **Between two machines a spawn is called by the random key of its start, in both directions**, never by `desk/p7`: a
  machine that was set back to an older copy gives a name again, and its owner may go on with the thread. A request
  about a spawn that was started from elsewhere has that key as its target. `Daemon::find_start` alone turns it into a
  thread, and `must_be_current` refuses it once the thread does something else.
- **A command that asks more than once goes on with the name in the first answer** (`Client::settle_on`, `attach.rs`):
  `desk/p7` is desk's own thread again as soon as the spawn there is over, also in the middle of a command.
- **Which of two states is the later, the machine that runs it says** (`ThreadState::sequence`), never when they came.
  It counts anew after a restart or from an older copy, so on each new connection its next word counts
  (`Thread::hear_anew`).
- **A machine's list says nothing of a spawn that has a thread here** (`daemon/heard.rs` leaves it out): it could come
  later than a report that was asked for after it. A row is ours by its start alone, never by its handle
  (`name_threads`), and one that is only called as ours is has no name here, so every list leaves it out. Lists, waits
  and looks show a thread through `Thread::status` and `Thread::permissions`. A change that isn't in the journal needs
  `show_anew`, since a list reads only the index. It writes only what a list shows otherwise.
- **What is owed to another machine is of its own start, not of the thread.** Before this machine's owner goes on with
  that thread, `wake` writes down how the start stood (`Thread::leave_behind`), and from then on only that goes out. A new
  way to start another process in a spawn's thread has to do the same.
- **That a machine can't be reached is written down by the wait that says so**, once its answer is out (`there.told`),
  and not when the time is up. Nobody may be waiting then, and whoever waits next would hear nothing until its limit.
- **Why nothing comes from a machine is worked out in one place** (`Daemon::silence`), for every command that says so.
- **No client's request to another machine is sent twice, unless its row says `repeatable`.** When a connection is cut
  off, `Client::ask` repeats it or says that the outcome isn't known and how to look.
- **`Daemon::join_others` is the one place where other machines' threads join a list of this one's**, and it shows
  only what a machine said that is trusted now. Never wait for the hub or a machine in `live` without its limit of 25
  ms.
- **Whoever is done with a `Peer` calls `shutdown`.** Without it the other side treats what it got as cut
  off, since a hub can cut a connection too.

## The system underneath

- **What differs between systems is in `platform/`**, and nothing outside asks which one it is on.
- **One thread per process, not one per core**, in the daemon and in the shim: a shim runs for each
  agent, so its memory counts many times.
- **`Home::start_daemon` is the one place a daemon is started from** (`transport.rs`), and whether a home has a
  service is said by a file in the home alone (`Home::has_service`), never by what the system has.
- **A daemon has to see the CLIs' processes**, or it takes each for dead. So none is started from a sandbox that hides
  them, as `agy`'s does on Linux (`platform::pid_namespace`): the spawn's shim starts it.
- **The exit code of `daemon --service` is what the system goes by**: 0 only when it was told to stop. The unit, the
  plist and `tasks.rs` each say so; change them together.

## Tests

- **A test that kills something waits for what has been done, not for a time** (`Relay` in
  `tests/support/machines.rs`), and fails when no kill fell on a step. With fixed times, every kill on
  a slow machine comes before anything has happened. Nor may a test depend on the login session it runs in: `status`
  lists `ends_at_logout` in some and not in others.
- **A daemon that starts something for a limited caller has `tests/support/person.rs` around it** (`Person::start_daemon`). Such a
  spawn gets the environment of the user's login shell, and without that it is the real one, with the accounts of whoever
  runs the tests.
- **A test that joins a hub passes `--no-service`**, or it makes a real service of whoever runs it, as
  `tests/service.rs` does on purpose. When a run of that was killed before it cleaned up, look for `meridian-daemon-*`
  in `systemctl --user list-unit-files`, `~/Library/LaunchAgents` or `schtasks /query`.
