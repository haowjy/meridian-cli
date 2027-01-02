# Who may do what

Who asks is settled in `callers.rs`. This is what they may do then, and what an agent may never decide for itself.

- **No token means the person only where the system doesn't show an agent behind the caller**
  (`Daemon::must_show_token`, once for each connection, before anything else). A caller below one of our CLIs is refused
  with the code `token_missing`, and so is a Python session there that shows only its own identity. Who works at a
  terminal there is a person and passes, and so does what has detached itself, such as a tmux server that an agent
  started. Look at a new CLI's tools for this: if it opens their terminals through a helper process with a session of
  its own, what runs there passes for a person. Commands that ask no daemon, `hub serve`'s own among them, see only the
  environment.
- **A message from an agent is marked with its sender** (`Caller::introduction`). Nothing else tells an agent that it
  isn't its user speaking.
- **An agent runs with all that its user can do, less what its profile denies.** What it may do unasked is its CLI's to hold it to
  (`daemon/policy.rs`); no sandbox of Meridian's does, so a check of where it reads or writes would only be in its way. What it may *ask of
  Meridian* is limited: whether it starts spawns, how deep, and how open they are. The two exceptions are held (`Caller::is_held`): an agent on
  another machine, and a session that Python Meridian holds to a sandbox.
- **A session in a sandbox of Python Meridian's can only look** (`Authority::Onlooker`), since what it starts or wakes here would be held
  to nothing. `identify` in `callers.rs` refuses it everything whose row in `registry.rs` doesn't say `looks()`: say that only of what
  changes nothing.
- **A profile that asks for a sandbox starts without one, and the start says so** (`Rules::ignored` in `daemon/policy.rs`).
- **An agent starts spawns only where its profile or its skills say so** (`mars::for_meridian`, the rule of the released Meridian). What they
  say is in `Recipe::limits`. A thread with no profile may spawn, unlike in the
  released Meridian.
- **Whoever starts an agent says how deep its spawns go, and its profile whether it may start any** (`Recipe::limits`). Neither touches the
  other's. The depth never grows past what the thread had at its birth (`State::at_birth`). A profile that is read anew
  (`config reload --force`, which is the owner's alone) can allow what the one before didn't, as a new session would get.
- **No agent starts, wakes or forks one that is more open than itself** (`Approval`: `confirm`, `auto`, open, from strict to open). This goes
  wherever the depth goes, as a part of the same `Limits`: `Caller::child` and `Caller::waking` say the most that a process gets, a thread
  keeps the most of its birth, and `RemoteStart` takes it to another machine. `policy::hold` alone makes of that what the process gets, which is
  the stricter of it and what was asked for. A note wakes an ended agent no more open than its sender is, though it asks for no work and
  leaves the depth alone. **Only the person's own `--approval` goes past it**, and for that one start. A session of Python Meridian's says nothing
  of its approval, and counts as open.
- **An agent on another machine says what is to be done and never how it is run.** It names no program, no argument and no directory
  (`Caller::may_say_how`, `Daemon::begin_there`), and nothing that it starts here gets an environment of its: take that from
  `Environment`, never from the request. Each would run what it likes here. A new field
  that decides how something runs goes into `NewSpawn::how`, or `ClientRequest::how` for what isn't a new spawn: this
  machine's requests and another one's (`Daemon::starter`) are both held to these.
- **What an agent can write decides nothing about what it may ask.** Its project is the one its thread was started in
  (`Daemon::base`), never what the files around its directory say. What only narrows (`[spawn]`) counts from
  the project's files for everyone, and so do `[timeouts]`; the `[context]` of an agent on another machine comes from the user's
  alone. A folder of `[workspace]` in `meridian.toml`, and a context of it that is in a clone, counts only once its owner has said yes to it, as
  `[env]` does, since a clone brings that: an agent in `auto` or `confirm` works in it without a question. Of such a context every agent is told
  all the same (`CompiledConfig::lets_into` is about the question alone).
  A new key that a project may set is judged in `JUDGED` in `tests/config.rs`, which fails for one that nobody has judged.
