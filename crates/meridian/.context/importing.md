# Sessions of Python Meridian's

`meridian-next import` turns the chats and spawns that Python Meridian ran into threads here. `python.rs` reads its records, and
`daemon/import.rs` makes the threads. A later change that goes on with one, or reads another field, needs these rules.

- **Python goes on with its sessions while they are here too**, and the import runs again and again. So it changes nothing of Python's, and
  one rule says who a session is: a person's chat is its chat ID (from `sessions.jsonl` or from the spawn's own `chat_id` when only that is
  left, recorded in `Imported::chat`); a spawn is its chat ID and its spawn ID together (from its own record, else the last one that its chat
  names whether or not that record exists or belongs to another session, recorded in `Imported::spawn` alongside `Imported::has_spawn_record`).
  Where one side lacks one of the two, the other decides; where both have it and it differs, they are two sessions. Two records in one scan
  with the same key are reported as a problem rather than guessed. A person's chat with several primary spawns is one thread (all their `pN` are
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
  handle never changes again. **Names stay, settled in four steps** (each where nobody has the ID yet):
  1. the ID a session is known by (a chat's `c…`, a spawn's `p…`), first for threads brought by an earlier import; a session that isn't
     imported now (`Fate::Runs | Fate::Unseen`) waits for step 3 so the ID never leads nowhere;
  2. the other IDs (`old_ids`) an earlier import gave (also when Python has deleted the session);
  3. what Python's own records say: a chat's ID, and a spawn's ID to the session that has that spawn's own record (earlier primary spawns
     included); here a session that runs or can't be read takes its IDs too, so another can't get them for good;
  4. what a chat was called besides, by who was used last.
  An ID that two projects used stays with the session that was used last; the other gets a new one. **No old ID is claimed in `machine/ids/`** (Python reads those claims and would find its own old IDs
  ambiguous); `state/id-floor` (`ids.rs`) keeps newly allocated IDs above every imported ID, also when Rust's home is another folder than
  Python's. A parent must be strictly older than its spawn, so there can be no cycle.
- **The handle that a person gives goes through `Daemon::resolve`** (`daemon/named.rs`), which says what an old ID means: first
  in the caller's project (preferring an imported thread whose own ID it is, then a left-behind session whose own ID it is, then an
  imported alias, then any other left-behind match—decided from journals alone so an index rebuild gives the same answer), then the thread
  with that handle, then the only one anywhere (counting those left behind elsewhere too). Don't ask the index for an alias anywhere else.
- **A session with neither a spawn record nor a conversation is left behind**: it becomes no thread, and `state/left-behind.jsonl` says what
  it was (including `is_chat`). That file is updated off the daemon's request thread (`blocking`) after all sessions are in their places, and
  an entry is dropped only once that very session is a thread here (using the same `Identity::same` check as `Table::recognize`, so two
  sessions of one chat stay separate entries). It therefore outlives Python's own files, shared-spawn chats, child-to-primary continuations,
  and a failed import.
- **A conversation has no owner.** Several sessions may have the same one, and each records it in its own journal. Lookups by conversation
  (`Index::find_by_native`, `Index::with_conversation`) return the thread used last.
- **An imported thread is gone on with like any other, by the recipe in its first line** (`journal::recipe`, `Created::recipe`), which says what Python's
  launch policy says (`python/policy.rs`): the CLI and its own arguments, the agent and the skills that were asked for, where it worked, the
  conversation and its store. Of the model and effort only what was chosen by hand counts as that; the rest follows the profile. A case
  that seems to need an `if` for imported threads is one where that recipe says too little. What is different about them:
  - **Its agent's rules and instructions are absent** (`policy_hash`, `system_prompt_hash`), so its first start asks Mars for the agent as it is
    now (`profile_again`), and a fork does for itself. Python's own instructions name Python's commands.
  - **It doesn't come back more open than it was, where its CLI can be held to a mode.** A permission mode that was chosen for it or wasn't `open` counts as chosen (`Recipe::approval_override`),
    so it goes before the profile's. One that ran `open` by its profile goes by the profile as it is now. Pi and OpenCode can't be held
    to one here, so such a session runs open and the start says so. With Pi that is as under Python, which never enforced it. With OpenCode it is more
    open than before (two of one person's 8,251 sessions).
  - **Whether it might start spawns is its limit at birth** (`Created::remaining_depth`, `Policy::might_spawn`), by the profile that Python recorded. An agent
    without one may start none, as under Python. Nor may one of an old build that recorded no policy at all, whose agent Python would look up again.
  - **Python's sandbox isn't brought over.** There is none here, and the start says that of the profile as it is now (`Rules::ignored`).
  - **Nothing starts one that runs under Python** (`Daemon::must_not_run_in_python`), as its CLI would have the conversation open twice. It is
    the conversation that counts, as several sessions may have the same one: Python's spawn records name it, also for a chat that is open. That
    reads no `sessions.jsonl`, which can be 200 MB, and takes no lock of Python's (`python::runs_now`). A fork and `--from` only read the conversation, so they don't ask.
  - **Its transcript names the links under its old chat ID**, `sessions/<chat>/work` and `/task`. Each start sets them too (`Links::old`).
  - **One that no start can go on with says why, and what to do instead**: its conversation or the directory that its CLI starts in is gone, its agent isn't installed, or
    nothing says where it worked and there is no recipe. `--from` works for all of them.
- **What isn't brought over**: tokens and costs, full prompts, messages and what the CLI printed. The conversation has all but the costs. A person's chat has no report
  here, as its conversation has the last reply.
