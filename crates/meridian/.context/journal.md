# The journal, the log and the index

What a thread is on disk, and in which order that is written. `state.rs` says what it adds up to, and `thread.rs` writes it.

- **The shim logs that it took a command before it acts on it**, and the daemon journals `cli.authorized` before it
  sends `start`. Swapping either order lets a crash run something twice, or leaves a CLI nobody knows of.
- **A thread is marked open in the index before its journal is written**, since a start reads only those.
  `Thread::append` is the one place that writes a journal, and does both.
- **A thread records its Work's directory, not its name** (`State::work_dir_name`): the directory's own name never changes, and a Work may be
  renamed. Today both are the same word, so nothing fails where you take one for the other. Compare and store the directory; show the name.
- **A thread stays in the directory in `state/projects` that it began in** (`Thread::kept_in`), as agents were told its paths and shims have
  its files open. That is called as the project was then, and what the project is called now is `State::project`: list and compare by this,
  and use the other for the path alone.
- **A CLI's session ID names a conversation only together with the CLI and the store that it is in** (`stores.rs`): a person may have a CLI's
  directory twice, for two accounts. `State::native_store` is set at each launch, from the environment that the CLI is given: always, as a
  whole path without links. It is absent only where nothing tells. Whether two are the same is asked of `stores::is_same` and never of the strings, since
  a directory may have been moved with a link left behind. Never look a thread up by the ID alone, and never start a CLI on a conversation of
  another store: it would find none, or another one. A store of another machine's thread is a path there: show it, and resolve or compare it nowhere here.
- **A thread can get here when it is already over** (`Created`): then a `process.ended` is in its journal's first line. Without a recipe it is
  listed and shown, and whatever would continue or copy it asks `State::recipe_to_go_on`, whose error says why that can't be.
- **A hook will attach to two places, and nothing is built for it yet**: `Thread::append`, where every fact is written, for what happened, and
  `Daemon::follow_up` for what comes of it. A change to a Work itself is in the Work's own files and passes through neither.
- **Clients are answered once the open threads' journals are read; logs come after.** A log is read for 2 ms at a
  time, one thread's after another's (`Daemon::take_in`), because one long log would hold up everyone. Until
  `Thread::behind` is false the state is old: every request about that thread but a cancel waits (`caught_up`), and
  nothing is decided from that state (`follow_up`).
