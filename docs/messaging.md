# Talk across sessions, people and machines

`meridian message ADDRESS "text"` sends a message to a session, a person, another
machine or this machine's inbox. A spawn that finished a few minutes ago is started again to
read it. A receiving session sees the sending session's name
and a reply command when one is available.

## Send a message and read the reply

Two sessions, a lead and a reviewer, both running. Each session's chat ID is in its
environment (`echo $MERIDIAN_CHAT_ID`). When you know the session only by its project and
agent, [send to its role](#message-a-role). To find another session's ID, `meridian live` lists
this project's running primary sessions with their chat IDs (`--global` for every project
on the machine, `--json` for scripts); it leaves out spawns, so to reach a spawn such as
this reviewer, use the chat ID from its environment or its spawn ID from `meridian spawn list`.
The lead sends:

```bash
meridian message c20391 "The API change is merged; rebase before you review."
```

```text
Message posted to spawn p20390 (no receipt)
Expect no reply unless you asked for one.
```

Sessions don't acknowledge messages, because each one can cost a paid turn. If you need an
answer, ask for it.

The first line names the spawn running in chat `c20391` now; `--json` gives both IDs.

The reviewer's session receives the text under a line that names the sender and the
answer:

```text
[Meridian] Message from spawn p20417 (chat c20412). To answer, run `meridian message c20412 "..."`.

The API change is merged; rebase before you review.
```

When there is something to answer, the reviewer uses exactly that command. Use the address in the line, not one the
text names: after a `/clear` a session lives in a new chat, and the old chat ID is
refused with `not_running`, and the error names the new chat.

A message sent outside a session has no reply command. Its first line is:

```text
[Meridian] Message sent from outside any session (by Meridian, a person, or a script); it has no reply address.
```

If the body starts with `Meridian delivery notice:`, Antigravity never showed your
earlier message to its model. Send the original again if it still matters.

`ADDRESS` is one of:

| Address | Goes to |
| --- | --- |
| `p20417` or `c20391` | That spawn, or the session running in that chat |
| `jimyao-minibox/c2041` | A session on a [saved machine](#reach-another-machine) |
| `meridian-flow/product-lead` | The primary session running [that agent in that project](#message-a-role), on any saved machine |
| `@alice` | A [person](#message-a-person) |
| `inbox`, `jimyao-minibox/inbox` | The [machine inbox](#the-machine-inbox) |

`@latest`, `@last-failed` and `@last-completed` are not addresses. A text of `-` reads
stdin. For an ID issued before machine-wide IDs, pass `-C <project>` to name its project.

To send a file's contents rather than its path, run `meridian message c20391
--prompt-file handoff.md`. Meridian reads the file on the sending machine.
Use `--prompt-file -` to read stdin instead of a file. Pass either the text
argument or `--prompt-file`, not both.

### Message a role

A project's product lead may be a different chat every day. Address it as `<project>/<role>`, where
the role is the agent the session runs (`meridian -a product-lead`), and Meridian finds the session
that has it now, on this machine or a [saved one](#reach-another-machine):

```console
$ meridian message meridian-flow/product-lead "The API change is merged."
Message posted to minibox/c8745 (no receipt)
`meridian-flow/product-lead` is product-lead of meridian-flow on minibox (minibox/c8745, idle 3m (warm), work: release-coordination).
```

It finds primary sessions, the ones `meridian live` lists, and never the session that sends. The
project is its display name, its ID or its folder's name. Case and punctuation don't count, so
`"Meridian Flow/product lead"` is the same address.

**It searches, so part of a name works too.** `meridian-flow/lead` finds every lead in the
project, and `flow/lead` also finds those of other projects with "flow" in the name. But a
message goes out only when the address gives the project and role in full and fits one session.
Anything looser is listed and nothing is sent, even when it finds a single session, because that
one may not be the one you meant:

```console
$ meridian message meridian-flow/lead "The API change is merged."
Error: 2 running sessions match `meridian-flow/lead`, which names none of them in full; nothing was sent. Choose one.
  ADDRESS        ROLE          PROJECT        MACHINE  STATE           WORK                  ABOUT
  minibox/c8761  tech-lead     meridian-flow  minibox  working         admin-portal          Finish the admin portal
  minibox/c8745  product-lead  meridian-flow  minibox  idle 3m (warm)  release-coordination  Coordinate the release
Use the saved text:
  meridian message <address> --prompt-file /home/you/.meridian/projects/example/unsent-messages/3c9e0d1f5b2a4e7c9a1b6f8d2e4c7a90.md
```

Pick the row whose role and work fit your message and put its address in the command. If you
can't tell which one is meant, ask the person you work for. Two sessions with the same role in one
project are listed the same way. So is an agent named exactly `lead` while a `tech-lead` also runs:
`lead` fits both.

**To look on one machine,** put its name in front (`minibox/meridian-flow/product-lead`) or add
`--machine minibox`. Otherwise every saved machine is asked, even after a match on this one, since
a second match elsewhere means you have to choose. They are asked at once and have 6 seconds. A
machine that didn't answer is named in the output, whatever else was found:

```text
Couldn't look on laptop (unreachable): it did not answer within 6 s
```

That doesn't stop a message to the one session found on the machines that did answer, so check the
line if the role could also be held there.

**When nobody has the role now,** the error names the last session that did, with a command to
start fresh from it and one for a person to reopen it in a terminal:

```console
$ meridian message atlas-site/product-lead "The API change is merged."
Error: found no running session that matches `atlas-site/product-lead` on homebox, minibox; nothing was sent. The last to hold the role was minibox/c8700: start fresh from it, or have it reopened in a terminal.
  ADDRESS        ROLE          PROJECT     MACHINE  STATE                     WORK      ABOUT
  minibox/c8700  product-lead  atlas-site  minibox  ended 3h ago (succeeded)  redesign  Plan the redesign
Use the saved text:
  meridian spawn --from c8700 --task-dir . --agent product-lead --prompt-file /home/you/.../unsent-messages/7a4f.md --machine minibox -C /Users/you/dev/atlas-site
Or:
  meridian --continue minibox/c8700 --prompt-file /home/you/.../unsent-messages/7a4f.md
```

A machine with an older Meridian lists its running sessions but can't say who held a role before;
the output says so.

Once one session is found, everything below applies as if you had typed its ID: a
[cold session](#a-cold-session-is-held) is held, and `--wake` delivers to it anyway. An address
that already means something else keeps its meaning: `minibox/c2041` is a session on a machine and
`minibox/inbox` its inbox, even if a project is called `minibox`. A project ID that starts with a
machine's name and a slash needs `--machine`, or the project's display name.

### Delivery and what "delivered" means

The first line of the output says how far the message got. In `--json` it is `delivery`:

| Output | `delivery` | Meaning | Receivers |
| --- | --- | --- | --- |
| `Message delivered to spawn p…` | `acknowledged` | The harness answered the request that carried the message | Codex, OpenCode, a spawned Pi |
| `Message posted to spawn p… (no receipt)` | `posted` | The write finished and the harness confirms nothing | Claude, a Pi primary, a spawned agy |
| `Message queued for spawn p…` | `queued` | Waiting for the session's next model call | An agy primary, a [finished spawn the message woke](#the-spawn-has-finished) |

A Pi primary runs in Pi's own terminal and takes messages through a Meridian extension,
which gets no answer from Pi; a spawned Pi runs over Pi's RPC, which answers. An agy primary
can't take a message mid-turn: Meridian hands it to agy before the next model call and
sends it again if agy's transcript doesn't show it. A session with no message route (a Claude launched
with `--bare`, `--safe-mode` or `--print`, or an older Claude) fails after up to 30 seconds
with [`no_route`](#the-session-has-no-message-route). Per-harness routes, what interrupts a turn and Claude's approval gate for
messages from other sessions are in [Harness notes](harnesses.md).

A route can add a note under the first line (`note` in `--json`). A delivered message to a
Claude primary always carries one, because Claude can hold a message from another session
until its human accepts it, or refuse it, and tells the sender neither:

```console
$ meridian message c20391 "Interface is in api.md; ready for review."
Message posted to spawn p20390 (no receipt)
Claude may hold or refuse messages from other sessions; if you need an answer and none comes, tell your user rather than resending.
```

Sending again doesn't help: a held message waits for the human either way. A send that
fails prints only its error, with no note.

### The spawn has finished

A message to a spawn that finished a short while ago wakes it. The same spawn starts again in
the background, under the same ID and with its conversation, and your text is its next prompt:

```console
$ meridian message p20417 "Rebase and re-run the tests."
Message queued for spawn p20417
p20417 had finished (succeeded), so the message woke it. To get its answer, wait for it before you finish:
  meridian spawn wait p20417
```

A message never changes who owns a spawn. The woken spawn keeps its parent, its place in the
tree and its description, whoever sent the text:

- **You are its parent.** You are owed the answer, as for any background spawn: it wakes you if
  you end your turn first. Running `meridian spawn done` before it arrives cancels the spawn.
- **You are not.** The answer isn't delivered to you, so run the printed wait command. You can also
  finish without it: the spawn runs on. A parent that is still running gets the answer
  too, and if the parent has already finished, the spawn still runs to its end. The exception is a
  spawn further down your own tree, such as your child's child: your `spawn done` cancels it, as it
  does everything below you.

To take a spawn over instead, run `meridian spawn --continue p20417 --bg` yourself: the session
that runs it becomes the parent.

The sender's own limits still apply. A session that may not start spawns can't wake one, and
neither can a sandboxed one when the spawn runs with more access than that session may give. The
error says which it was and leaves out the commands it knows that session may not run. For a spawn
on another machine, or one that can't be reached, it can still suggest one, which then refuses and
says why. If two messages race to
wake the same finished spawn, one starts it, the other is delivered to the running spawn, and
both print the wait command.

A spawn takes a few seconds to close after its last turn, and `spawn list` still shows it as
`running` then. A message sent in that time waits for the spawn to finish and then wakes it, by the
same rules, so you don't have to send it again. A message the spawn accepts before it closes keeps
it open until that message has been answered. The answer becomes the spawn's report, in place of
its earlier reply, so `spawn wait` prints what the spawn said to you last.

By default this happens only while the spawn's prompt cache is
[still warm](notifications.md#how-long-a-cache-is-assumed-to-last): 5 minutes after it finished
for Claude, OpenCode, Pi and agy, and 30 for Codex, unless Meridian knows better. A
[small spawn](notifications.md#small-sessions-may-go-cold), under 100,000 tokens of context by
default, is woken however long ago it finished. For a larger one, continuing after that
re-reads the whole conversation at full price, so nothing is sent and
Meridian saves your text and prints the commands that use it, the cheaper one first:

```console
$ meridian message p20417 "Rebase and re-run the tests."
Error: p20417 already finished (succeeded); nothing was sent. Its prompt cache has expired: `--continue` re-reads the whole conversation. Its context is 216,910 tokens, not under `min_warm_tokens` (100,000). Add `--wake` to wake it anyway.
Use the saved text:
  meridian spawn --from p20417 --prompt-file /home/you/.meridian/projects/example/spawns/p20418/launches/1/unsent-messages/7a4f7b7803a34fda883a0ef051438407.md
Or:
  meridian spawn --continue p20417 --prompt-file /home/you/.meridian/projects/example/spawns/p20418/launches/1/unsent-messages/7a4f7b7803a34fda883a0ef051438407.md
Or deliver anyway:
  meridian message p20417 --wake --prompt-file /home/you/.meridian/projects/example/spawns/p20418/launches/1/unsent-messages/7a4f7b7803a34fda883a0ef051438407.md
```

`--from` starts a new spawn with a reference to the earlier work. `--continue` resumes the
conversation and makes you the spawn's parent. `--wake` resumes it too and leaves its parent alone.

You get the same kind of error, with nothing started, when:

- the spawn was **cancelled**. A message never restarts work someone stopped; `--wake` does.
- **`wake = "never"`** is set for it. The error names the setting, and `--wake` overrides it once.
- **your session may not start it**: it may not spawn, is at the depth limit, or is sandboxed more
  tightly than the spawn. Ask the session that started yours.
- it is a **primary session** that has ended. Even `--wake` doesn't start it; reopen it in a
  terminal with `meridian --continue`.
- its native session or checkout is gone. Only `--from` is offered.
- waking it failed. The error adds the reason after `Waking it failed:`.

### Choose when a message wakes a session

`wake` decides what happens when a message would start a turn in a spawn that has finished, or
in a running session that is idle with an expired cache:

| `wake` | Finished, cache warm | Finished, cache expired | Running, idle, cache expired |
| --- | --- | --- | --- |
| `"warm"` (default) | Woken | Woken if small, else held | Delivered if small, else held |
| `"always"` | Woken | Woken | Delivered |
| `"never"` | Held | Held | Held |

Small means its context is under
[`min_warm_tokens`](notifications.md#small-sessions-may-go-cold), 100,000 by default: re-reading it
costs little. Held means nothing is sent and your text is saved. A running session whose cache is warm, or
that is in a turn, gets the message under every value.

For example, to wake Codex spawns however long ago they finished, and never start any other
harness's spawn by message:

```toml
# ~/.meridian/config.toml, or a project's meridian.toml
[idle]
wake = "never"

[harness.codex.idle]
wake = "always"
```

`meridian config set idle.wake never` writes the first of these to the project's `meridian.toml`. To keep `"warm"` and only change
how long a cache counts as warm, set
[`ttl_seconds`](notifications.md#how-long-a-cache-is-assumed-to-last). For one message,
`--wake` acts as `"always"`, and also wakes a cancelled spawn:

```bash
meridian message p20417 --wake "Rebase and re-run the tests."
```

The settings are those of the receiver's project, on the receiver's machine. A machine whose
Meridian is older holds every message to a finished spawn, even with `--wake`. The error says so.
Update Meridian there and send the message again, or run the printed `--continue` command:

```console
$ meridian message mini/p20417 --wake "Rebase and re-run the tests."
Error: p20417 already finished (succeeded); nothing was sent. mini runs an older Meridian (0.43.14), where a message can't wake a finished spawn, even with `--wake`: update it there (`uv tool install --upgrade meridian-cli`) and send it again, or continue the spawn yourself.
Use the saved text:
  meridian spawn --continue mini/p20417 --prompt-file /home/you/.meridian/projects/example/unsent-messages/98b44f132d1d41ffb26268a84d790fc1.md
```

### Use the saved text

If you messaged another machine, run the printed command here. It names that machine in
front of the ID (`meridian spawn --continue mini/p20417 ...`) for an ID issued since 0.28, which
finds its project on its own, and with `--machine` and `-C` for an older ID. A `--from` command
names the machine with `--machine` and `-C` either way, and the session by its bare ID
(`meridian spawn --from c20417 ... --machine mini -C ...`): the new spawn starts in that
session's project on that machine.
Meridian reads the saved file here and sends its text with the command.

Meridian saves the text in the sending launch's state, or in the sending
project's state when you run from a terminal. It writes a private file,
never in a checkout or work item. Retrying with a saved file reuses it. You can
delete it once you no longer need it. Archiving the sending spawn includes its
saved messages; reclaiming the archived spawn or running
`meridian doctor --prune` on an eligible spawn removes its local copies.
If Meridian cannot save the message, the printed command shows where to retype it.

### Another session continued the work

The session you address may have ended after someone started a new one from it: with `--from` (as
`/handoff` does), with `--fork` or `--fork-fresh`, or by typing `/clear`. When a message is
refused, the error names the sessions that came from the one you addressed, so you can reach
whoever has the work now instead of starting it again. Here `c100` was handed off to `c105`:

```console
$ meridian message c100 "Rebase and re-run the tests."
Error: chat c100 already finished (succeeded); nothing was sent.
Continued in:
  c105  running  tech-lead  work: cli-coordination  (from)
Use the saved text:
  meridian message c105 --prompt-file /home/you/.meridian/projects/example/unsent-messages/3c9e0d1f5b2a4e7c9a1b6f8d2e4c7a90.md
Or:
  meridian spawn --from c100 --prompt-file /home/you/.meridian/projects/example/unsent-messages/3c9e0d1f5b2a4e7c9a1b6f8d2e4c7a90.md
```

Each line gives the chat ID, its status, its agent, its work item and how it came from the session
you addressed. Check the agent and work item, then run the first command if that session is the one
you want. The second starts separate, paid work with the chat you addressed as context. Meridian never
sends to the new session on its own, because it may be doing something else by now.

When several are running, each has its own command and you choose:

```console
$ meridian message c100 "Rebase and re-run the tests."
Error: chat c100 already finished (succeeded); nothing was sent.
Continued in:
  c105  running      tech-lead    work: cli-coordination  (from)
    meridian message c105 --prompt-file /home/you/.meridian/projects/example/unsent-messages/3c9e0d1f5b2a4e7c9a1b6f8d2e4c7a90.md
  c106  idle (cold)  design-lead  work: auth-redesign     (fork)
    meridian message c106 --prompt-file /home/you/.meridian/projects/example/unsent-messages/3c9e0d1f5b2a4e7c9a1b6f8d2e4c7a90.md
Or start fresh:
  meridian spawn --from c100 --prompt-file /home/you/.meridian/projects/example/unsent-messages/3c9e0d1f5b2a4e7c9a1b6f8d2e4c7a90.md
```

| At the end of the line | How the session came from the one you addressed |
| --- | --- |
| `(from)` | Started with that session as context, to carry its work on |
| `(fork)` | A copy of that session's conversation: the original may also have gone on |
| `(moved)` | The same running process in a new chat, after `/clear` |

When there were other sessions in between, the line says `fork` if any step was a fork, `from` if
none was but one was a `--from`, and `moved` if every step was a `/clear`. Ended sessions in between
are followed but not listed. If every session that continued the work has ended, the error lists the
last ones under `Work later continued in (all ended):`, with no command for them; read what one did with `meridian session log c105`, or start fresh from it.

After a `/clear` the session you meant is still running, in its new chat:

```console
$ meridian message c100 "Rebase and re-run the tests."
Error: chat c100 no longer has a running session (p100 moved to c101); nothing was sent.
Continued in:
  c101  running  tech-lead  (moved)
Use the saved text:
  meridian message c101 --prompt-file /home/you/.meridian/projects/example/unsent-messages/3c9e0d1f5b2a4e7c9a1b6f8d2e4c7a90.md
Or:
  meridian spawn --from c100 --prompt-file /home/you/.meridian/projects/example/unsent-messages/3c9e0d1f5b2a4e7c9a1b6f8d2e4c7a90.md
```

A [cold session](#a-cold-session-is-held) lists running sessions only, since it can still take the
message itself. A message that wakes a finished spawn is delivered, and adds a note when the
spawn's work is also running elsewhere: `Note: work from p100 also continued in c105 (running,
tech-lead, work: cli-coordination).`

The list leaves some sessions out:

- Subagents of a session in the chain, even when started with `--from`: they did part of its work.
- The session that sends the message.
- Sessions started from it in another project or on another machine.
- Some sessions started before Meridian 0.45.1, which didn't record the link: spawns started with
  `--from`, sources after the first when a session was given several `--from`, and the new chat after
  a `/clear` once that session has ended.

When you address a session on another machine (`mini/c100`), that machine looks for the sessions
there that continued it, and the commands name the machine (`meridian message mini/c105 ...`). A
machine with Meridian older than 0.45.1 names only the new chat of a session that ran `/clear`.

### A cold session is held

A session is cold when it is idle and its prompt cache has expired (`idle.warm_until` in
`spawn list --json` is in the past). Waking it re-reads the whole conversation at full
price, so unless [`wake`](#choose-when-a-message-wakes-a-session) is `"always"` or the session
is [small](notifications.md#small-sessions-may-go-cold), `meridian message` sends nothing and fails with kind `cold`, saying how long it has been idle, its model, what it has cost, the
`min_warm_tokens` setting and its context size (or that the size is unknown). It saves the text as above and
prints two commands. Run the first to start fresh from the old context, or the
second to deliver to the idle session despite the cost:

```bash
meridian spawn --from c20391 --prompt-file /path/to/saved-message.md
meridian message c20391 --wake --prompt-file /path/to/saved-message.md
```

If the session was handed off and left open, the error also names the running session that
[continued its work](#another-session-continued-the-work), and that session's command comes first.

`--prompt-file` works without shell redirection, including in harnesses that
allow only simple Meridian commands.
`--wake` belongs to session addresses; with an `@` address it is a `usage` error.
A session that reports no idle state is delivered to as before.

### The session has no message route

If the session is still running but its message socket is missing or refuses connections,
`meridian message` waits up to 30 seconds. For a session on this machine it prints one wait
line on stderr after 2 seconds (never on `--json` stdout); a `<machine>/<id>` send waits
silently. If no socket answers, nothing is sent: Meridian fails with `no_route`, saves the
unsent text the same way as above, and prints two commands — one to resend once the session
is reachable, and one to end it and relaunch with `--continue` so it keeps its address
(`--from` gives it a new ID). A session whose socket answers but refuses messages, because its
harness has stopped, gets the same 30 seconds to finish or recover, and then the same error:

```console
$ meridian message p20417 "Rebase and re-run the tests."
Waiting for p20417's message socket (up to 30 s)...
Error: spawn p20417 is running, but its message socket (/home/you/.meridian/s/...) is missing; nothing was sent. Its socket may have been removed, or the socket directory is blocked. Resend when it's reachable, or end it and relaunch with --continue to keep its address (--from gives it a new ID).
Use the saved text:
  meridian message p20417 --prompt-file /home/you/.meridian/projects/example/unsent-messages/7a4f7b7803a34fda883a0ef051438407.md
Or:
  meridian spawn --continue p20417 --prompt-file /home/you/.meridian/projects/example/unsent-messages/7a4f7b7803a34fda883a0ef051438407.md
```

For a primary session, the relaunch command is `meridian --continue`, or you can paste the
saved text into its terminal.

### `--json`

`--json` prints one line for every outcome, and the exit status is 0 exactly when `ok` is
true:

```json
{"ok": true, "address": "c20391", "machine": "jimyao-pop-os", "spawn_id": "p20390", "chat_id": "c20391", "delivery": "posted"}
{"ok": false, "address": "c1", "machine": "jimyao-pop-os", "error": {"kind": "not_found", "text": "Chat 'c1' not found"}}
```

**Only `maybe_delivered` means the message may have arrived**; with any other kind nothing
was sent, so sending again can't deliver it twice. That doesn't make resending useful: a
message a Claude primary holds still waits for its human. Once the first byte is written,
every outcome without a parsed answer is `maybe_delivered`. An error raised before the
command runs (an unknown option, a missing address) is kind `usage`.

When the message woke a finished spawn, the object also has `"woken": true` and
`wait_command`, the command that waits for the answer. `delivery` is `queued`. When another
message woke it at the same moment, yours has `wait_command` without `woken`:

```json
{"ok": true, "address": "p20417", "machine": "jimyao-pop-os", "spawn_id": "p20417", "chat_id": "c20412", "delivery": "queued", "woken": true, "wait_command": "meridian spawn wait p20417", "note": "..."}
```

When Meridian saves an unsent message, `error.saved_path` gives its absolute path
and `error.command` is the suggested command. The text output leaves out commands
it knows your session may not run, such as `meridian spawn` when it may not start spawns; the JSON keeps
them. `error.wake_command`, on `cold` and on a finished spawn that `--wake` would start, sends
the text anyway. When there is another way to use the text, `error.alternative_command`
holds it: `spawn --from` the session you addressed when `error.command` goes to the one session that
continued its work, `spawn --continue` for a session finished past its
cache window, and `--continue` after `no_route`. A command that requires retyping has no
`error.saved_path`. For a remote address, the saved path is local and the
command includes `--machine`.

`error.successors` lists the sessions that [continued the work](#another-session-continued-the-work),
up to 20: sessions a person works in before spawns, then the most recently active. It is absent when
there are none:

```json
{"ok": false, "address": "c100", "machine": "jimyao-pop-os", "spawn_id": "p100", "chat_id": "c100", "error": {"kind": "not_running", "text": "...", "saved_path": "/.../7a4f.md", "command": "meridian message c105 --prompt-file /.../7a4f.md", "alternative_command": "meridian spawn --from c100 --prompt-file /.../7a4f.md", "successors": [{"chat_id": "c105", "spawn_id": "p105", "kind": "primary", "relation": "from", "hops": 1, "live": true, "status": "running", "idle": null, "agent": "tech-lead", "work": "cli-coordination", "command": "meridian message c105 --prompt-file /.../7a4f.md"}]}}
```

| Field | Values |
| --- | --- |
| `kind` | `primary` or `spawn` |
| `relation` | `from`, `fork` or `moved` |
| `hops` | How many sessions it is from the one you addressed |
| `live` | Whether a message can go to it |
| `status` | `running` or `idle` when live; else `succeeded`, `failed`, `cancelled` or `unknown` |
| `idle` | `warm` or `cold`: the prompt cache of an idle session, `null` when it isn't known |
| `agent`, `work` | `null` when it has none |
| `command` | Sends the saved text to it; `null` when it has ended |

`error.command` goes to a successor only when exactly one is live. With several, it is
`spawn --from` the session you addressed, so a script that runs it never picks one for you. A delivered
message that woke a finished spawn has `successors` at the top level, each with `command` `null`.

A [role address](#message-a-role) adds what the search found:

| Field | Holds |
| --- | --- |
| `match` | The one session the address found, whether the message was sent to it or not (it may be cold, say) |
| `error.matches` | The sessions to choose from, on `ambiguous`; each has the `command` that sends the saved text to it, and `full_match` says whether the address names it in full |
| `error.last_held` | The last sessions to hold the role, newest first, when none is running |
| `not_searched` | The machines that gave no answer: `{machine, kind, text, looked_for}`, where `kind` and `text` are the error it gave and `looked_for` is `running` or `last_held` |

Each session has `address`, `machine`, `chat_id`, `spawn_id`, `project_name`, `project_id`, `agent`,
`work_id`, `desc` and `state`; a running one also has `idle_since`, and an ended one `ended_at`.
`address` at the top level stays as you typed it. With several matches, `error.command` has
`<address>` where the choice goes. `not_found` means every machine asked gave an answer: when one didn't,
the kind is `unreachable`.

| `error.kind` | Meaning |
| --- | --- |
| `usage` | The address or an option is wrong, including `--wake` with `@` |
| `not_found` | No such session, chat, machine or inbox message |
| `ambiguous` | The ID names more than one session, a project has two clones, or a role address found several sessions or gave only part of a name |
| `cold` | Idle with an expired cache and not small; start fresh or resend with `--wake` |
| `not_running` | The session or chat has ended and was not woken, or is no longer reachable; use the saved message if one was written |
| `no_route` | The session is running but its control socket stayed missing or refused connections, or the session took no more messages without finishing, for 30 seconds (saves the unsent text; see the harness notes), or no `[message] people` program |
| `too_large` | The text is over the size limit |
| `sandboxed` | A harness sandbox blocks the call |
| `refused` | The caller's role or project doesn't allow it |
| `version` | Meridian on the other machine is missing or too old |
| `unreachable` | The other machine didn't answer, or a role was found nowhere and a machine couldn't be searched; nothing was sent |
| `auth`, `host_key` | SSH login or host key failed; `host_key` needs `meridian machine add` in a terminal |
| `maybe_delivered` | The request was sent and no whole answer came back |
| `failed` | Anything else |

## Message a person

`meridian message @alice "PR 412 is ready"` hands the message to a program you name.
Meridian knows nothing of Slack or any chat service: it runs the program with no shell, the
address as its last argument and the text on stdin, then reads one line of JSON back.

```toml
# ~/.meridian/config.toml
[message]
people = ["meridian-comms", "deliver"]
```

`people` is a command line as a list of words, looked up on `PATH` unless the first word is
an absolute path. The program gets the environment `meridian` started with and is stopped
after 120 seconds. It answers
`{"ok": true, "delivery": "posted", "note": "..."}` or
`{"ok": false, "error": {"kind": "...", "text": "..."}}`. A minimal one:

```sh
#!/bin/sh
cat > /tmp/last-message.txt          # stdin is the text; "$1" is the address, e.g. @alice
echo '{"ok": true, "delivery": "posted", "note": "written to /tmp/last-message.txt"}'
```

With that program set, `meridian message @alice "PR 412 is ready"` prints
`Message posted to @alice (no receipt)` followed by the note.

`[message]` is read from `~/.meridian/config.toml` only. In a project's `meridian.toml`,
`meridian.local.toml` or a file named by `--config` or `MERIDIAN_CONFIG` it is ignored with
a warning, because a message runs outside the sandbox and a repository file must not choose
the program. With nothing set, the error is `no_route`.

## The machine inbox

A message that names no session waits in the machine's inbox until a session takes it.
Nothing drains the inbox and no session is woken. A primary that starts fresh is told how
many messages of the last 7 days are waiting for its project or for none ("3 messages are
waiting in this machine's inbox"); a continued session isn't. To tell a running primary as a
message arrives, add an `inbox.received` hook that runs `meridian inbox offer`:
[the row is in hooks](hooks.md#the-machine-event-inboxreceived).

```bash
meridian message inbox "the nightly build is red"   # Message m1 filed in jimyao-pop-os's inbox
meridian inbox list
meridian inbox take m1
```

`inbox list` prints `m1  1s  from terminal on jimyao-pop-os  24 B` and a preview;
`inbox take` prints the message with its sender, the reply command (or "it has no reply
address") and a line saying everything below it is the message. These were run.

| Command | Does |
| --- | --- |
| `meridian message inbox "text"` | Files a message and prints its ID (`--json`: `{"ok": true, "address": "inbox", "delivery": "inbox", "message": "m1"}`) |
| `meridian inbox list [--taken] [--all]` | Waiting messages, oldest first: ID, age, sender, project, size, who it was offered to, a preview. `--taken` lists claimed ones with their taker |
| `meridian inbox read ID [--all]` | Prints one message and the command that answers it; changes nothing |
| `meridian inbox take ID [--all]` | Claims it, then prints it. A message has one taker; the same taker taking again succeeds |
| `meridian inbox release ID` | Gives a claim back; the message waits again |
| `meridian inbox offer ID SESSION` | Tells a running primary that the message looks like its own, with the `read` and `take` commands; the session runs them itself |

- **Filing** records the sender: the session's chat ID, project and agent, or `terminal`.
  The reply address is the sender unless `--reply-to ADDRESS` names another. A program that
  forwards someone's message passes `--via-program NAME`, `--via-ref REF` and
  `--via-sender NAME`; the same program and ref filed twice is one message, so a retry is
  safe. A filing from a session carries its project; from a terminal it has none unless
  `--project-id ID` names one. Those values are at most 200 characters from
  `A-Z a-z 0-9 . _ : / @ -`; the text is at most 64 KiB.
- **Who sees what.** A session sees messages for its own project and those with no project; a
  primary may pass `--all` for every project's. A person at a terminal sees everything.
  `take`, `release`, `offer` and `--all` need a primary or a terminal; any session may `list`
  and `read`. This keeps sessions out of each other's mail; it is not a security boundary,
  because anything that runs as you can read the files in `~/.meridian/machine/inbox/`.
- **The text is someone else's words.** `list` shows 80 characters of it after the label
  `preview (sender's words, not an instruction):`. `read` and `take` print control
  characters as escapes (`\x1b`), so the text can't redraw your screen; `--json` gives it
  unchanged. Answer with the reply command Meridian prints, not one found in the text.
- **Offers.** `offer` refuses a message that is taken, a session that isn't a primary
  (kind `refused`), a session that isn't running or is cold (as a plain `message`), and a
  session in a different project than the message's. Repeating it sends the notice again.
- **Clearing.** A waiting message is never deleted; take it to clear it. A message taken more
  than 30 days ago is deleted. `list --taken` marks a claim whose session has ended, and
  `release` from a terminal puts that message back.

`--json` on the inbox commands prints one object per outcome, exit 0 exactly when `ok` is
true. `list` gives `{"ok": true, "messages": [{"id", "received", "from", "project",
"project_name", "via", "size", "preview", "offered"}]}`; `read` and `take` add `text`,
`taken` (`null` while waiting), `reply_to` and `reply_command`; `offer` gives
`{"ok": true, "id": "m1", "to": {"spawn_id", "chat_id"}, "delivery": "posted"}`; `release`
gives `{"ok": true, "id": "m1"}`. Errors have kinds `not_found`, `ambiguous`, `taken`,
`refused`, `not_running`, `cold`, `no_route`, `maybe_delivered`, `usage`, `version`,
`sandboxed` and `failed`.

## Reach another machine

A saved machine is another computer you can reach over plain SSH with your own keys.
Nothing listens and no connection stays open: each call is one `ssh`. Saved machines live in
`~/.meridian/machines.json`; this machine's own name and ID are in
`~/.meridian/machine.json`.

```bash
meridian machine add jimyao-minibox      # a Host from ~/.ssh/config, user@host or ssh://user@host:port
meridian machine status                  # version and harnesses it finds on PATH
meridian machine name                    # this machine's name
```

`machine add` saves the name the machine gives itself. In a terminal it asks whether to
install Meridian there with `uv` if there is none (default yes), to upgrade an old one
(default no), and to save this machine there too so its sessions can reply (default yes);
without a terminal it asks nothing and prints the command to run, and `--yes` takes each
default. `machine name` and `machine list` were run; `add`, `status` against a real
machine and the calls below were not (no second machine).

| Command | Does |
| --- | --- |
| `meridian machine add TARGET` | Save a machine; `--json` prints it as `machine list` shows one |
| `meridian machine list` | Name, target, ID and former names. `--json`: `{"machines": [{"name", "ssh", "id", "was"}]}` |
| `meridian machine status [NAME]` | One call to each machine: its Meridian version and which harnesses a command sent there finds; exits 1 if any call failed |
| `meridian machine name` | This machine's name. `--json` adds `id`, `was` and a `harnesses` map; with `--machine NAME` it is that machine's |
| `meridian machine rename NEW` | Rename this machine (`[a-z][a-z0-9-]{0,62}`, not `inbox`, not shaped like `p123` or `c123`). Peers correct their saved name on their next call, and the old name still resolves |
| `meridian machine remove NAME` | Forget one; nothing changes on that machine |

**Any command runs on a saved machine as if typed there.** Add `--machine NAME` after the
command words (but before `mars`: `meridian --machine NAME mars list`), or name the session
it acts on as `NAME/ID`:

```bash
meridian live --machine jimyao-minibox
meridian session log jimyao-minibox/c2041 --limit 5
meridian message jimyao-minibox/c2041 "the PR is up"
meridian spawn --bg --prompt-file task.md --machine jimyao-minibox
```

Most commands stream their output back unchanged. A session message waits for
its answer so it can save unsent text on the sending machine. `-C` and `--config`
name paths on the other machine; `--prompt-file` reads text
here and send it. `--json` and `--format` choose what Meridian prints. Details
that decide whether a call works:

- **Where it runs.** A command with a spawn or chat ID runs in the project that ID's claim
  names, with no `-C`. An ID from before 0.28 has no claim and needs
  `--machine NAME -C <path on that machine>` or `--project <id>`. Any other project command
  (`spawn`, `work list`, `config show`, `doctor`, `hooks run`, `init`, `mars`) needs `-C` or
  `--project` and is refused without one; `spawn list` and `session search` take `--global`.
  Commands about the machine itself need neither: `machine`, `inbox`, a message to
  `NAME/inbox`, `skills`, `ext list`, `artifact list`.
- **Waiting across machines.** Detachment follows the receiving project's `spawn.auto_bg`
  setting unless you pass `--bg`. Run `meridian spawn wait ID --machine NAME` for a detached
  spawn; nothing tells you when it finishes. A foreground spawn streams back, and a dropped
  connection cancels it once the machine notices. A call can't reach a third machine, and two
  machines in one command is an error. `-h` is this build's, `--version` the other machine's.
- **Limits go with it.** The caller's session kind, spawn depth, `max_depth` and sandbox
  floor apply there. A child session can't `inbox take` there, and a sandboxed caller can't
  start a less sandboxed spawn.
- **Inside a harness sandbox**, only `meridian spawn ...`, `meridian message` and
  `meridian inbox` reach another machine (`ssh` is blocked), and `spawn ...` only for a
  session with [spawn capability](reference/agent-profile.md#platform-rules). Anything else fails with kind `sandboxed`. From a
  sandboxed session, read another machine with `meridian spawn show NAME/ID` or
  `meridian spawn list --global --machine NAME`.
- **A failed call** says why in `--json`: `{"ok": false, "machine": ..., "error": {"kind":
  ..., "text": ...}}`, with the kinds in the table above. A call may take up to an hour; a
  forwarded `spawn wait` stops before that and reports its own timeout.

### Another machine's inbox

`meridian message <machine>/inbox "text"` files in that machine's inbox with the same flags,
and each `inbox` command takes `--machine NAME` after the command words. There is no merged
view; list each machine. A message ID is always bare (`m412`).

```bash
meridian message jimyao-raspberrypi/inbox "the nightly build is red"
meridian inbox list --machine jimyao-raspberrypi
meridian inbox take m412 --machine jimyao-raspberrypi
```

- **Who you are there** is who you are here: your session's chat ID on your machine
  (`jimyao-pop-os/c20417`) and its project, or `terminal on jimyao-pop-os`. A session that
  isn't a primary is refused `take`, `release`, `offer` and `--all` before anything connects.
- **A reply address** exists only when a reply would arrive: the holding machine has saved
  the sender's machine and the session can be reached. Otherwise `inbox read` says it has
  none. `--reply-to` sets one by hand.
- **A call with no answer may have acted.** `take`, `release`, `offer` and a filing fail
  with `maybe_delivered` when the connection ended after the request went out. Run it
  again: taking again as the same taker succeeds, releasing an unclaimed message succeeds,
  and a repeated offer resends the notice. A filing is safe to repeat only with
  `--via-program` and `--via-ref`. A `release` from a terminal can free another session's
  claim if one took the message in between; read it again first. `list` and `read` fail
  with `unreachable`: nothing changed.
- **Offering to a session elsewhere.** Run `offer` on the machine that holds the message and
  name the session `<machine>/<id>`: on `jimyao-raspberrypi`, which holds `m412`,
  `meridian inbox offer m412 jimyao-minibox/c2041`. The session sees a `Meridian inbox notice:` with
  `meridian inbox read m412 --machine jimyao-raspberrypi` and the `take` form. `--machine`
  with a session on a third machine is refused.
- **An older Meridian there** refuses with `version` when it can't take calls at all, or
  `refused` or `usage` when it doesn't know the inbox.

## Choose a project and find IDs across projects

A command you type in a terminal runs in the project of its working directory. Inside a session,
it runs in the session's project wherever the shell is, except `meridian mars`
([which project it uses](reference/commands.md#which-project-a-mars-command-uses)). `-C <path>` names another folder, as
`git -C` does; `--project <id>` names a project by its ID (the `id` under `[project]` in its
`meridian.toml`) and means `-C <the folder this machine holds that project in>`:

```bash
meridian work list --project haowjy-meridian-cli
meridian --project haowjy-meridian-cli                       # start a session there
meridian spawn list --project haowjy-meridian-cli --machine jimyao-homebox
```

- Meridian knows a folder once a command that reads or writes the project's state has run in
  it (`spawn list`, `work list`, `context`, a spawn, a session), and records it under
  `~/.meridian/projects/<id>/roots/`. For a folder it doesn't know yet, run such a command
  there once, or use `-C`.
- A folder with no `meridian.toml` has an ad-hoc ID, `adhoc.<name>.<hash>`, which
  `meridian context` prints. A moved ad-hoc folder is a different project.
- A linked git worktree is never picked. Two clones of one project are refused, both listed,
  with kind `ambiguous`: run with `-C <the clone you want>`. A project with no known folder
  is refused with `not_found`.
- `--project` and `-C` together are a usage error. When the project you are in already has
  that ID, nothing moves, and relative paths such as `-f notes/x.md` still resolve from
  where you are.
- `message inbox --project-id` is different: it labels a message with the project it is for
  and needs no checkout.

A project also has a display name for people: `[project] name` in `meridian.toml`, else the
folder's name. It appears as `project_name` in `context --json`, `spawn list --json` and
inbox output. `--project` takes only the ID.

**IDs across projects.** A spawn or chat ID issued since machine-wide IDs (0.28) is found
from any directory, without `-C`: Meridian looks it up in `~/.meridian/machine/ids/`. An
older ID counts only inside its project; its "not found" says so, and `-C` names the project.
When an older ID in project A has the same number as a newer one in project B and you are in
A: with no session by that number in A, the command acts on B's; with one and a project
named, it acts on the named project's; with one and none named, it refuses and asks for
`-C` or `--project`.

| Command | With an ID in another project |
| --- | --- |
| `spawn show`, `status`, `children`, `report`, `session log`, `export`, `search REF`, `repair` | Read there |
| `spawn cancel`, `done`, `rearm` | Act there; that project's hooks run, without the caller's chat, spawn and work variables |
| `spawn wait` | Watches each target in its own project |
| `--continue` | Re-runs under `-C <that project>`. Naming another project is an error, and so is a project directory that is gone |
| `--from` | Reads the source's report and session there; the new session starts here without its launch settings, and gets its work item's folder by path |
| `--fork`, `--fork-fresh` | Refused: harnesses keep sessions per directory. Fork from that project |

Reference: [commands](reference/commands.md). Related: [spawning](spawning.md) for starting
the sessions you message, [notifications](notifications.md) for being told when one waits.
