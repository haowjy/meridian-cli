# Sessions of Python Meridian's

`meridian-next import` turns the chats and spawns that Python Meridian ran into threads here. `python.rs` reads its records, and
`daemon/import.rs` makes the threads. A later change that goes on with one, or reads another field, needs these rules.

- **Python goes on with its sessions while they are here too**, and the import runs again and again. So it changes nothing of Python's, and it
  recognizes a person's chat by `(project, Imported::chat)` and a spawn by `(project, Imported::spawn)`, never by the handle. A person's chat
  that was started again has several primary spawns: they are one thread, and all of their `pN` are `old_ids` of it. A record that changes while
  it is being read may come over half old and half new; the next import puts it right.
- **An imported thread is the import's until something here adds a line to its journal**, also a line that this build doesn't know. Until then
  an import may replace the journal as a whole. After that none touches it (`State::lines` against `Imported::lines`). So what goes on with
  such a session writes its first line before it does anything else with it.
- **An import never replaces a session by one with less.** When the hash differs, it reads the old journal and compares: every launch, outcome
  and report that it has, its conversation and its spawn ID have to be in the new one too (`journal::keeps_everything`). If not, the old one
  stays, counted as kept.
- **The same record always gives the same bytes.** An import compares hashes to see what is new: a time of now, or an order that
  changes, in `import/journal.rs` rewrites every thread at each run. To bring over another field, add it there; the next import then rewrites
  them all once.
- **The daemon alone puts a journal in its place** (`Daemon::publish`), and in this order: marked open in the index (`forget_import`), renamed,
  and read (`Thread::load`). Reports that a journal no longer names stay in `answers/` and are never seen. A kill between two of these steps
  leaves a whole thread, and the next daemon or the next import does the rest.
- **One table gives each record its handle before anything is written** (`import/table.rs`), and parents, forks and sources go through it. A
  handle never changes again. An ID that two projects used stays with the session that was used last; the other gets a new one. **No old ID is
  claimed in `machine/ids/`** (Python reads those claims and would find its own old IDs ambiguous); `state/id-floor` (`ids.rs`) keeps newly
  allocated IDs above every imported ID, also when Rust's home is another folder than Python's. A parent must be strictly older than its spawn,
  so there can be no cycle.
- **The handle that a person gives goes through `Daemon::resolve`** (`daemon/named.rs`), which says what an old ID means: first
  in the caller's project, also if it was left behind there, then the thread with that handle, then the only one anywhere (counting those left
  behind elsewhere too). Don't ask the index for an alias anywhere else.
- **A session with neither a spawn record nor a conversation is left behind**: it becomes no thread, and `state/left-behind.jsonl` says what
  it was. That file is updated only after the sessions are in their places, and an entry is dropped only once its session is a thread here, so
  it outlives Python's own files and a failed import.
- **A conversation has no owner.** Several sessions may have the same one, and each records it in its own journal. Lookups by conversation
  (`Index::find_by_native`, `Index::with_conversation`) return the thread used last.
- **An imported thread has no recipe yet.** Python's launch policy isn't read or stored here; the next pull request reads what it needs at
  import time and writes it as Rust's own recipe. Until then `State::must_be_ours` refuses to go on with one.
- **What isn't brought over**: tokens and costs, full prompts, messages and what the CLI printed. The conversation has all but the costs. A person's chat has no report
  here, as its conversation has the last reply.
