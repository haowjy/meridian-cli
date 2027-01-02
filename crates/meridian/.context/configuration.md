# Configuration, Mars and git

The settings of a person and of a project, what Mars says of an agent and its skills, and what git is asked.

## Settings

- **`config.toml` holds what the person sets, and nothing here writes to it.** What a command finds out is this machine's state and
  goes in Meridian's own directories, as which hub it is in does (`hub/device.key`).
- **`[env]` of `meridian.toml`, the folders in its `[workspace]` and its contexts in a clone or leading out of the project count only once their owner has said yes to the
  project** (`Agreed` in `config/schema.rs`), since a clone brings them too, and no list of harmless variables is ever complete. It is one
  question for each project, in every approval mode, and its answer also covers what changes there later. The config layer reads them into
  `CompiledConfig::project_env` and `project_folders`. Contexts also appear in the settings; `Contexts::get` leaves out those that don't count.
  `Daemon::configuration` alone applies the answer (`daemon/confirmed.rs`). So get a project's configuration from `Daemon::configuration`,
  never from `ConfigStore`.
- **A setting that holds a secret says so in its row of `KEY_CATALOG`** (`secret`), or `config show` gives it to every
  agent.
- **A `meridian.local.toml` that git tracks is ignored whole** (`git::tracks`, asked by `config/load.rs`): a clone brought it. That is the one
  place where git is run, without what the repository's settings would have it run. Git's answer isn't among what is watched
  for changes, so a new one counts from the next `config reload`.

## Agents and skills

- **What skills bring along is Mars's to say, and its text is passed on as it is** (`prompt_surface.system_instruction` has the skills in it
  already), but for its last section on how to report (`without_report` in `launch.rs`): in a chat that is false, and a spawn is told it in its first message. A recipe has them as they were asked for (`Recipe::skills`), so that Mars says it anew when a thread is built again.
- **Mars is asked by `Daemon::profile` alone** (`daemon/launch.rs`), for an agent and for skills alike.

## git

- **Ask `git::is_checkout` whether a directory is one, never whether there is a `.git`**: an empty one is none to git.
- **A `.git` file proves nothing by itself**, since anybody can write one. It leads to a repository only if that has the worktree at this place.
