# Read past sessions

What the human chose, and why, often stands only in a conversation. Look for it before the work that depends on it
starts. If your brief or the work directory already has it, don't.

## Find the session

- Your own handle is `$MERIDIAN_CHAT_ID`. If you are a spawn, `meridian spawn show "$MERIDIAN_CHAT_ID" --json` has who started
  you as `parent`. Repeat that with the parent to get to the chat with the human.
- `meridian spawn list --view all --work <name>` lists the spawns of a work item.
- An ID that a CLI gave its session works too, also for one that Meridian didn't start.

## Read it

```bash
meridian session log <session>                     # the newest turns
meridian session log <session> --user --limit 20   # what the human said
meridian session log <session> --around 42         # turn 42 with the turns beside it
meridian session log <session> --expand 42         # the tool calls of turn 42
```

A turn keeps its number, also after the conversation is summarized, so you can name a place by it. The first lines of each page have
the commands for the turns before and after.

The human's answers are often short ("yes, fix them all") and don't name their subject. So go through them with
`--user`, then read each one that matters with `--around`, where the question stands that it answers.

## Long histories

For many or long sessions, start an agent that finds passages in them if `meridian spawn subagents` lists one. Give it the question and the
handles that you know. Then read the places that it names yourself: you know the work, and it knows only its
brief. If you are that agent, read them yourself.
