---
name: sessions__meridian
description: When what the human chose, or other context, must be recovered from past sessions.
---

# Session Mining

What the human chose, and why, often lives only in conversation. Compaction makes it
expensive to recover, so look before the next step of the work starts. Skip mining when your brief already carries the rationale; otherwise skim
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
meridian session log cNNN --tail 8
```

`session log` reads by **turns**: each user prompt, each idle injected message (a finished
spawn, peer message or wake, labelled `injected`), each setup/compaction summary, and all of
the assistant's work until the next input is one numbered turn. Each turn prints its last
message whole, and the default page stays within 8 KB by showing fewer turns rather than
cutting text; navigation (`Earlier:`, `Later:`, segment jumps) sits in the header. When an
assistant turn has hidden work, one line under its reply counts it and prints the `--expand`
command:

- `--expand N` pages through turn N's numbered items (`N.K`: earlier messages, tool calls,
  mid-turn injected messages) within 8 KB.
- `--expand N.K` prints one item in full (whole tool input and output, or whole message).
- `--tools` lists only tool calls (whole session by default, or the given range), paged by item
  within 8 KB, one line each (`N.K verb target`); `--from`/`--before`/`--around` accept `N` or `N.K`.

To see what the human decided, list their turns, then read one beside the reply it answered:

```bash
meridian session log cNNN --user --tail 20
meridian session log cNNN --around 42
```

Turns are numbered once across the whole session, so a number means the same turn in every
view and after every compaction. The header lists where each compaction starts; `--segment N`
scopes to segment N (opening at its start unless positioned) and prints the previous and next
segment's command, with `Earlier:` / `Later:` staying inside the segment.

Search when you know the term or decision:

```bash
meridian session search "decision text" cNNN
meridian session search "auth" --work WORK_ID
meridian session search "shape" --workspace
```

Run the `Open:` command printed for a hit (`--around N` for a turn hit, `--expand N.K` for an
item hit) instead of rebuilding a window.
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
turns after it:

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
