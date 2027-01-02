# Other machines

Requests, spawns and lists that go from one machine to another. The connection between them is the hub's ([hub.md](hub.md)).

## What another machine may ask

- **A request to another machine is an ordinary request on a connection of its own** (`daemon/forward.rs`), and the
  other one answers it as it does a local client's (`daemon/remote.rs`). A new operation crosses once its row has a
  `remote_scope`. Before you give it one, take out in `make_portable` what means something on one machine only, such
  as a directory, or an environment, which is also secret. How deep an agent's
  spawn may go crosses with its start, and what an agent starts without saying that is refused. The owner of a sandbox says none, and
  gets what this machine allows.
- **An agent's start on another machine stays in the project that it is in here**, by the ID in `meridian.toml`. An agent can write
  another ID there and so reach another project of the same user. That is accepted: here it can reach all of them anyway.
- **Whom a request is from is settled by the connection** (`Via`). What such a caller may do is said by `Policy` in
  `daemon/remote.rs` and nowhere else. **What makes an agent run here for another machine asks it in the scope `Spawn`**,
  and once more right before the CLI begins (`may_run_for`): by default nobody in a sandbox starts anything here
  (`hub.sandbox_may_spawn`), and who asks as its owner counts as an agent, as whatever runs there can say so. A message from another machine wakes no ended thread at all. Whoever changes that has to
  ask the same. Another machine's agent that starts nothing is `Authority::Stranger`: never
  read "no limits came with it" as "it is the owner".
- **Whether a machine is trusted is read when it matters and never remembered.** Whatever ends a trust also calls
  `Daemon::end_dealings`.
- **Whatever another machine, or the hub in its name, makes this one keep counts against that machine until this one
  has let go of it** (`daemon/guests.rs`). Something new that is kept for one, or waits for it, needs its place there.
- **Nobody on another machine can read `state/`, nor may a session in a sandbox of Python Meridian's, so no text for them names a file
  there** (`Rest`): it has all of the text in it that there is room for.

## Names

- **Between machines a bare handle is a thread of the machine that answers, and `<machine ID>/p42` one of another.**
  Only the daemon whose client asked turns IDs into names (`name_threads`). A new field that names a thread has to be
  in `ClientResponse::names_mut`, or a client is given a handle that means another thread here.
- **`desk/p7` means `p9` while `p9` runs, and desk's own `p7` before and after.** `Daemon::started_there` alone says
  so.
- **Between two machines a spawn is called by the random key of its start, in both directions**, never by `desk/p7`: a
  machine that was set back to an older copy gives a name again, and its owner may go on with the thread. A request
  about a spawn that was started from elsewhere has that key as its target. `Daemon::find_start` alone turns it into a
  thread, and `must_be_current` refuses it once the thread does something else.
- **A command that asks more than once goes on with the name in the first answer** (`Client::settle_on`, `attach.rs`):
  `desk/p7` is desk's own thread again as soon as the spawn there is over, also in the middle of a command.

## A spawn that another machine runs

- **A spawn on another machine is an ordinary thread here**, `p9`, and one there, `p7`. The process of `p9` is
  supervised by asking that machine (`daemon/run_there.rs`), where a shim would be. Parents, lists, waits, cancels and
  drain work by `p9` alone, so give none of them a second path.
- **Whoever owes another machine something asks until it is answered, and the answer is the acknowledgement**
  (`daemon/courier.rs`). What was accepted is asked after once more whenever either machine comes back, since one may
  have been set back to an older copy. `specs/remote_spawn.qnt` is the model of `run_there.rs` and `run_for.rs`:
  compare any change to them with it, as its scenarios show what each rule prevents.
- **What another machine said of a spawn of ours belongs to its thread here** (`Thread::said`) and goes when that is
  over. It is never journaled, since it settles nothing.
- **Which of two states is the later, the machine that runs it says** (`ThreadState::sequence`), never when they came.
  It counts anew after a restart or from an older copy, so on each new connection its next word counts
  (`Thread::hear_anew`).
- **What is owed to another machine is of its own start, not of the thread.** Before this machine's owner goes on with
  that thread, `wake` writes down how the start stood (`Thread::leave_behind`), and from then on only that goes out. A new
  way to start another process in a spawn's thread has to do the same.
- **That a machine can't be reached is written down by the wait that says so**, once its answer is out (`there.told`),
  and not when the time is up. Nobody may be waiting then, and whoever waits next would hear nothing until its limit.

## Asking, lists and connections

- **A machine's list says nothing of a spawn that has a thread here** (`daemon/heard.rs` leaves it out): it could come
  later than a report that was asked for after it. A row is ours by its start alone, never by its handle
  (`name_threads`), and one that is only called as ours is has no name here, so every list leaves it out. Lists, waits
  and looks show a thread through `Thread::status` and `Thread::permissions`. A change that isn't in the journal needs
  `show_anew`, since a list reads only the index. It writes only what a list shows otherwise.
- **Why nothing comes from a machine is worked out in one place** (`Daemon::silence`), for every command that says so.
- **No client's request to another machine is sent twice, unless its row says `repeatable`.** When a connection is cut
  off, `Client::ask` repeats it or says that the outcome isn't known and how to look.
- **`Daemon::join_others` is the one place where other machines' threads join a list of this one's**, and it shows
  only what a machine said that is trusted now. Never wait for the hub or a machine in `live` without its limit of 25
  ms.
- **Whoever is done with a `Peer` calls `shutdown`.** Without it the other side treats what it got as cut
  off, since a hub can cut a connection too.
