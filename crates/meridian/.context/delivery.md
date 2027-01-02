# What a thread is sent

Messages, reports, waits and permission requests, for a spawn and for a chat alike. How a chat's own client carries them is in
[chats.md](chats.md).

- **One function decides whether a thread is too cold to be woken** (`Daemon::holds_back`). A spawn then refuses the
  message, also while its assignment is open, and keeps only the text: nothing but `--wake --held` sends that. Only a chat
  has messages held for it that go by themselves, for `HELD_DAYS`: that they have expired follows from when they were
  journaled, and isn't journaled itself. A cold spawn isn't ended for that: it would lose the reports that it
  waits for.
- **`spawn --continue` on a spawn that runs, or that a chat shows, is a message** (`Daemon::converse`): `receives` decides for both, and only a
  start makes the caller its parent. What only a start can bring, such as `--model`, is refused then.
- **Who carries a session's work on is told to whoever sends it a message that it doesn't take** (`daemon/successors.rs`), and written
  nowhere. While one of them is open, a cold chat refuses too: its person may have left it for good. A fork doesn't count for
  that, as it was told that the work stays with its parent. `--wake` means this very session, so nobody else's work keeps it from that.
  To name them never fails a message or loses its answer, whatever is wrong with their projects or journals: that is logged.
- **Never offer a command that has two sessions do the same work** (`sent.rs`). While a successor is open, nothing says how the addressed
  one is continued, and with several no `command` in the JSON picks one. The sender's machine may be the one that knows of a successor, so
  a refusal has that advice in its field `how`, apart from the `message`, and whoever shows it leaves it out. A message that is held or
  sent is on its way: then successors are only named, with no command. A spawn below any session of the chain only helped it, so it is
  never named.
- **What runs below a thread, what it is owed, and what keeps its assignment open are three questions**
  (`running_below`, `all_owed_to`, `holds_of`). A report is owed from the message that asked for it, also when another
  thread has adopted the spawn since. So never cancel a spawn because a report of it is owed.
- **`spawn rearm` is a third thing that keeps an assignment open** (`Assignment::rearm`), beside what it is owed and a background
  command of its CLI's. Only the latest counts, `spawn done` takes it back, and a message that comes meanwhile changes nothing about it. Its time
  runs from when the spawn has nothing to do and nothing else keeps it open (`State::rearm_due`). Then the agent is asked once, and the
  entry in the journal that asks it ends the rearm too: so its answer ends the spawn, unless it runs that again. The seconds are
  in the journal, so that a changed setting moves no open one. An older build that takes the home over ends such an assignment.
- **What became of a report is in the journal of the thread that is owed it** (`receipts.rs`), never in the spawn's. An
  intent names its reports before anything is sent. Its text is fixed then: don't rebuild it from how things stand
  later. A resend is a new intent.
- **An offer to a person's chat is an intent too, and also carries held messages**
  (`offers.rs`). It belongs to the conversation that is owed them, whichever process shows that. Only the chat's client,
  or the end of the process that took it, says what became of it: no clock does. `specs/chat_delivery.qnt` is its model.
- **While a client is asked what became of an offer, no report that was in it is offered again** (`Daemon::in_question` in
  `daemon/chats.rs`): the proof may be about to come. Only an open `spawn wait` gets it then, as its agent asked for it.
- **Whether a chat takes something now, and why not, is `Daemon::held_up`.** Everything that shows or refuses it asks that.
  A chat works, is free, or waits for its person, whose next prompt alone opens it (`ChatWord::Waits`): after an Esc, an
  error or a "no", and before their first prompt since it was opened. So `--wake` can't promise a turn there. Only that prompt
  itself opens it, where the chat was started with it (`HeldMessage::first`, `Chats::opening`), and once for each client: a CLI that refuses it
  would be asked every few seconds, and a prompt that the person types takes it along all the same.
- **A chat has no assignment, and is given something only while its client says that it can be** (`chats.rs`: `Ready`, or
  the person's `Prompt`). Which conversation is meant follows from what the TUI last reported to show, never from the
  client's word. An offer is journaled before it is sent, and has to fit into `deliver::LONGEST` with its mark.
- **Whether a message is for a chat is asked of the screens** (`Daemon::shown_in`), never of the thread's kind: a person
  can open a spawn's conversation in a chat. It is then journaled as held, whatever the chat does at that moment, and
  `follow_up` alone gives it.
- **`follow_up` runs after every change**, so it may cost only what is still open: `Index::owed_to` keeps the reports that
  aren't over in memory, and reads the others once.
- **A message has arrived once it is saved** (`Message::is_saved`), and not when an execution begins with it.
- **An open `spawn wait` goes first** (`waits.rs`). A caller that can only look takes no reports and acknowledges no
  unreachable machine. Otherwise a wait claims its reports before its first `await`, journals them before
  it answers, and counts them as given once the client says `Printed`. A command that prints reports calls
  `Reply::confirm` when it is done, or they are sent again.
- **A permission request waits only while a person is attached who can answer it** (`daemon/permissions.rs`), and then for as
  long as they take. It is declined once nobody has been for 5 seconds, counted from when the last one left or the daemon
  began to take clients, whichever is later. That one rule covers an empty room, a connection that breaks and a daemon that
  is replaced, so add no case beside it. `Daemon::watch` decides it, which follows each process whether or not its shim is
  connected: a shim that is away gets the answer when it is back. Who counts says so in `thread.attach` (`can_answer`): their
  input is a terminal and still open. The daemon believes it only of one whose `thread.answer` it would take: the owner, and
  from another machine one who may control spawns here. A change of `[hub]` wakes everyone who is attached, so whoever loses
  that right stops counting at once. They count before the log is caught up with, which can take longer than they have. An
  `attach` that is suspended counts too, like a terminal that somebody left open and walked away from.
- **The agent that asked hears why.** The report, which other agents read, names only the tool and who
  refused it (`RefusedBy`) for interactive permissions (`Person`, `Nobody`), keeping the arguments and the person's
  words beside it in `ThreadState::refusals` for a person. What the CLI refused by itself (`RefusedBy::Cli`,
  `permission.refused`) is shown with its detail and reason in the report too, so a lead knows what was blocked. So a tool's name from an adapter must not have
  its arguments in it: an ACP title often does (`tool_name` in `acp.rs`). Whoever waits in `spawn` or `spawn wait` isn't asked: they read there how to
  attach.
- **Only a request that is nothing but a command is shown short** (`shown_command` in the engine's `events.rs`). One with any field that
  its adapter doesn't name as minor is shown whole, such as Codex's for a host or Claude's outside of its sandbox.
- **No agent is told what another asks for**: `keep_from_agents` takes it, and what was refused, out of every answer to one,
  after this machine has noted what another said, and `is_kept_from` drops the lines of a log, also in `forward.rs`, as an
  older build on the other machine sends them. No chat shows a notice for them.
- **An agent that attaches to its own spawn sees that one's tool calls with their arguments, on purpose.** What is kept from
  agents is the request, the person's words, and what a refused tool was to do in a report.
- **Whether a thread is cold comes from `State::cold_at`**, never from `is_warm_or_live`: a process that runs and does
  nothing keeps no cache warm. Every execution's end writes `idle.marked`, at the time of the log's line. A chat's client says when
  its turn ended, and that writes it.
