# Where an agent works, and where its CLI starts

The task directory, the start directory and the project, and who tells an agent of them.

- **A thread records three paths**: `project_root`, absent outside of any project; `task_dir`, where its agent works; and
  `cwd`, where its CLI's process starts. In a project `cwd` is the root, for a linked worktree the main checkout. There
  the CLIs find what Mars lays, and no worktree or other repository gets its hooks run by being a start directory.
- **Ask which of the two a new piece of code means.** Limits, lists, and what a spawn gets by default go by `task_dir`.
  Only what the CLI itself looks up goes by `cwd`: its skills, hooks, trust and saved sessions.
- **`choose_cwd` in `places.rs` alone picks `cwd`, once, for a new thread.** Whatever goes on with a thread or forks it takes
  the thread's own `Places`: most CLIs find a session only from the directory it began in.
- **An agent's own shell stands in `cwd`, so its directory never says where the agent works.** A request carries it as
  `caller_dir`. `Daemon::base` says which project an agent is in and where what it starts works by default, and
  `Daemon::placed` adds what the request names. The project never follows from `--task-dir`. The one exception is a start
  from another machine that names a directory, as nothing else says there which project is meant.
- **Where a spawn works is settled in `daemon/placed.rs` alone**, by the first of these that there is: `--task-dir`; with `--work`, that item's own directory
  and else the project; the directory that its parent was given by name, at its start or by `task-dir set` (`State::task_dir_named`); that of
  its parent's item; and where its parent works. With `--work` it is never the parent's own place, which may be for other work. An item's directory that
  isn't on this machine is passed over with a warning.
- **`task-dir set` and `work switch` move no running agent.** They say where what it starts works from then on. Its own instructions, links in
  its context and its next process's `cwd` stay as they were.
- **Whoever told an agent where it works says where its children go, and `Daemon::told_by` alone says who that is.** For
  Claude, Pi and `agy` it is the process, which is told once for all of its conversations. For a chat with a server (Codex, OpenCode) it is the conversation's
  own thread, whichever TUI shows it, as its history keeps what it was told first. Limits are always the process's, so a child
  may be refused where the agent works.
- **Who tells such a conversation is decided once, before it opens** (`Daemon::chat_instructions`), from the ID that the
  request goes on with: the thread that has it, or else the TUI's own. The places are settled as for `--continue`, and `Daemon::visit` has the agent told of a directory that is gone. The log
  says the decision with the conversation (`told_by`), and `Daemon::visit` records that thread's recipe. Decide nothing by
  what the CLI answers: by then the agent has its text. OpenCode opens one without a request, so there it is the first that has the
  agent do something, which waits (`shim/opencode.rs`).
- **Only a start that is made for a conversation changes what it goes by** (`goes_on_by` in `callers.rs`): `--continue`, `attach --tui` or a spawn's next
  process. A TUI that was started to show it gives it that launch's recipe, though its thread's last one is older. One that comes to it by `/resume` gives it its
  own thread's, with the instructions that it is known to hold. Never read `State::process`'s recipe for this yourself: what `attach --tui` gave isn't in there.
- **A conversation there that no thread has goes by the TUI that opens it first**, for its text and its children. Its
  history gets that text, as it may tell of another directory: a copy made by `codex fork`, a session of a bare `opencode`, or the chat of another
  Meridian home. If this TUI's agent is told nothing, the history gets that. Limit: where two TUIs open the same one at the
  same moment, each tells it its own, and the journal has the one whose log was read last, which may not be the last in
  the history.
- **Limit: a Codex that is frozen for longer than `ASK_LIMIT` may still write the text that nobody waits for any more.** If
  the session went on elsewhere meanwhile, that older text is then the last one in its history, and the journal doesn't know.
- **Limit: a Claude conversation that `/resume` opens in another chat's window has its own first text**, while its children
  go by the window's directory. A window that was started with changed instructions tells it the same as its own agent,
  and Claude's hook then tells the person how to open it with those of its own (`Daemon::goes_by_another`).
- **A thread whose task directory is gone goes on in `cwd`** (`Places::settle`), whoever starts it and by whatever way. Worktrees are removed once their work is merged,
  and most of what is asked of such a session later is a question: of one person's 8,233 old sessions, 3,854 had only that directory missing. The CLI itself still finds
  the conversation, as it goes by `cwd`.
  - **The thread keeps its `task_dir`, and each start looks anew.** `Places::task_dir_gone` says only where that one process works. So a worktree that is made
    again counts from the next start on. Where a process works is `Places::works_in()`; take `task_dir` only for what the thread keeps.
  - **Its agent is told at each such start** (`briefing::place_notice`), and not that the directory is there again: a spawn ahead of its message, a chat by a held message with
    its person's next prompt. Its instructions still name the thread's own directory, so they and the prompt cache stay the same.
  - **Without `cwd` nothing goes on**, as most CLIs wouldn't find the conversation elsewhere. Nor does a new spawn start in `cwd` because its parent's directory
    was removed meanwhile: that is refused, as nobody would tell its agent.
- **`places.rs` alone looks at such a directory.** A saved one that is now a file, or leads somewhere else, is refused:
  never follow it, as the agent was told of the old one. So a path stays a `Place`, saved or named just now, until it is
  looked at for the last time. Don't take the bare path out before that, and don't look at one that the request doesn't use.
- **A session's `MERIDIAN_PROJECT_DIR` is its `project_root`** (`briefing::give`), for a command that works without the daemon and
  runs outside of any project. An agent can change it, as it can every variable that it is given, so the daemon never asks for one, but of a Python session.
- **An agent is told where it works by `briefing.rs`.** A spawn gets the path in its first message and only the variable
  in its instructions ([starting-a-cli.md](starting-a-cli.md)); a chat gets the path in its instructions, since nobody writes its first message. The text names the instruction files of the task directory and doesn't
  quote them: in a worktree the CLI has mostly loaded the same file from the main checkout, and a quote would leave out imports and rules.
- **No agent of ours works in a clone that Meridian keeps in sync** (`synced_clone` in `clones.rs`), as its changes would be committed and pulled
  over. A spawn is refused there, and a chat is warned.
- **Each thread has a directory for a CLI that reads its instructions only from files**, `threads/<handle>/instructions`
  (`LaunchRequest::own_dir`, given by the shim). The engine replaces what is in it at every launch, so keep nothing there.
- **A relative path of `-f` / `--file` is taken from the directory the command runs in** (`Reading::reference` in `command/start.rs`),
  like `--prompt-file` and `--system-prompt-file`, and never from `--task-dir` or the directory the daemon chooses. Python Meridian
  takes `-f` from the task directory instead.
