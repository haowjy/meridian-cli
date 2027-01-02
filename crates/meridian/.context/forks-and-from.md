# Threads that begin from others

A fork is a copy of a conversation. `--from` starts a new thread that is told where earlier ones stand (`daemon/from.rs`), and copies
nothing of a conversation.

## Forks

- **New and forked spawns begin on one path** (`Daemon::begin`). A fork differs in what it is given (`daemon/fork.rs`):
  its parent's recipe, `Recipe::fork`, and a note ahead of its task. A request holds a new spawn, a continued one or a
  fork as a variant of `SpawnFrom`, each with only the fields that it allows, so it can't give a fork another recipe.
- **A fork works where its parent does and may start what its parent may, no deeper and no more open** (`Copied::recipe_within`).
- **A fork has its parent's instructions and rules.** Where the parent has none yet, as a session of Python Meridian's that nothing here went on with
  ([importing.md](importing.md)), Mars is asked for the fork alone (`Copied::profile`): the parent's journal stays as the import wrote it.
- **A fork is on its parent's work item unless `--work` names another** (`Copied::work`), also when somebody on another item starts it.
- **A fork takes its parent's `Recipe` whole**, so a field that you add to `Recipe` is frozen with it. Whatever changes
  the beginning of the prompt loses the provider's cache, and with it what a fork is for. So all that is the fork's own
  goes into its first message, and an option that would change that beginning is refused (`FIXED_IN_A_FORK`).
- **Until `Recipe::resume` is set, a fork has no conversation**, and its thread's native ID is empty: never put the
  parent's there. From the first `native.bound` on, `resume` wins over `fork`.
- **`Daemon::fork` awaits nothing after its last look at the parent** (`to_copy`), so nothing changes between that and the
  fork's journal: whether the caller may copy the thread, its recipe, and whether it is in a tool call (`Execution::tools`).

## Sessions that start from earlier ones

- **What it is told of a source is what `spawn show` answers anyone who asks**, so it learns nothing that its caller couldn't ask
  for. Whatever you add to `Source::account` has to pass that. Never add a text of a turn, a message that hasn't arrived, or a
  path below `state/`. So the state is made for a `Reader::Successor`, and another machine makes it for a reader who isn't there
  (`Rest::of`). All that is taken from a source goes through `harmless` or `one_line`, or it could end the block.
- **Only what was chosen for the first source is taken over** (`State::chosen`), and only on this machine and in one project. What
  a spawn or a chat then starts with is settled in one place (`Daemon::settle`). A recipe therefore says what was chosen:
  `harness_chosen`, `model_override`, `effort_override`, `approval_override`. An agent in it always was. `recipe.model` doesn't say it: that may come from a profile. A new
  option of a launch goes into the recipe, `Chosen` and `Inherited`.
- **An approval is taken over only where it is stricter** than what the new session would get by itself (`Daemon::settle`).
- **Limits, `--program` and `--arg` are never taken over.** Those are the caller's, as for any new thread. Nor are `--skills`: they are
  for the one session that they were named for.
- **With an agent or skills, Mars decides what of it is used**, and what it skipped isn't recorded as chosen (`Profile::inherited`).
- **A chat gets its account as a held message** (`HeldMessage::handoff`), with its person's first prompt if that comes within
  `HELD_DAYS`: a later one would be misled by it. What a chat is started with (`-p`) leaves less room for it, as both go into one offer. A spawn gets it ahead of its task.
- **What a session came from is written on it alone**: `from_threads`, `forked_from`, and `moved_from` for one that its person went on
  in, as with `/clear`. The other way round is the index's table `successors`. A chat that shows a spawn's conversation isn't its
  successor.
- **`moved_from` needs the CLI's word that the conversation begins** (`ReportConversation::begins`). A person who goes to an older one with
  `/resume` does other work there, also when Meridian has never seen it. So whatever tells of a new CLI's conversations has
  to tell the two apart, and says nothing where it can't.
