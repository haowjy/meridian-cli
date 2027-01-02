# People's chats

What holds for a chat in any CLI, and what is Codex's alone. OpenCode has [a page of its own](chats-opencode.md), and so has
[`agy`](chats-agy.md).

## Which program is what

- **A chat has no assignment, and its TUI no shim** (`State::is_chat`): `meridian-next` starts it and relays nothing
  (`chat.rs`). The TUI of Codex or OpenCode is a client of a server, and that server has the shim (`shim/server.rs`),
  which lets the TUI in (`shim/proxy.rs`) and passes on what the two say (`shim/codex.rs`, `shim/opencode.rs`).
- **A chat's client may never cost the person anything**: their prompt waits less than 500 ms for it, their draft is left alone,
  no turn begins after an error, nor after an interrupt or a "no" but in `agy`, and when it breaks the CLI goes on without it. In Claude and Pi the client is
  Meridian's plugin; for a CLI with a server behind it, which is Codex or OpenCode, it is the server's shim (`shim/client.rs`). For `agy`,
  which has neither, it is `meridian-next chat` itself (`chat/agy/client.rs`), with the same client. **Which of the three a CLI has is said once**,
  in `HarnessCapabilities::chat_client`, and the daemon hears nobody else for that chat, whatever they can prove (`Daemon::chat_of_shim`,
  `Daemon::own_tui`).
- **A plugin reaches the daemon through `meridian-next chat-bridge`** (`bridge.rs`), its own child and so the TUI's, by
  which the daemon knows it (`Daemon::own_tui`). The token is in its environment alone.
- **A plugin is an argument of each launch, and nothing is installed** (`daemon/plugins.rs` writes out what the engine's
  `tui_plugin` has for the CLI), so a conversation that is resumed without Meridian runs nothing of ours. A written-out
  directory never changes.
- **A chat's client whose CLI has no shim starts the daemon itself** (`shim/client.rs::start_alone`). Without that a report whose daemon was killed waited until
  somebody's command brought the next one.
- **Limit: a chat whose server or shim was killed counts as running until its TUI is quit**, which nothing of Meridian's can do. The
  conversation can be opened again after that.

## Which conversation is on the screen

- **`attach --tui p1` opens a chat that shows p1's conversation from its first journal entry on** (`Daemon::start_chat`: the thread, its process and
  `process.shown` in one). It is the same as `--continue p1`, and as a person's own `/resume` of p1 in a chat, so what is said here of a conversation on a screen
  holds for it. p1's journal gets nothing of that but a first prompt (below): it stays a spawn, and is one again when the TUI ends, however that comes. Don't make the TUI p1's own process, or add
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

## The prompt that a chat is started with

- **It is a held message, as the account of a `--from` is** (`HeldMessage::first`), so both come in one turn, and a chat that is killed before
  that has it when it is opened again. Of a chat that is opened on a spawn it is held in the spawn's journal (`Thread::hold_first`), as a chat's
  client is given only what is held for the conversation that it shows. That line comes before the chat's own, or a kill between the two
  would lose the prompt. **Never make it an argument of the CLI**: others can read it in `ps`, and a `pkill -f` that finds its
  pattern in the prompt kills the chat.
- **The client begins that turn once the conversation is on the screen**, and the turn then counts as the person's: without that
  no report would come after it. `agy` has no conversation before somebody writes, so `tui/agy.rs` starts it with `--prompt-interactive`
  and a line of ours that the prompt goes along with. OpenCode has none either, so the prompt waits for what its person types.
- **A plugin that can't submit it yet, as the box isn't empty, keeps it and looks again** (`begin` in `chat.ts`), and tells the daemon nothing: to
  be offered it anew each time would fill the journal.

## A chat's client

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
- **Which row or turn is Meridian's a plugin knows by where it came from, never by its text.** A person may quote our line, and
  such a prompt was once taken for ours and swallowed.
- **A client says `not_arrived` only after a look that would have found the last write of whoever had the offer.** What a CLI
  has in memory is what it loaded, so read what it saved afresh, or say `unknown`. The report goes again without a mark after that
  word.
- **The shim's client stays for as long as the server does**, over every connection of the TUI's and every daemon: only the server's end
  proves that nothing more is written. So it looks into the thread's file once more before `server.ended` goes into the log. A server
  that couldn't be ended may still write, so then the client says only what it found (`Client::leave`).
- **The daemon asks what became of an offer as soon as a client connects**, which is before Codex's TUI has opened the conversation that it
  goes on with. The client looks once that is open: "unknown" at once would give a report twice that is in the file.

## What Meridian sets for a chat's server

- **What Meridian sets for a chat's server reaches all that its agent starts**, so the server also has what was there before (`for_itself`), and every
  launch begins from that (`as_it_was`, in `with_configured`). Never work out the person's value from ours. Limit: an `opencode` that somebody runs inside
  the chat has the chat's model and starts the tool's server too, whose calls are refused.

## Codex

- **A turn that a report began has the chat's approval mode too.** When Codex asks the person, a "no" stops reports until their
  next prompt.
- **Limit: a message that goes along with the first prompt of a new Codex conversation is listed as one that may have arrived, if the
  server is killed before the thread has a file**, and waits for somebody to send it again (`held.rs`). A file that isn't found proves
  nothing, wherever it is looked for.
