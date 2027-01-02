# Who may do what

Who asks is settled in `callers.rs`. This is what they may do then, and what an agent may never decide for itself.

- **No token means the person.** An agent that removes its own (`env -i`, `sudo`) is taken for them: it runs with their rights anyway. A token that
  isn't ours, or whose process has ended, is refused and never taken for the owner.
- **A message from an agent is marked with its sender** (`Caller::introduction`). Nothing else tells an agent that it
  isn't its user speaking.
- **An agent runs with all that its user can do, less what its profile denies.** What it may do unasked is its CLI's to hold it to
  (`daemon/policy.rs`); no sandbox of Meridian's does, so a check of where it reads or writes would only be in its way. What it may *ask of
  Meridian* is limited: whether it starts spawns, and how deep. The two exceptions are held (`Caller::is_held`): an agent on
  another machine, and a session that Python Meridian holds to a sandbox.
- **A session in a sandbox of Python Meridian's can only look** (`Authority::Onlooker`), since what it starts or wakes here would be held
  to nothing. `identify` in `callers.rs` refuses it everything whose row in `registry.rs` doesn't say `looks()`: say that only of what
  changes nothing.
- **A profile's sandbox, network rules and choice of MCP servers aren't applied, and the start says so** (`Rules::ignored` in `daemon/policy.rs`).
- **An agent starts spawns only where its profile or its skills say so** (`mars::for_meridian`, the rule of the released Meridian). What they
  say is in `Recipe::limits`. A thread with no profile may spawn, unlike in the
  released Meridian.
- **Whoever starts an agent says how deep its spawns go, and its profile whether it may start any** (`Recipe::limits`). Neither touches the
  other's. The depth never grows past what the thread had at its birth (`State::at_birth`). A profile that is read anew
  (`config reload --force`, which is the owner's alone) can allow what the one before didn't, as a new session would get.
- **How open an agent runs follows from nobody but itself** (`Approval`: `confirm`, `auto` or open): `--approval`, else its profile's mode, else
  a chat's setting, else open, at each start and in `policy::hold` alone. What starts it has no say in that, so an agent may pass
  `--approval` for its own spawns. A CLI that can't be held to a mode runs open and says so.
- **An agent on another machine says what is to be done and never how it is run.** It names no program, no argument and no directory
  (`Caller::may_say_how`, `Daemon::begin_there`), and nothing that it starts here gets an environment of its: take that from
  `Environment`, never from the request. Each would run what it likes here. A new field
  that decides how something runs goes into `NewSpawn::how`, or `ClientRequest::how` for what isn't a new spawn: this
  machine's requests and another one's (`Daemon::starter`) are both held to these.
- **What an agent can write decides nothing about what it may ask.** Its project is the one its thread was started in
  (`Daemon::base`), never what the files around its directory say. What only narrows (`[spawn]`) counts from
  the project's files for everyone, and so do `[timeouts]`; the `[context]` of an agent on another machine comes from the user's
  alone. Owner consent for `[env]`, `[workspace]` folders and clone contexts is governed by [configuration.md](configuration.md).
  A new key that a project may set is judged in `JUDGED` in `tests/config.rs`, which fails for one that nobody has judged.
