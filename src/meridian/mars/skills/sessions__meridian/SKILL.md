---
name: sessions__meridian
description: When what the human chose, or other context, must be recovered from past sessions.
---

# Session Mining

What the human chose, and why, often lives only in conversation. Compaction makes it
expensive to recover, so look before the next implementation or documentation step
starts. Skip mining when your brief already carries the rationale; otherwise skim
current artifacts and mine only the gaps.

## Start at Your Launcher

`$MERIDIAN_CHAT_ID` is the chat of the conversation that launched you: your own chat
if you are a primary session, your parent's chat if you are a spawn, so it is not the
root at depth two or more. A primary's capabilities block gives its `cNNN` value; a
spawn's `# Meridian spawn` block gives its launcher's. Use that literal in restricted
shells. To reach the root, walk up: `meridian spawn show <spawn ID>` prints a `Parent`
line, so repeat on each parent until it has none; the last spawn's chat is the
root's. Pass any chat or spawn ID you find to `session log`. If the chain is cut
or the brief names a different session, ask your caller. Begin with recent context:

```bash
meridian session log cNNN --tail 20
```

`session log` shows the conversation: the user's messages and the assistant's
replies. Add `--tools` for tool calls and their output and for messages a plugin,
hook, task notification, peer or Meridian itself injected (labelled Injected, so a
keepwarm ping, a peer message or an idle nudge never reads as the user). The default
page is about 8 KB: the newest entry, or the one `--around N` names, gets most of it,
and the others are previews. A cut preview ends in the command that opens it. Run that
command rather than piping the page through `grep`, `tail` or `cut`.

To see what the human decided, list their messages, then read one beside the reply
it answered:

```bash
meridian session log cNNN --user --tail 40
meridian session log cNNN --around 649
```

Entries are numbered once across the whole session, and hidden entries leave gaps,
so a number means the same entry in every view and after every compaction. The
header lists where each compaction starts; `--segment N` jumps to the start of
segment N, and the footer prints the previous and next segment's command.

Search when you know the term or decision:

```bash
meridian session search "decision text" cNNN
meridian session search "auth" --work WORK_ID
meridian session search "shape" --workspace
```

Run the `Open:` command printed for a hit instead of rebuilding a window. It adds
`--tools` when the hit may sit in an assistant step's tool output.
For interrupted or multi-day work, list all related sessions first with
`meridian work sessions WORK_ID --all`.

A search of one session reads it to the end. `--work WORK_ID` on a work item of up
to 100 sessions reads every session the index lacks, for up to 10 seconds. A corpus
search that prints
`Searched N/M sources (incomplete: ...)` never looked at the rest, so no match
there says nothing about them. When it stopped at its time limit, it adds a line.
If everything it missed is in one project, the line names the
`meridian session index rebuild` that indexes that project in one run; across
several roots it points at `meridian session index rebuild -C <project>` for the
project you need. `meridian session index status` counts what is indexed. The Meridian tool
runs status but refuses rebuild, so from Codex or agy ask the person to run it, or
narrow instead. To narrow, list the work's sessions and search each by reference.
`--limit N` keeps a search to N matches; use it through the Meridian tool, whose
output you can't pipe to `head`:

```bash
meridian work sessions WORK_ID --all
meridian session search "auth" cNNN --limit 20
```

The human's answers are often short ("yes, fix them all") and share no words with
the topic. Search for the topic, find the hit in the agent's question, and read the
turns after it without `--tools`, which buries a short reply under tool calls:

```bash
meridian session log cNNN --around N
```

## Delegate Bulk Reading

For long histories or several sessions, have a session-mining agent find the passages,
if one is listed: pass a prompt file with the question and the session, spawn or work IDs
you know, then open the passages it returns and read them yourself. It is read-only: it
returns quotes in its report, so don't ask it to write files or run scripts. You know
the work and it sees only its brief, so the judgment of what was chosen stays with you.
If you are that agent, search directly rather than delegating. Read narrowly first,
widen only when the missing context requires it.
