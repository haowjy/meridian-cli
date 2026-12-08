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
`meridian spawn`, in this shape:

```bash
meridian -C /absolute/project -a AGENT \
  --work WORK_ID \
  --task-dir /absolute/task/directory \
  --prompt-file /absolute/work/directory/prompts/handoff.md \
  --from cNNN
```

Write every reference as its concrete value because the user's new terminal does not
inherit this session's shell variables. `-C` is the project's root directory, the
`$MERIDIAN_PROJECT_DIR` in your capabilities block: the directory `meridian` runs in, never
the one that holds the work directory. `--task-dir` is the task directory, where the work
happens, when that is not the project root (a git worktree, for example).
Pass your chat ID as `--from`: `$MERIDIAN_CHAT_ID`, which a restricted shell can't
expand, so copy it from your capabilities block. The new lead's prompt then lists how
to catch up on this session: its work item, the end of its log, search.

A chat or spawn ID issued since Meridian 0.28 names the same session from any project, so
`--from cNNN` works under `meridian -C <other project>`: the new lead reads this session's
report and log from its own project. Work items belong to one project, so for a lead in
another project leave `--work` out. An ID issued before 0.28 counts per project and names
nothing or a different chat there: leave `--from` out and have the brief name the origin with
`meridian -C <origin project> session log cNNN --tail 20`.

`--from` in the same project attaches the new lead to this session's work item; `--work` names another
existing item instead. A lead on separate work has no item yet: leave `--work` out, and
have the brief tell it to start its own with `meridian work start`.
