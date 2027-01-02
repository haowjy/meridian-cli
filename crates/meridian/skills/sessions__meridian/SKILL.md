# Read past sessions

What the human chose, and why, often stands only in a conversation. Look for it before the work that depends on it
starts. If your brief or the work directory already has it, don't.

## Find the session

- Your own handle is `$MERIDIAN_CHAT_ID`. If you are a spawn, `meridian spawn show "$MERIDIAN_CHAT_ID" --json` has who started
  you as `parent`. Repeat that with the parent to get to the chat with the human.
- `meridian spawn list --view all --work <name>` lists the latest 20 spawns of a work item; pass `--limit <n>` for more.

## Read it

`meridian session log -h` has the flags, turn numbers and native CLI session IDs it accepts.

The human's answers are often short ("yes, fix them all") and don't name their subject. So go through them with
`--user`, then read each one that matters with `--around`, where the question stands that it answers.

## Long histories

For many or long sessions, start an agent that finds passages in them if `meridian spawn subagents` lists one. Give it the question and the
handles that you know. Then read the places that it names yourself: you know the work, and it knows only its
brief. If you are that agent, read them yourself.
