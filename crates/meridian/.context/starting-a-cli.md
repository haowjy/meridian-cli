# Starting a CLI

What has to hold before a CLI starts, and which instructions its conversation goes by. `clearance.rs`, `launch.rs`, `spawn_start.rs`
and `chat_start.rs` do this.

## Before it starts

- **A login shell and Mars run only for what isn't refused already** (`Daemon::may_begin`, `Daemon::woken`). Both are asked
  again after them, since an answer from before an `await` is old.
- **`Daemon::clear` asks the owner about `[env]`, and nothing foresees that** (`unanswered` in `daemon/confirmed.rs`). The error becomes a
  question (`ask_instead`), and the client makes the same request again after the answer. **So nothing lasting may be done before the
  start is past `clear`**: no line in a journal, no handle, no request key. **A value of a variable goes into `EnvReview` and into no
  error, warning or log.**
- **A CLI is asked for its version only where the option for it may be needed** (`Launching::may_lack`).
  One that is too old, or doesn't say, starts without it, and whoever asked is told that the old ones may stay. Decide and
  ask about the recipe that is started, never the one before it.

## What a conversation goes by

- **Which instructions a conversation has is journaled with its thread** (`State::instructions_held`, by the name in
  `inputs/`), and `State::may_lack` alone says from that whether the next process has to give them anew. Unknown counts
  as lacking, so a kill between giving them and the record gives them twice and never not at all.
- **To have none is known like any other text**, under an empty name (`Recipe::instructions`), and an agent is told when its
  instructions are taken away. Never take an absent name for that: it means that nobody knows.
- **Only the start of a thread's first conversation says what that holds.** Any other start may fail, or go on with one that
  has another text, so it counts once the CLI said it. A CLI's log says it with the name that was sent
  (`HarnessEvent::InstructionsHeld`): the recipe may be another by the time the log is read.
- **How a CLI is given them is the adapter's** (`NewInstructions`). The daemon names no CLI for it, and sets
  `LaunchRequest::instructions_changed` only where they are lacking: a session that changed nothing starts as ever and keeps
  its cache. So a text that is made for a launch must be the same each time: no date, number or path that changes.
