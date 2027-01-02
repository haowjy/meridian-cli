# Sessions of Python Meridian's

`meridian-next import` turns the chats and spawns that Python Meridian ran into threads here. `python.rs` reads its records, and
`daemon/import.rs` makes the threads. A later change that goes on with one, or reads another field, needs these rules.

- **Python goes on with its sessions while they are here too**, and the import runs again and again. So it changes nothing of Python's, and it
  says what a session is by project and by Python's chat and spawn ID (`Imported::chat`, `Imported::spawn`), never by the handle.
- **An imported thread is the import's until something here adds a line to its journal**, also a line that this build doesn't know. Until then
  an import may replace the journal as a whole. After that none touches it (`State::lines` against `Imported::lines`). So what goes on with
  such a session writes its first line before it does anything else with it.
- **The same record always gives the same bytes.** An import compares hashes to see what is new: a time of now, or an order that
  changes, in `import/journal.rs` rewrites every thread at each run. To bring over another field, add it there; the next import then rewrites
  them all once.
- **The daemon alone puts a journal in its place** (`Daemon::publish`), and in this order: marked open in the index, renamed, read, and
  only then are the reports deleted that it doesn't name. A kill between two of these steps leaves a whole thread, and the next daemon or
  the next import does the rest.
- **One table gives each record its handle before anything is written** (`import/table.rs`), and parents, forks and sources go through it. A
  handle never changes again. An ID that two projects used stays with the session that was used last; the other gets a new one.
- **The handle that a person gives goes through `Daemon::resolve`** (`daemon/named.rs`), which says what an old ID means: first
  in the caller's project, also if it was left behind there, and then anywhere. Don't ask the index for an alias anywhere else.
- **A session with neither a spawn record nor a conversation is left behind**: it becomes no thread, and `state/left-behind.jsonl` says what
  it was. Each import writes that file as a whole, and takes a session whose conversation is back.
- **Several sessions of one conversation: the one used last has it**, and the others name that one (`Imported::conversation_of`), so that a
  lookup by the CLI's ID finds one thread.
- **An imported thread has no recipe.** What Python recorded of its start is in `Imported::how_started`, in Python's words. Turning that
  into a start here isn't built, so `State::must_be_ours` refuses to go on with one.
- **What isn't brought over**: tokens and costs, full prompts, messages and what the CLI printed. The conversation has all but the costs. A person's chat has no report
  here, as its conversation has the last reply.
