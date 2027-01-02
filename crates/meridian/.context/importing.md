# Sessions of Python Meridian's

`meridian-next import` turns the chats and spawns that Python Meridian ran into threads here. `python.rs` reads its records, and
`daemon/import.rs` makes the threads. A later change that goes on with one, or reads another field, needs these rules.

- **Python goes on with its sessions while they are here too**, and the import runs again and again. So it changes nothing of Python's, and
  one rule says who a session is: a person's chat is its chat ID (from `sessions.jsonl` or from the spawn's own `chat_id` when only that is
  left, recorded in `Imported::chat`); a spawn is its spawn ID (from its own record, or else the last unowned one that its chat names,
  recorded in `Imported::spawn` alongside `Imported::has_spawn_record`). Two different spawn IDs are always two sessions; only where one side
  names no spawn at all is a spawn recognized by its chat ID. A person's chat with several primary spawns is one thread (all their `pN` are
  `old_ids` of it), and a chat that names a last spawn pairs only with that spawn's record or with none—an earlier spawn never stands in for
  it. A record that changes while it is being read may come over half old and half new; the next import puts it right.
- **An imported thread is the import's until something here adds a line to its journal**, also a line that this build doesn't know. Until then
  an import may replace the journal as a whole. After that none touches it (`State::lines` against `Imported::lines`). So what goes on with
  such a session writes its first line before it does anything else with it.
- **An import never replaces a session by one with less.** When the hash differs, it reads the old journal and compares presence only
  (`Some -> None`): every launch, outcome and report, its conversation, and its spawn record (`Imported::has_spawn_record`) must still be
  present (`journal::keeps_everything`). If not, the old one stays, counted as kept; changed values come over.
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
  it was. That file is updated off the daemon's request thread (`blocking`) after all sessions are in their places, and an entry is dropped
  only once its own `(project, chat)` is a thread here, so it outlives Python's own files, shared-spawn chats, and a failed import.
- **A conversation has no owner.** Several sessions may have the same one, and each records it in its own journal. Lookups by conversation
  (`Index::find_by_native`, `Index::with_conversation`) return the thread used last.
- **An imported thread has no recipe yet.** Python's launch policy isn't read or stored here; the next pull request reads what it needs at
  import time and writes it as Rust's own recipe. Until then `State::must_be_ours` refuses to go on with one.
- **What isn't brought over**: tokens and costs, full prompts, messages and what the CLI printed. The conversation has all but the costs. A person's chat has no report
  here, as its conversation has the last reply.
