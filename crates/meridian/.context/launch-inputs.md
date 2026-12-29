# What a launch takes from where an agent can write

A `workspace-write` agent writes in the checkout it works in. The next start there, by its owner or by another agent, reads some of
that. An agent without a sandbox isn't meant here: it does
all that its user can. This page says for each such thing what it can change of a later launch, and what holds it. **A new input gets its line here
before a launch reads it.** The settings of `meridian.toml` are judged one by one in `JUDGED` in `tests/config.rs`, which fails for a
key that nobody has judged.

There are three ways to hold one. Take the first that fits:

1. **The sandbox keeps the file as it is** (`Harness::project_files`, `UNTRACKED` in `config/load.rs`, git's own list in `sandbox.rs`).
   For what no agent has a reason to change.
2. **Its owner confirms each change** (`daemon/confirmed.rs`, one record of all of that for each project), from when a limited agent
   that may write there is first started. Before that nothing is kept or compared. For what an agent does change
   for its owner, in a file they both work on.
3. **Only the user can set it** (`UserOnly` and `UserAndLocal` in `config/schema.rs`). For what no project has to say.

| Input | What it can change of a later launch | What holds it |
|---|---|---|
| `meridian.toml`: `project.id` | which project it is on another machine, and so where a grant lies there | its owner confirms it |
| `meridian.toml`: the rest | see `JUDGED` | see `JUDGED` |
| `meridian.local.toml` | environment, directories, everything | kept by the sandbox, and ignored whole where git tracks it |
| `mars.toml`: `[agents]`, `[models]`, `[settings]`, any table that `mars_settings.rs` doesn't know | an agent's sandbox, tools, network and instructions, and which CLI runs it | its owner confirms it |
| `mars.toml`: `ONLY_AT_A_SYNC` in `mars_settings.rs` | nothing before `mars sync`, which its owner runs, and which writes `.mars/`. `[settings] min_mars_version` is read at a launch, but all it does is stop an older Mars | `live_what_mars_reads_only_at_a_sync_changes_no_launch` changes each with the real Mars, and fails when a launch goes by one. For the sync itself nothing; `docs/sandboxing.md` tells the owner to look first |
| `mars.local.toml` | the same as `mars.toml` | kept by the sandbox. Compared as well, since a directory below a root may be another's |
| `mars.lock` | the packages' model aliases and what they append to instructions, only while `.mars/machine.lock` isn't complete | then its owner confirms it, else Mars doesn't read it |
| a `mars.toml` that is new, or gone | another directory is the project that Mars reads, down to the user level | its owner confirms it |
| `.mars/` | everything: these are the agents that Mars has installed, and the skills, with what those bring along | kept by the sandbox |
| `.mars-src/` and packages by `path` | nothing before `mars sync` | nothing; `docs/sandboxing.md` tells the owner to look first |
| `mars.curated.toml` | what a list shows | nothing |
| `.claude`, `.codex`, `.mcp.json` and what else a CLI runs or obeys | hooks, servers and settings of the CLI | kept by the sandbox, in the checkout and in each project further in where any agent was started, limited or not. Elsewhere further down nothing: `docs/sandboxing.md` says so |
| `AGENTS.md`, `CLAUDE.md` and other texts that a CLI reads | what the next agent is told, also one without a sandbox | nothing; `docs/sandboxing.md` says so. It grants nothing |
| `.git/config`, hooks and what else has git run something | a program that runs as the user | kept by the sandbox |
| `.git/HEAD`, the index, refs and objects | which files are checked out, so also a committed `mars.toml` | writable, or nobody could commit. What is checked out is compared like any other file |
| a linked worktree's own `mars.toml` | nothing: Mars goes by the main checkout | not needed. Merged there, its owner confirms it |
| the task directory | where the CLI may write | it lies in what the caller was given (`limits.rs`), and a CLI starts at the project's root |

## While Mars reads

An agent that runs could put a file there for the moment that Mars reads it, and take it away again. So `Daemon::ask_mars` reads what
Mars goes by before and after, with each file's identity and time of change, and asks again where they differ. A link in the place
of one of these files is refused, since where that leads can change with no file changed.

## What a limited agent asks for itself

Its request names no program, no arguments and no environment: what it starts gets the login shell's. The name of the agent it
wants is a plain name, never a path, and that profile only narrows what the caller has. Files that it names are read as the agent could read
them (`read_for_agent`). `config reload` from an agent reads the settings again and confirms nothing (`is_owner`), and tells it what its
owner still has to confirm.

## What is accepted

- **What is there when the first limited agent comes counts as it is.** Nothing is known of a project before that, so a clone can bring
  agents without a sandbox. Its owner has cloned it, and starts them.
- **The owner's own edits have to be confirmed too**, once a limited agent has worked there: nothing says who wrote a file.
- **A limited agent in a linked worktree counts as one in the main checkout**, though it can only read that one: its commits end up
  there. One that only reads counts nowhere, since it writes nothing, and what it starts gets no more than it has.
- **A session that the released Meridian holds to a sandbox is known from its first request here.** By then it may have
  written the files. So neither its `project.id` nor anything that Mars goes by is taken before the owner has confirmed it
  (`Daemon::remember_session`). What such a session writes without ever asking for something here isn't known to be its doing.
