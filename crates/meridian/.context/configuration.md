# Configuration, Mars and git

The settings of a person and of a project, what Mars says of an agent and its skills, and what git is asked.

## Settings

- **`config/edit.rs` is the one place that writes to the person's `config.toml`.** Never write the file from parsed
  settings. Python Meridian writes it too, so it is read and written under the lock that both take.
- **`[env]` of `meridian.toml` counts only as its owner has said yes to it** (`Agreed` in `config/schema.rs`), in every project, since a clone
  brings one too, and no list of harmless variables is ever complete. The config layer reads it into `CompiledConfig::project_env` and nowhere
  else, and `Daemon::configuration` alone merges it, by the record of `daemon/confirmed.rs`. So get a project's configuration from
  `Daemon::configuration`, never from `ConfigStore`.
- **A setting that holds a secret says so in its row of `KEY_CATALOG`** (`secret`), or `config show` gives it to every
  agent.
- **A `meridian.local.toml` that git tracks is ignored whole** (`git::tracks`, asked by `config/load.rs`): a clone brought it. That is the one
  place where git is run, without what the repository's settings would have it run. Git's answer isn't among what is watched
  for changes, so a new one counts from the next `config reload`.

## Agents and skills

- **What skills bring along is Mars's to say, and its text is passed on as it is** (`prompt_surface.system_instruction` has the skills in it
  already). A recipe has them as they were asked for (`Recipe::skills`), so that Mars says it anew when a thread is built again.
- **Mars is asked by `Daemon::profile` alone** (`daemon/launch.rs`), for an agent and for skills alike.

## git

- **Ask `git::is_checkout` whether a directory is one, never whether there is a `.git`**: an empty one is none to git.
- **A `.git` file proves nothing by itself**, since anybody can write one. It leads to a repository only if that has the worktree at this place.
