# meridian

`meridian-next`: Meridian's daemon, its workers and its command line, built beside Python Meridian. It has
its own home, `$MERIDIAN_NEXT_HOME` or `~/.meridian-next`, and never reads `MERIDIAN_HOME` or touches
`~/.meridian`. Design: `processes.md` and `state.md` in the Rust rewrite's design folder.

- **The worker's part of `wire.rs` is frozen from the first release**: what its stdin carries, the greeting,
  the commands and the log's lines. A worker keeps its build while daemons are replaced, so either side
  may be the older one. Add a name; never change or reuse one.
- **The worker logs that it took a command before it acts on it**, and the daemon journals
  `cli.authorized` before it sends `start`. Swapping either order lets a crash run something twice, or
  leaves a CLI nobody knows of.
- **The daemon learns what a CLI did only from the log**, never from the connection, which says no more
  than "read it". So a restarted daemon catches up the same way.
- **A dropped connection means nothing; a free lock on the log means a dead worker.** After one, the log
  is read to its end before the thread is declared ended.
- **Commands are worked out from the journal and the log** (`Thread::next_command`), so that a restarted
  daemon sends the same IDs. A command made any other way must be journaled first.
- **The daemon is one thread, and that is its lock.** Deciding and journaling may have no `await` between
  them, and no `RefCell` borrow may be held across one.
- **No environment is written to disk or to a log.** It goes from the caller to the worker's stdin.
- **One thread per process, not one per core**, in both runtimes: memory per running agent is what this
  has to win on.
- What differs between systems is in `platform/`, and nothing outside asks which one it is on.
