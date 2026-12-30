# What a launch takes from where an agent can write

A `workspace-write` agent writes in the checkout it works in. The next start there, by its owner or by another agent, reads some of
that. This page says for each such thing what it can change of a later launch, and what holds it, that is, keeps an agent from
using it to give the next one more. It is about limited agents only: one without a sandbox does all that its user can. The *owner* is the
person who runs Meridian. **A new input gets its line here
before a launch reads it.** The settings of `meridian.toml` are judged one by one in `JUDGED` in `tests/config.rs`, which fails for a
key that nobody has judged.

There are three ways to hold one. Take the first that fits:

1. **The sandbox keeps the file as it is** (`Harness::project_files`, `UNTRACKED` in `config/load.rs`, git's own list in `sandbox.rs`).
   For what no agent has a reason to change.
2. **Its owner confirms each change** (`daemon/confirmed.rs`, one record and one command, `config confirm`). For what an agent does change
   for its owner, in a file they both work on. `project.id` and what `mars.toml` holds agents to are known from when a limited agent
   that may write there is first started, and a change of them is refused; before that nothing is kept or compared. What runs a program (`[env]`)
   counts only after a yes in every project, since a clone brings it too. Until then, and after a no, a start goes without it.
3. **Only the user can set it** (`UserOnly` and `UserAndLocal` in `config/schema.rs`). For what no project has to say.

| Input | What it can change of a later launch | What holds it |
|---|---|---|
| `meridian.toml`: `project.id` | which project it is on another machine, and so which directory there a grant means | its owner confirms it. Starts on this machine don't wait for that |
| `meridian.toml`: `[env]` | any program that a CLI or its tools run, and where they connect | its owner confirms it, in every project |
| `meridian.toml`: the rest | see `JUDGED` | see `JUDGED` |
| `meridian.local.toml` | environment, directories, everything | kept by the sandbox, and ignored whole where git tracks it |
| `mars.toml`: `[agents]`, `[models]`, `[settings]`, any table that `mars_settings.rs` doesn't know | an agent's sandbox, tools, network and instructions, and which CLI runs it | its owner confirms it |
| `mars.toml`: `ONLY_AT_A_SYNC` in `mars_settings.rs` | nothing before `mars sync`, which its owner runs, and which writes `.mars/`. `[settings] min_mars_version` is read at a launch, but all it does is stop an older Mars | `live_what_mars_reads_only_at_a_sync_changes_no_launch` changes each with the real Mars, and fails when a launch goes by one. For the sync itself nothing; `docs/sandboxing.md` tells the owner to look first |
| `mars.local.toml` | the same as `mars.toml` | kept by the sandbox at the root of a checkout. Compared with what is confirmed as well, since an agent may have made a project in a directory below |
| `mars.lock` | the packages' model aliases and what they append to instructions, only while `.mars/machine.lock` isn't complete | its owner confirms it. Once that file is complete, Mars doesn't read this one |
| a `mars.toml` that is new, or gone | Mars reads the nearest one above, else the user's own, so another project's agents count | its owner confirms it |
| `.mars/` | everything: these are the agents that Mars has installed, and the skills, with what those bring along. Meridian itself reads `mode` and `capabilities.spawn` in an agent's file there, for its right to start spawns (`mars::gives_spawns`) | kept by the sandbox |
| `.mars-src/` and packages by `path` | nothing before `mars sync` | nothing; `docs/sandboxing.md` tells the owner to look first |
| `mars.curated.toml` | what a list shows | nothing |
| `.claude`, `.codex`, `.mcp.json` and what else a CLI runs or obeys | hooks, servers and settings of the CLI | kept by the sandbox, in the checkout and in each project further in where any agent was started, limited or not. Elsewhere further down nothing: `docs/sandboxing.md` says so |
| `AGENTS.md`, `CLAUDE.md` and other texts that a CLI reads | what the next agent is told, also one without a sandbox | nothing; `docs/sandboxing.md` says so. It grants nothing |
| `.git/config`, hooks and what else has git run something | a program that runs as the user | kept by the sandbox |
| `.git/HEAD`, the index, refs and objects | which files are checked out, so also a committed `mars.toml` | writable, or nobody could commit. A `mars.toml` that was checked out is compared with what is confirmed like one that was edited |
| a linked worktree's own `mars.toml` | nothing: Mars goes by the main checkout, also for a start from outside of any project (`mars_directory`) | not needed. Merged there, its owner confirms it |
| the report and description of a session that another starts `--from` | what the next agent is told, also one without a sandbox | nothing: it is marked as information, can't end its own block (`from.rs`), and grants nothing. The agent, harness and model that are taken over come from the journal, which no agent writes, and are what the source's own caller asked for |
| the task directory | where the CLI may write | it lies in what the caller was given (`limits.rs`), and a CLI starts at the project's root |

## While Mars reads

An agent that runs could put a file there for the moment that Mars reads it, and take it away again. So `Daemon::ask_mars` reads what
Mars goes by before and after, with each file's identity and time of change, and asks Mars again where they differ. A link in the place
of one of these files is refused, since where that leads can change with no file changed.

## What a limited agent asks for itself

Its request names no program, no arguments and no environment: what it starts gets the login shell's. What a chat's
server keeps of its person's variables (`BEFORE_MERIDIAN_NEXT`, `limits.rs`) is in that environment as well, so an agent's word for it counts for
nothing either. The names of the agent and the skills that it
wants are plain names, never paths, and the profile and skills that they stand for only narrow what the caller has. Files that it names are read as the agent could read
them (`read_for_agent`). `config.review` and `config.confirm` are the owner's alone (`OWNER_CONFIRMS` in `registry.rs`). `config reload` confirms nothing for
anybody, and names what is still to be confirmed.

## What is accepted

- **What is there when the first limited agent starts counts as confirmed.** Nothing is known of a project before that, so a clone can
  bring agents without a sandbox. It is its owner who cloned it and starts them.
- **The owner's own edits have to be confirmed too**, once a limited agent has worked there: nothing says who wrote a file.
- **A limited agent in a linked worktree counts as one in the main checkout**, though it can only read that one: its commits end up
  there. One that only reads counts nowhere, since it writes nothing, and what it starts gets no more than it has.
- **A session that the released Meridian holds to a sandbox is known from its first request here.** By then it may have
  written the files. So neither its `project.id` nor anything that Mars goes by is taken before the owner has confirmed it
  (`Daemon::remember_session`). What such a session writes without ever asking for something here isn't known to be its doing.
