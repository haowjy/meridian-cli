# What each CLI does that its adapter has to respect

Found by running them. None of it shows in the code as a mistake when it is broken. What holds for all is in the
crate's `AGENTS.md`.

## Claude

- **A message that starts an execution goes to Claude as `priority: "later"`**, or one Claude starts by itself
  in between would take it.
- **Claude calls the model before it writes a message down**, so neither `started` nor an event of a reply that was
  running already proves that Claude has saved the message. The first event of a reply that began later does, and so
  does `result`, which comes alone after a failed call. With an API that answers within 0.1 s the model is faster than
  the write, which is what `CLAUDE_CODE_EAGER_FLUSH` prevents, though not for a message that joins (16 of 20 saved).
- **Claude reports background work as over only after the execution that answers it.** So one that ends while
  `background_running` is set followed work, and a host must count its reply.
- **A headless Claude goes to another session when it is sent `/clear`** or an alias of it. `claude.rs` sends no
  such message, and an `init` with another session ID ends the process: a spawn has one conversation for good.
- **Claude also takes a name for a session, and Pi a path or the beginning of an ID**, of which it picks the first that
  fits. So each may open or fork another session than was meant, and a fork's new ID wouldn't show it. A launch of
  these two needs the whole ID (`needs_whole_session_id`). A resume that opens another is noticed with every CLI. One
  case stays open: where the session isn't there any more, Pi forks one whose custom ID begins with the ID it was given.
- **Claude takes only the last `--settings`**, so a chat refuses the person's own beside Meridian's hooks.
- **A headless fork of a chat reads the chat's cache**, though the TUI had Meridian's hooks and MCP server and the fork has
  neither (2.1.358, Haiku: 62,824 of 65,842 tokens). In stream-JSON input Claude ignores a first prompt among its
  arguments, so the chat's first prompt can stay.
- **Which model a fork without `--model` runs on isn't settled**: the last one of the conversation in one run, the
  configured one in another. A fork is given its parent's. Nobody tells Meridian of a `/model` in the TUI, so a fork of
  such a chat runs on the model that the chat began with, and its cache is cold.

## Codex

- **Only a message's own item, by its `clientId`, says that it joined or started.** The reply to `turn/start` or
  `turn/steer` comes up to 2 s before that, and Codex loses the message if it is killed in between. It writes the
  message before it sends the item.
- **Codex took nothing of a message only where the error is -32600 or -32602** (`REFUSALS`): `no active turn to steer`, a
  turn that takes none, a message that is too long. After -32603 the message's item may still come.
- **Codex runs no command in a login shell** (`NO_LOGIN_SHELL` in `codex.rs`), as it would by default. Such a shell's
  files put `~/.local/bin` and others before the directory that Meridian puts first on `PATH`, so an agent that typed
  `meridian` got whichever build is installed there. The other CLIs' shells keep the order.
- **Codex never gets an answer that outlives its request**, such as `acceptWithExecpolicyAmendment`.
- **A Codex fork needs its parent's rollout file for as long as it lives.** Without a model and effort it runs on the
  configured ones, so the adapter first asks for the parent's model and effort (`thread/read`, which calls no model).
- **A Codex fork reads only the instructions and tools from the cache**, as any new thread does: Codex's cache key is the
  thread's ID (0.180.0: 8,832 of 15,150 tokens, both for a fork of a spawn and for one of a chat).
- **`codex app-server` takes few of the TUI's arguments** and exits with an error at any other, also at a first prompt.
  `headless_args` in `tui/codex.rs` keeps the settings for a fork of a chat and leaves out what is for the screen.
- **A Codex TUI's conversations are read from its requests and their answers** (`TuiLink` in `tui/codex.rs`). A side
  conversation (`ephemeral`) and a subagent's (`parentThreadId`) aren't the person's and are left out; one
  whose request ID begins with `tui-dynamic-` is held but not shown. `thread/unsubscribe` ends nothing: an
  execution goes on in a conversation the TUI has left.
- **A Codex chat doesn't start with the person's own sandbox and approval arguments** (`restricts` in `tui/codex.rs`).
  Meridian's tool runs outside Codex's sandbox and needs no approval, so the agents it starts wouldn't be narrowed by
  them.
- **`codex app-server` picks its own port and says so on stderr** (`tui_server_port`). One that Meridian
  picked could be taken before Codex binds it.

### A thread that a TUI has open

`codex/attached.rs`, over a second connection to the TUI's `codex app-server`.

- **A thread can't be resumed before its first turn is saved**: `no rollout found`. The adapter asks again
  when the thread's status changes or a `turn/start` of its own is answered. That `turn/start` works before.
- **A setting in `thread/resume` or `turn/start` changes the person's session**, so neither carries one.
- **Codex doesn't notice a message sent twice**, even with the same `clientId`. One whose connection was lost before
  its item came is looked for in the thread and never sent again. Codex drops a request when the connection closes
  right behind it, so such a message may be nowhere. In a thread that isn't saved it can't be looked for, and waits its
  time.
- **No event is repeated after a lost connection, but open approvals are.** The reply to `thread/resume` holds the
  newest turns as they stand, and the approvals follow it. `thread/turns/list` gives the older ones, and the adapter
  reads back to the last turn that it told. Where the person took that turn back, the adapter reports that turns are
  missing and tells only the one that runs. A turn that it told as running and that is gone ends with an error, before
  any later one begins. The adapter then sends a `thread/read`, whose reply comes after all repeated approvals: one
  that wasn't repeated by then was answered.
- **A turn that is about to begin reads as `interrupted`** in the thread, as does one that was cut off while it began. It
  hasn't `completedAt`, and only the newest can still begin. The adapter waits for its events and doesn't take it for one
  that is told.
- **Nothing says who answered an approval or how.** `serverRequest/resolved` comes for ours and the person's alike.
- **Codex's request to allow a file change names only its item.** The paths and the diff came before in that item
  (`item/started`, or the thread after a reconnect), and the adapter puts them into the request's detail as `changes`.
- **Every client gets each approval, and may answer for the person.** So one is opened only in a turn that began with a
  message of ours, and only while that turn runs. The TUI asks for the rest.
- **An interrupt stops the turn whoever began it**, and drops what the person typed meanwhile. So the core never
  interrupts one that began without a message of ours. It does interrupt ours after the person joined it, and what
  Codex hadn't taken of theirs is then lost.

## Pi

- **Pi gets every message as `prompt` with `streamingBehavior: "steer"`**, idle or busy. After its `steer` and
  `follow_up` commands, an idle Pi keeps the message and runs nothing.
- **Pi writes a message down between its `message_start` and `message_end`.** Killed at the first, Pi lost the message 5
  of 5 times.
- **An interrupt of Pi has an order**: the last message's reply, `clear_queue`, a no to each open question, `abort`.
  In another order Pi does nothing, leaves a queued message for the next execution, or waits for a person. The next message
  waits until `abort` is answered.
- **Pi goes back to a session only by its full ID and from the directory it was saved in.** By path it begins a new
  one where the file is missing, and from another directory it asks on its stdin and exits with 0.
- **Pi says nothing of a system prompt file or a skill that it can't read.** The host reads the file before it plans the
  launch, and a file without its text is refused. The adapter asks Pi which skills it loaded before the first
  message. Launches that name skills leave out the user's own, since of two with one name Pi drops the later.
- **A Pi fork's cache is cold on OpenAI's models**, where Pi's cache key is the session's ID. Asked for `gpt-5.4`, Pi
  runs `openai/gpt-5.4`, and a host knows only the name that was asked for. So a fork on Pi's own default model gets no
  warning, though that may be one of OpenAI's: only `get_state` names it.
- **Pi has no permissions of its own**, so a lockdown needs an extension that asks. It runs with `--no-extensions`
  beside those that the launch names: one of the user's could start an execution after the last has ended.

## Antigravity (`agy`)

- **`agy` names no message back**, so order alone ties a `user_input` step and a `result` to ours. That holds
  because one message is written at a time, and none while an execution runs.
- **`agy` exits after an interrupt and after every result but `SUCCESS`.** Its adapter isn't
  ready for another message from then on, because `agy` would lose it.
- **`agy`'s conversation is bound at its first execution, not when it opens.** It can be resumed without a message in
  it, and a resume gets no system prompt.
- **`agy` lists a denied action in every later `result` of the process**, once for each kind. So only a new entry, or
  an execution that ends on a tool the model never answered, was denied.

- **`agy` forks only as `agy acp`** (`session/fork`), which saves the fork without a message or a model call. A plain
  `agy --conversation` then resumes it. Nothing of the conversation is cached.
- **`agy` runs commands in a sandbox of its own unless its settings say otherwise**, and an agent in it can't start spawns
  (1.6.4). On Linux it hides the person's home, except the directory it works in, so a `meridian` installed there isn't
  found. Where `meridian` is found there, it sees no process outside of the sandbox, so it starts no daemon
  (`platform::pid_namespace`). On macOS `meridian` runs, but may not connect to the daemon's socket.

## Agent Client Protocol

- **`acp.rs` names no agent.** What differs between them is asked of their capabilities or given by the launch. One that
  needs a case of its own needs an adapter of its own.
- **An ACP prompt's reply is only its own end.** Text of work that an agent starts by itself comes after it with nothing
  that says when it is over, so it is logged and is no execution. A permission request then still needs its answer.
- **An error to an ACP prompt mostly means that the agent took it and failed**, as at a used-up quota (-32603), though
  nothing came before it. Only JSON-RPC's own errors, which are of the request, say that it didn't.
- **An ACP agent never gets a second prompt while one is open**: one answers the first as finished and works on.
- **An ACP agent isn't offered files or a terminal.** With a terminal, one leaves a cancelled command running in it.
- **An ACP agent forks only if it says so** (`sessionCapabilities.fork`). Whether its cache is then hit is unknown:
  OpenCode's was, Grok's mostly wasn't. So no warning is given.
- **An ACP conversation's model and effort are set again after a resume**: one goes back to its expensive default.

## OpenCode

- **An OpenCode status says little.** A path that isn't a route answers 200 with a web page, and withdrawing a message
  answers 204 whatever became of it. `opencode.rs` checks what a reply holds, and believes only
  `session.inbox.cancelled` or a look at the inbox and the transcript.
- **OpenCode is asked for the model before the message goes out**, so a model that it won't have fails the message unsent.
- **OpenCode repeats no event after its stream was lost**, and a piece of text doesn't say where it belongs. The
  adapter then holds what comes and reads how things stand (`Look`), and every part of the transcript is told by its ID,
  so it can come twice. A new event that matters needs its counterpart in `on_transcript`.
- **A look counts only if no execution began or ended while it was taken**, by the events or by the transcript, which is
  read last. Its parts are of different moments, and only then do they fit together. Otherwise all of it is thrown away
  and taken again with the next tick, and so is one with a request that failed. Mending one with the endings that came
  meanwhile was tried: each order needed a rule of its own.
- **An OpenCode event can arrive long after a look told it**, as events and replies come over two connections. Only
  the session's log orders the two: `durable.seq` in an event, and the `log.synced` that ends `GET
  /api/experimental/session/{id}/log?after=…`, which a look asks for first. An event whose `seq` isn't above that is
  old and dropped. OpenCode's IDs aren't used for order: they begin with the machine's clock, which may go back.
- **Pieces of text, permission requests, forms and jobs aren't in that log.** A new request that comes before the events
  have reached the last look's place may have ended with something that was dropped, so the adapter looks again and takes
  it from the list. What the transcript has doesn't say its place either: an ending that a look finds counts once the
  next look finds the same.
- **What OpenCode does by itself passes through states that look like others**: a session is active for a moment before its
  execution begins and after it ended, and idle with a result in the inbox before the execution that takes it. One look
  can't tell these from an execution that runs, or from a result whose wake-up an interrupt took back. So the adapter
  stays behind and looks again, and believes what two looks found.
- **An OpenCode job ends in three steps**: its status, its result in the inbox, and the execution that takes that. The
  event `experimental.job.updated` may come before or after the second. A job that ended is in the list until its result
  is in the inbox, so the adapter counts it as background work until then. A job that somebody cancels may end without a
  result, and only a look tells that.
- **A form of an MCP server belongs to the place and not to a session** (`sessionID: "global"`), and no execution's end
  closes it. A form or permission of a session ends with its execution, and a permission then without a word.
- **OpenCode refuses a form's answer that leaves out a required field** (400), and the form waits on. The adapter says so in
  `refused_answers`, and the engine denies it like a host would, after a look if the adapter is behind. A request counts as
  closed once OpenCode took an answer: 409 or 404 mean that it was over before.
- **An OpenCode event that can't be read is a gap like a lost stream**, and the adapter looks again. A second one, with
  nothing readable between, ends the process.
- **A transcript entry with the ID of our message is that message**, whatever its type is called.
- **OpenCode asks the model again under the same message ID** (`session.retry.scheduled`), though only where nothing had
  come of it but beginnings. Its texts then start from nothing. The event may arrive after a look that told the new
  text already, so it only marks the parts, and the next whole text says whether it goes on or begins anew.
- **An OpenCode interrupt names the session and no execution**, so an interrupt that is on its way as an execution
  ends may stop the next. One that OpenCode answered isn't sent again after a lost stream. `interrupted: false` says
  that nothing ran, or that the execution was ending already. While OpenCode stops an execution, a message that just
  came doesn't start the next one, and would lie in the inbox until something else does. So at the end of an execution
  that was to be interrupted, the adapter withdraws such a message, and the core sends it again.
- **An OpenCode request that failed is never repeated by `http.rs`.** `unsent` means that the server can't have it all,
  `unanswered` that it may have acted on it.
- **OpenCode keeps a message that its execution didn't take**, and runs it with the next one, even in a later process.
  The adapter withdraws its own (`msg_meridian_`) and leaves the rest: a fork's notice is one of them.
- **OpenCode's system prompt is an instruction entry of the session** (`…/instructions/entries/meridian`), so the
  conversation keeps it in the bare CLI, a resume and a fork, as with Codex. A config agent would be missing in the bare
  CLI, and the `instructions` of a config are declared void there, after which the model distrusts them.
- **A lockdown of OpenCode is a policy in `OPENCODE_CONFIG_CONTENT`**: it lasts as long as the process and leaves the
  user's `deny` rules. A session's own `permissions` would override those, and stay. Under a lockdown the project's
  config is left out, with its `deny` rules, MCP servers and plugins, as Claude's is: a policy in it would come first
  and could allow everything. The user's own config can still lift the lockdown with an `experimental.tool.auto`
  policy. What the variable held in the host's environment is replaced.

## What a lockdown leaves open

A lockdown (`LaunchRequest::lockdown`) is to make the CLI ask before each action, by the settings that a launch can
give. No command sets it yet. The following can still act without asking. Before a host relies on a lockdown, these
have to be closed, or told to the person:

- **Claude**: by its documentation, settings that an administrator manages always load, with their allow rules and
  hooks. Not tried.
- **Codex**: the user's own hooks and the `allow` rules in their `rules/` approve without asking, and so do those in the
  `.codex/rules` of a project that the user trusts. No setting stops them.
- **OpenCode**: an `experimental.tool.auto` policy in the user's global config lifts it.
- **Pi**: the extension that the host names is the only gate, and only as good as it is. A launch checks that there is
  one, and not that it asks before every tool.
- **Antigravity** asks nobody: it denies what its strict mode doesn't allow.
- **An ACP agent** can't be held to one, so a launch with it is refused.
