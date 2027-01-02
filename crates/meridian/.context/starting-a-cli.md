# Starting a CLI

What has to hold before a CLI starts, and which instructions its conversation goes by. `clearance.rs`, `launch.rs`, `spawn_start.rs`
and `chat_start.rs` do this.

## Before it starts

- **A login shell and Mars run only for what isn't refused already** (`Daemon::may_begin`, `Daemon::woken`). Both are asked
  again after them, since an answer from before an `await` is old.
- **What the agent is held to is worked out anew at each start, in `daemon/policy.rs` alone** (`hold`, called by `Daemon::clear`): from the profile
  as Mars gave it to this conversation (`Recipe::policy_hash`), the settings and what was chosen by hand.
  It goes into `inputs/` as an engine's `Policy` (`Recipe::held_to_hash`), and shim, chat client and hook read it there. One that can't be read is
  no agent that is held to nothing: the start fails, and the hook refuses each call.
- **With a profile the effort is what Mars says, also where it names none** (`policy::hold`): Mars was told of `--effort` and a chat's settings,
  and moves it to a level that the model has. `agy` refuses one that isn't the one in the model's name.
- **What a CLI can't be held to is said at a new start, a takeover and with a new profile** (`Cleared::policy_notes`), not with each message
  that wakes it.
- **The hook `meridian hook <cli> pre-tool-use <file>` asks no daemon, and answers only to refuse or to have the person asked** (`hook::decide`). Every CLI lets a call run
  whose hook is late, so it refuses by itself after `DECIDES_WITHIN_SECS`. Its words are in the settings of running CLIs, so a later build
  has to take them too.
- **`Daemon::clear` asks the owner about `[env]` and the project's folders, and nothing foresees that** (`unanswered` in `daemon/confirmed.rs`). The error becomes a
  question (`ask_instead`), and the client makes the same request again after the answer. **So nothing lasting may be done before the
  start is past `clear`**: no line in a journal, no handle, no request key. **A value of a variable goes into `EnvReview` and into no
  error, warning or log.**

## What an agent is told and given

- **`daemon/briefing.rs` has all of it**: the standing instructions behind the agent's own, a spawn's first message, the variables and the link. It names
  no command that this program lacks, and agents run them in their shell, whatever tool a chat has.
- **What can differ between two spawns of one agent goes into the first message**: the handle, who started it, its paths. What is in the
  instructions follows from the project and the profile, or the second spawn pays for the whole prompt again.
- **Instructions that were given by hand (`--system-prompt-file`) come between the agent's and Meridian's**, and are kept by themselves too
  (`Recipe::by_hand_hash`): the rest is made anew for another model, agent or `config reload --force`, and they have to be in it again.
- **An agent takes the place of the CLI's own prompt in Claude and Codex** (`LaunchRequest::agent`), at every start, a `--continue` and a fork
  too: neither CLI remembers it. Without an agent the CLI's own stays, and ours are added.
- **A chat's text names no handle and no link**, as `/clear` and `/resume` go on with the same instructions in another conversation. Its variables are those of
  the thread that it was started for.
- **The work item's link is what an agent writes down**, so that the path stays right when the item moves. Each start sets it
  (`Links::publish`) and so does `work start` or `work switch` inside of a session, and every agent may write in the directory of the links (`add_folders`), which is there from the first link on.
  `give` writes nothing, so that a dry run can show what it gives. A spawn's work link changes around its journal entry:
  `start_process` removes an obsolete link before the entry and publishes the new one after. A failed start can leave a link missing, never pointing to the wrong work.
- **The CLIs' settings call `meridian` for Python Meridian too** (status line, hooks, a tool in `agy`), and in a session of ours that is this program. `main.rs`
  answers these: a new one that Python installs has to be added there, or each session shows its error.

## What a conversation goes by

- **Which instructions a conversation has is journaled with its thread** (`State::instructions_held`, by the name in
  `inputs/`), and `Recipe::may_miss_in` alone says from that whether the next process has to give them anew. Unknown counts
  as lacking, so a kill between giving them and the record gives them twice and never not at all.
- **To have none is known like any other text**, under an empty name (`Recipe::instructions`), and an agent is told when its
  instructions are taken away. Never take an absent name for that: it means that nobody knows.
- **Only the start of a thread's first conversation says what that holds.** Any other start may fail, or go on with one that
  has another text, so it counts once the CLI said it. A CLI's log says it with the name that was sent
  (`HarnessEvent::InstructionsHeld`): the recipe may be another by the time the log is read.
- **How a CLI is given them is the adapter's** (`NewInstructions`). The daemon names no CLI for it, and sets
  `LaunchRequest::instructions_changed` only where they are lacking: a session that changed nothing starts as ever and keeps
  its cache. So a text that is made for a launch must be the same each time: no date, number or path that changes.
- **`--dry-run` goes through all of a start but its first line on disk** (`daemon/dry_run.rs`), and the CLI is planned by what plans the real
  one: the shim's `plan` for a spawn, `plan_tui` for a chat. So add what a start checks, warns of or passes before that line, and it
  shows there too. The launch's own texts aren't on disk then, so the shim's `plan` is given how to read them. Its answer has no secret:
  no variable's value, and for what `LaunchPlan::shown_args` leaves out of a CLI's settings, which have parts of the person's own.
  The option is a field of the start, not of its own request, so that an older daemon refuses it instead of starting.
- **Mars is the one beside Meridian's own program, else the one on the `PATH`** (`mars::beside`), for the daemon and for `meridian-next mars` alike.
