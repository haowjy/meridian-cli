# Launch a new lead from a brief

Print the command that starts the new lead, and let the user run it. There are two exceptions:

- **The user's instructions tell you to open a terminal for the lead, and how**, such as with a
  herdr or tmux command. Then open one with that. Instructions that only say how, or say to do it
  when the user asks, aren't enough. Meridian never opens a terminal.
- **Nobody will talk to the lead**, and its result comes back to you. Then it is a spawn: `meridian spawn --bg --agent <agent>
  --prompt-file <brief>`.

If there is no brief, write one to `prompts/` in the work directory, or to a temporary file if you have no work
directory: the goal, what the lead owns and what stays with you, where things stand, what was decided and why, what
is open, and the paths to read first.

Take the agent that the user named. If it isn't clear which one is meant, look at
`meridian spawn subagents --all` and ask.

```bash
cd /the/project && meridian --agent <agent> --prompt-file /full/path/of/brief.md --from <your handle>
```

The user's terminal has none of your shell's variables, so write out every value. Your handle is in
`$MERIDIAN_CHAT_ID`. `--from` tells the new lead where this session stands and how to read it. In the
same project the lead also gets this session's work item and directory. `cd` decides the project, so for a lead in another
project, go to that one.

Add only what differs:

- **`--work <name>`** if the lead is to be on another work item than this session.
- **`--task-dir <path>`** if it is to work in another directory than this session, such as a git worktree.

If you open the terminal yourself, start it without this session's environment (for example, `hc run` starts clean). With `$MERIDIAN_NEXT_TOKEN` inherited from an agent's shell, Meridian refuses with `only a person may start a chat`, or `this session's process has ended` once this session is gone.
