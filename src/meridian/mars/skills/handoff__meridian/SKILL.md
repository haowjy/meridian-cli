---
name: handoff__meridian
description: When a handoff brief must launch a new interactive Meridian lead.
metadata:
  mode: primary
---

# Handoff Launch

Print the command that launches the new lead from its brief. The user starts the new
primary session; do not run the command yourself, except in the two cases below.

- **The user's instructions tell you to open a terminal for the lead, and how** (a herdr
  or tmux command, for example): open one with that command. Instructions that only say how,
  or say to open one when the user asks, are not enough. Meridian never opens terminals.
- **Nobody will steer the lead** and its result returns to you: spawn it with
  `meridian spawn -a AGENT` instead, and stay in touch with `meridian message`. The spawn
  names your chat, so it can ask you for decisions and report to you when it finishes.

If no brief exists, write one in the work directory's `prompts/` (a temporary file
without a work item): the goal, what the lead owns and what stays with you, the current
state, decisions and why, open questions, and the artifact paths to read first.

Choose the requested agent; if the choice is ambiguous, list agents with
`meridian mars list --kind agents` and ask. Print a root primary launch, not
`meridian spawn`, with no `-C`. In the same project, run from the project root:

```bash
meridian -a AGENT \
  --prompt-file /absolute/work/directory/prompts/handoff.md \
  --from cNNN
```

In another project, `cd` to that project's root first:

```bash
cd /other/project && meridian -a AGENT \
  --prompt-file /absolute/work/directory/prompts/handoff.md \
  --from cNNN
```

Write every reference as its concrete value because the user's terminal does not inherit
this session's shell variables. Copy your chat ID from your capabilities block for
`--from`: the new lead's prompt then lists how to catch up on this session (its work item,
the end of its log, search), in the same project or another.

- **`--work WORK_ID`**: In the same project, `--from` attaches the new lead to this
  session's work item; pass `--work` to attach to another item or create a new one
  (`--work NEW_SLUG`). If the new lead will choose its own name for separate work, omit
  `--work` and note in the brief that it starts on this session's item until it runs
  `meridian work start`. In another project, omit `--work` unless attaching to or creating
  an item there (`--from` still names this session's work directory by path).
- **`--task-dir /absolute/task/directory`**: Pass when the new lead should work in a
  directory other than the one it would otherwise get: a git worktree instead of the project
  root, or the project root when an inherited work item points to a worktree. `--from` does
  not copy this session's `--task-dir`; it only inherits a task directory recorded on the
  attached work item.
- **From your own shell**: `MERIDIAN_PROJECT_DIR` is set there and wins over `cd`, so a
  command your shell runs in another project needs `-C /other/project` (`meridian mars`
  doesn't: it uses the `mars.toml` in or above the current directory). A terminal the user
  types into doesn't have it and needs no `-C`.
