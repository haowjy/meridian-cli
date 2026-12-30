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

### A mod in a person's Claude

What `clients/claude/register.ts` rests on, 2.1.358:

- **The hooks on `session.append` run before a row is stored, one row after another**, and a request waits for the rows
  made so far. So a hook there decides what a conversation contains, also of a prompt that was queued before `/clear`.
- **A permission that is refused ends the turn as an answer does** (`turn.complete`, `answer`): only the last row, by the
  door `note`, tells it from one. The same for an edit, a question, a plan and in auto mode.
- **`/clear` raises `session.end` and no new `session.start`**, and the module's variables stay. A reload starts them anew.
- **On `/resume` the `SessionStart` hook runs before `$.session.id()` is the new one's**, so what follows from the hook comes too early for the module.
- **A person's keys and pastes raise `prompt.edit`, and `prompt.change` only what that didn't carry**: a recalled prompt, a
  clear, a fill. Whoever wants to know that the box was touched hooks both.
- **A row's `origin` says who wrote it**: `composer` for the person, `{ kind: "plugin", name }` for a plugin's submit, whose text Claude
  wraps, and `{ kind: "plugin", event }` for what hooks added. **A turn's prompt is stored right before its `turn.start`**, also of a queued one,
  and `turn.start` itself says nothing of where it came from.
- **`$.session.messages()` leaves out what hooks added to a prompt; `{ as: "api" }` has it**, as text in the user's place.
- **`$` can't be passed on or kept in an object**: a module in which it is anything but the beginning of a call isn't loaded.
- **Claude writes its types into the directory of a mod** (`.claude-plugin/types`, `tsconfig.json`), which doesn't make it
  load the mod again.
- **The band above the prompt (`AbovePrompt`) is in no conversation and no request**, and stays while a turn runs or a draft is in the
  box. Without a button it takes no key. It is redrawn only after `$.ui.invalidate("ui.render")`. A menu and the transcript view hide it
  meanwhile, and once the person has folded it (`ctrl+x ctrl+a`) Claude says only that something is hidden there. A toast goes
  away by itself, and a status is one line.
- **A prompt that a hook refuses begins no turn**, and only what `next` returns in `prompt.submit` says so (`drop`, also for a
  `UserPromptSubmit` hook of the settings). The session's status is still `busy` at that moment. `turnId` in the event says whether a turn ran.
- **A prompt sent during a turn joins it at the next step** as a `queued_command` row, and what a hook added to it is stored
  beside it.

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
- **`turn/start` without a prompt begins a turn only if none runs** (0.180.0): Codex compares and starts in one step and otherwise
  answers `EmptyInput`, or `ActiveTurnNotSteerable` beside a compaction. So nothing of Meridian's gets into another turn. The text goes in
  as `additionalContext`, which the model gets as another tool's output, and the TUI shows only the entry `automation_run`, in the form
  of a scheduled task (`tui/codex/offer.rs`).
- **Codex cuts a long entry in the middle and doesn't say so**, by the model's limit or `tool_output_token_limit`. So an offer goes in
  as parts of 4,000 bytes or less, each with a mark of its own.
- **The TUI sends a prompt again under the same `clientUserMessageId`** when the turn that it should have joined is over, also after an
  Esc or an error. So the prompt's item doesn't say that the person is back.
- **Neither an `ok` nor the item proves that Codex has a text.** It answers a prompt with `ok` that it drops at an Esc, and it shows an item
  that it couldn't save. Only the thread's file proves it, and the end of the turn in that file proves the opposite: Codex writes in the
  order in which it took things in, and after a failed write makes up for all of it later.
- **Most errors for a turn prove nothing**, as Codex can fail after it has queued a prompt. `is_refusal` has the ones that come before
  that, and it knows them by their texts. Run `tests/live_codex_chat.rs`
  on each new version of Codex: it tells when one is worded differently.
- **After a TUI's connection broke off, the server asks it again** what it was asked before, under the same ID, once it has opened the
  conversation anew. Items that came meanwhile aren't repeated, and a resume may leave the turns out: `thread/turns/list` with
  `itemsView: "full"` has the running one with all of its items, also the prompts' `clientId`.
- **The TUI shows an item of a turn that it doesn't know**, if it has every field that Codex requires, such as `completedAtMs`. A `warning`
  is only counted below the prompt and read with F2. In Markdown a backslash before a bracket begins a formula, so `escaped` writes entities.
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
- **A replaced `bash` tool drops `PI_SESSION_ID`.** Pi sets it in its own tool alone, so Meridian's extension puts it into
  Pi's environment, where every shell finds it.
- **Pi has no permissions of its own**, so a policy that asks needs an extension that does. It runs with `--no-extensions`
  beside those that the launch names: one of the user's could start an execution after the last has ended.

### An extension in a person's Pi

What `clients/pi/meridian-next.ts` rests on, 1.12.0:

- **`--session` finds a session in every project, and asks to fork one of another directory. `--session-id` opens one of
  this directory or begins it**, with a warning. So a new chat names no session, and Pi's own name for it is reported by the
  hook. Pi saves a session once it has a message, and one that a `sessionDir` in its settings puts elsewhere isn't found by
  `is_session_saved`: `--session-id` then opens it all the same.
- **A widget (`ctx.ui.setWidget`) is in no conversation and no request**, and stays above the editor in a turn, with a draft and behind
  the settings, for 10 lines at most. `/new`, `/resume` and `/reload` take it away. A notice (`notify`) goes into what scrolls
  away.
- **`isIdle()` is false from the call of `sendMessage` on**, before its first `await`. So nothing fits between a look at the
  empty box and a submit in the same block. While handlers of `agent_settled` run Pi puts a submit off, and then runs it even in a
  session that was left. `isIdle()` is true all that time, so the client itself has to know that it has a submit put off. If another
  extension's run begins first, the line goes into that run's queue: it comes without `before_agent_start`, so without its text, and
  Esc drops it without an event. The next `agent_settled` says that it is gone in either case.
- **`isIdle()` is false in every summary**: an automatic compaction, `/compact` and the one of `/tree`.
- **An Esc that ends a summary isn't in `agent_settled`**: after an automatic one `aborted` is false and the last reply is good,
  and after the other two no run ends. The one sign that all three share is the `signal` of `session_before_compact` and
  `session_before_tree`, which aborts with the key. A stopped `/tree` has no event at all, and `session_compact_failed` comes
  only after Pi has sent what the person typed meanwhile. It is what says that an automatic compaction failed by itself, and it
  also comes when `/compact` finds nothing to do.
- **Pi may summarize before a run, also before one of ours**, and Esc there stops only the summary: the run goes on.
- **An Esc while Pi waits to try again after an error** leaves `aborted` false too, but the last reply in the branch is the error.
- **`before_agent_start` is the last moment before a run's messages are made.** What it returns becomes an entry of its own behind
  the first, and `abort()` there ends the run before a request. No event says that the preparation failed.
- **At `context` all of a run's messages are entries, and each entry is on disk**, written in the same call.
- **`getEntries()` is what this copy loaded and added.** What another process saved since is only in the file (`getSessionFile()`), which
  Pi makes with the first reply.
- **A prompt during a run is queued into it** and raises no `before_agent_start`, so nothing can go along with it.
- **`/new`, `/resume`, `/fork` and `/reload` end each extension and load it again.** Its `ctx` throws from then on.
- **An extension that can't be loaded keeps Pi from starting.** What one throws later is shown in one line, and Pi goes on.
- **Each request to the model has the instructions of `--append-system-prompt <file>` once**, also after `--session` and in a
  headless fork. They belong to the program and not to the session. Pi lists the file by its path under `[Context]` as it starts, and
  that list pushes what stood in the terminal before out of sight.
- **A menu of Pi's own is invisible to an extension**: the box reads as empty, and a turn can start behind it.

## Antigravity (`agy`)

- **`agy` names no message back**, so order alone ties a `user_input` step and a `result` to ours. That holds
  because one message is written at a time, and none while an execution runs.
- **`agy` exits after an interrupt and after every result but `SUCCESS`.** Its adapter isn't
  ready for another message from then on, because `agy` would lose it.
- **`agy` lists a denied action in every later `result` of the process**, once for each kind. So only a new entry, or
  an execution that ends on a tool the model never answered, was denied.

- **`agy` forks only as `agy acp`** (`session/fork`), which saves the fork without a message or a model call. A plain
  `agy --conversation` then resumes it. Nothing of the conversation is cached.
- **`agy acp` runs in no sandbox while it makes a fork**, whatever the policy says: it takes no `--settings`. As traced on Linux
  (1.6.4) it runs no tool and no hook, and of the project it reads git's configuration and what its plugins in `.agents` declare. It
  starts the user's own MCP servers (`~/.gemini/config/mcp_config.json`), as the `agy` that goes on with the fork does again.
- **A plain `agy` starts the MCP servers and hooks in a project's `.agents` without asking whether the user trusts it**, and
  outside of its sandbox.
- **`agy` runs commands in a sandbox of its own unless its settings say otherwise**, and an agent in it can't start spawns
  (1.6.4). On Linux it hides the person's home, except the directory it works in, so a `meridian` installed there isn't
  found. Where `meridian` is found there, it sees no process outside of the sandbox, so it starts no daemon
  (`platform::pid_namespace`). On macOS `meridian` runs, but may not connect to the daemon's socket.

### How `agy` is given its instructions

`agy` has no flag or setting for a system prompt. A text in a message is lost in a long conversation: a summary keeps the last 10
messages, each cut after about 10,000 characters. But the rule files of each directory that it is given with `--add-dir` go into the
system prompt of every request, beside the person's own and the project's. So `agy/rules.rs` turns the system prompt into
rules in `LaunchRequest::own_dir`, and `start_cli` writes them before `agy` starts. As seen with 1.6.5 and a scripted model:

- **They are there after each summary**, once, in a new conversation, a resumed one and a fork. A subagent gets them too.
- **A conversation remembers the directories that it began with, and reads what is in them at each launch**, even where the
  launch doesn't name them. With another directory on a resume it would have both texts. So each conversation has one
  directory for good, and every launch replaces all that is in it. A fork remembers none of its parent's, only what its own
  launch names.
- **All rules together have about 60,000 bytes, and each file 24,000.** What is over the first is only named in the prompt, and the
  person's rules went before ours. So ours take at most 28,000: the beginning, and the end, where the host says where the agent
  works. The lines between are in `whole.md` beside them, and the prompt says so.
- **Under a policy `whole.md` is in the launch's own directory for temporary files**, since a host closes the place of the rules, and a
  rule that opens one file inside a closed directory does nothing: in `agy` a denial wins at any depth. `agy` itself reads the
  rules outside of its sandbox. Without such a directory, and in strict mode (`Confirm`), in which `agy` reads no file, the prompt
  says that those lines are nowhere, and the report's `notes` say it to the person.
- **The directory counts as a workspace**: the prompt lists it, and `agy` may write there without asking. A policy denies that,
  because `agy` runs the hooks of such a directory outside of its sandbox.
- **`agy acp` takes a text for the system prompt** (`_meta.antigravity.systemPrompt.append` in `session/new`), which the
  conversation keeps, also in a plain `agy`. We don't use it: `session/resume` and `session/fork` with another text changed nothing for
  the `agy` that went on, so an agent whose task directory changed would go by the old one.

To see a summary soon, set `AGY_CLI_AUTO_COMPACT_OVERRIDE=40K`. It goes by the token count that the model reports.

### A person's `agy`

A chat rests on much that `agy` documents nowhere. `crates/meridian/tests/live_agy_chat.rs` asks the real one, with a scripted model and
without an account. Run it after each update of `agy`. As seen with 1.6.5 on Linux and macOS, and 1.6.4 on Windows:

- **`--gemini_dir=<directory>` takes the place of `~/.gemini`**, and `agy` follows links in it. `--add-dir` won't do for a chat: the
  conversation remembers that directory, so a bare `agy --conversation` would go on with our text, and one that `/clear` begins has it too.
- **`config/plugins.json` names directories of plugins elsewhere** (`entries`) and other such files (`inherits`), so ours stands beside the
  person's `config/plugins/` and theirs is inherited. A broken one of theirs is skipped, as without us. On Windows a path may have either
  separator, but no `/` before the drive.
- **A plugin has two names.** By the `name` in its `plugin.json` `agy` tells it from others: of two with one name it takes the project's
  (`.agents/plugins`, `.agents/plugins.json`), else the one whose path comes first in the alphabet, and drops the other without a word. The directory's name
  is in its server's name, `<directory>_<server>`, and in `config/config.json`, where `plugins.<directory>.enabled` turns it off. Of two servers
  with one name one is dropped too. `agy plugin list` knows only `config/plugins/`. `agy -p "/plugin list"` knows all of them and which are off, but not
  where they are; it starts the person's MCP servers, and hangs without a sign-in.
- **A plugin has its `rules/` and MCP server from the first turn on**, in every conversation of that window and in none
  of another. A bare `agy` has nothing of it later. The two rule files that ours takes at most are sent whole.
- **`agy` replaces `config/config.json` and `config/mcp_config.json` by a rename**, which puts a file in the place of the link.
  Turning a plugin on or off in `/plugin` is the first of these. Installing or uninstalling one happens in `config/plugins/`, which is the person's own.
  `antigravity-cli/settings.json` it writes through the link: `/model`, `/theme` and "always allow" are kept. So are the
  permissions for one project, in `config/projects/`.
- **`agy` moves a person's files when a server of it starts**, so in the TUI, `-p`, `agents` and `models`, but not in `--version`, `plugin list` or
  `mcp list`. Without `config/.migrated` it renames `rules/`, `skills/`, `plugins/`, `hooks.json` and `mcp_config.json` from
  `antigravity-cli/` into `config/`, leaves links with whole paths in the old places, and then writes that empty file. It does so in a home with nothing
  to move too. `agy agents` does it without a turn, a sign-in, a window or the network, in about a second. Each start
  makes `antigravity-cli/` and an empty `config/mcp_config.json` where there is none, but not always `config/plugins/`. In a home that is set up,
  `agy agents` also starts the person's MCP servers. What else it has migrated stands in `antigravity-cli/jetski_state.pbtxt` (3, 4, 5 and 11), without
  a word about which version did it. With one missing there it writes a `config/config.json` anew.
- **It deletes `antigravity-cli/plugin_data/<name>` at each start for a plugin that isn't installed.** Those of the person's plugins stay in a chat, as
  it finds them through the link. With `inherits` it doesn't clean there at all.
- **Its onboarding offers to import a Gemini CLI's extensions.** They land in `config/plugins/`, and only the first
  `config/import_manifest.json` in the launch.
- **In the person's `~/.gemini` stay** `antigravity-cli/mcp/meridian-next-chat_meridian/meridian.json`, the description of our tool, and sometimes the
  empty directory `antigravity-cli/plugin_data/meridian-next-chat/`. `agy` makes both, runs nothing by them, and doesn't tell its model of them.
- **Only the last `--settings` counts, and a list in it takes the place of the saved one.** So what the person passed, or else saved, goes into
  ours with the rule `mcp(meridian-next-chat_meridian/*)`. Their `deny` rules stay. A `settings.json` that isn't JSON, as with a
  comment in it, `agy` ignores whole.
- **It holds the lock `antigravity-cli/presence/<ID>.lock` for the conversation on its screen**: a new one from its first prompt on, half a second
  after Enter, and one that goes on or that `/clear`, `/resume` or `/fork` shows at once. The file stays there without the lock.
- **It says of each MCP call where that comes from** (`_meta`, `caller_of_tool`). In a subagent the root is the conversation on the screen.
- **A conversation keeps paths into the launch's directory**, of files that a tool wrote or a long output was put in. With that directory gone all of it still opens
  and runs, and only those paths lead nowhere.
- **`agy agentapi send-message <conversation> <text>` begins a turn**, or waits for the end of the one that runs. An Esc in the moment between leaves it unread, and it
  gets to the model much later. It needs `ANTIGRAVITY_LS_ADDRESS` and `ANTIGRAVITY_CSRF_TOKEN`. An `agy` that is killed first takes it in with the first prompt after
  it goes on, and asks the hook before it saves that prompt.
- **On Linux nobody outside is told either, but `agy` takes `ANTIGRAVITY_SERVER_CSRF_TOKEN` from its environment** as one more token of its server. It hands it on to no
  shell, hook or MCP server and writes it nowhere. The port is the only one that it listens on at 127.0.0.1. On macOS it takes the variable too, but then writes it
  into `antigravity-cli/daemon/cli_<port>.json`, where there and on Windows port and token stand anyway.
- **The hook `PreInvocation` runs before each call of the model**, with the conversation, and what it prints (`injectSteps`, `systemMessage`) is saved behind the
  person's prompt and in front of a message that began the turn. `agy` cuts one behind about 49,000 bytes, without a word. It stops waiting for the hook at its
  `timeout`, and goes on without it.
- **`antigravity-cli/conversations/<ID>.db` has it all, each step as it happens.** `steps.step_type`: 14 is the person's prompt, 15 an answer, 17 an error, 23 a summary, 101 a
  message or what a hook put in, 132 a tool. `executor_metadata` has a row for each turn that has ended, a protobuf: field 1 is why (4 by itself, 2 an Esc or a "no",
  9 `/compact`, 1 an error), field 3 the last step. An `agy` that is killed leaves none.
- **What the person queues during a turn is in the TUI alone** until that ends. After an Esc it is back in the box, after an error it is sent.
- **Its terminal sandbox has a `/proc` of its own processes only.** Its shells get an address and a token of `agy`'s server in any case.
- **`agy server` and `--server` run conversations in a process that all windows of a home share**, and that finds the person's sign-in in
  the system's keyring, whatever `HOME` is. Never start one in a test without a dead proxy and a dead session bus.

## An agent that works elsewhere than its CLI starts

Seen on Linux with real CLIs and a scripted model, each started in a main checkout for an agent that works in a linked
worktree of it (Claude 2.1.358, Codex 0.180.0, `agy` 1.6.5, OpenCode 2.6.7, Pi 1.12.0).

- **A relative path means the start directory**, in a command and in a file tool, with every CLI. Only `agy`'s file tool
  refuses one. Each command begins there again, whatever the one before did with `cd`. With `cd <worktree> && …` and full
  paths, files and commits land in the worktree, also after a resume and in a fork.
- **Claude asks before each edit outside its start directory, also in the mode `acceptEdits`.** So a launch without a policy names the
  worktree in `permissions.additionalDirectories` (`LaunchRequest::task_dir`). In `acceptEdits` it then edits there unasked, except in
  `.claude`, `.git` and `.mcp.json`, and in the default mode it still asks. An allow rule for `Edit` would have it ask in no mode. The
  setting loads nothing of the worktree's: no `CLAUDE.md`, rules, skills, agents, hooks or servers. A chat's TUI doesn't get it yet.
- **The rule for all of this: a call may go through in the worktree only if it does in the main checkout, or if a call that does the
  same there does.** It isn't kept for a worktree *inside* the start directory, such as `main/.worktrees/wt`: a CLI counts that as its
  own place, so the launch names no `task_dir` and repeats nothing, and a project's `Read(/.env)` doesn't hold in there. Where it can't be told, nothing is given, and the CLI does in the worktree what it does by itself.
  `live_a_worktree_lets_nothing_through_*` make the same calls in both and look at the files, not at what a CLI says.
- **Claude's rules that begin with one `/`, and its sandbox's relative paths, count from the main checkout only**, and in the worktree
  Claude would open what they close. So the launch repeats the project's and the managed ones for the worktree in the same
  `--settings` (`open_task_dir` in `claude/users.rs`). `sources` lists every file that Claude takes settings from, for this and for a
  launch with a policy: a new kind goes in there. Only what counts by its place is repeated, from `deny`, `ask`, and the sandbox's
  `denyRead`, `denyWrite` and `credentials.files`. **A relative rule with a `/` in it, also `./x` and `**/x/y`, is repeated too**: Claude counts it from the start directory and from
  `task_dir`, which may be `wt/crates` for a start in `main`. A name alone, such as `Read(.env)`, a variable and a host hold in both by themselves.
- **In doubt the worktree isn't opened**, and Claude asks there as before. The shim writes why to `daemon.log`. It is doubt when
  - a file can't be read, an entry isn't text, or the sandbox has an `ask` list;
  - a path may name something in the main checkout, or above it. Only `**` right after a part that holds both checkouts is taken for
    both, so `//**/.env` is doubt too. So is a path with `..`, `~user` or a leading `!`, and a `Bash` rule with the main checkout's path in its text;
  - a file to be repeated has another mode than `deny`, such as `mask`;
  - a `PreToolUse` or `PermissionRequest` hook has an `if` with a path that isn't whole. Claude counts that from the start directory only,
    a name alone too: `"if": "Read(.env)"` doesn't fire in the worktree, though a `deny` of the same does;
  - managed settings have `allowManagedPermissionRulesOnly`, by which ours wouldn't count, or a `policyHelper`;
  - either checkout's own path has a character that rules take for a pattern.
- **What isn't seen in Claude:** a rule in the *user's* settings with the main checkout's whole path. It doesn't count in the worktree, as
  in a Claude that they start there by hand, but before this Claude asked there, and in `acceptEdits` it no longer does. Nor managed
  settings that come from a server or, on macOS, from a profile. Nor a hook whose script compares paths by itself: one that refuses
  the main checkout's `.env` by its whole path refuses nothing in the worktree. And with `autoAllowBashIfSandboxed`, Claude's own sandbox lets a
  command read `.env` in a worktree that we didn't open, though the project's `denyRead: ["./.env"]` closes the main checkout's.
- **`agy`'s own terminal sandbox hides the worktree**, if the person has turned it on (`enableTerminalSandbox`, or
  `toolPermission: proceed-in-sandbox` with `--sandbox`) and the worktree is in their home: `No such file or directory`. In the main
  checkout a command reads and can't write, on Linux and on macOS, unless their own allow list has a `write_file` rule for it. So a launch without a policy gives `read_file(<worktree>)`
  and never a write rule, with `enableTerminalSandbox` and `toolPermission: proceed-in-sandbox`. The file tool then reads `.env` in the
  worktree without asking, which it asks about in the main checkout, but there `cat .env` doesn't ask either. In another mode it does, so
  nothing is given. **To see whether a command wrote, look for the file**: `Read-only file system` was once taken for a success.
- **`agy` counts a relative path in `deny` and `ask` from the main checkout only**, and our rule would open the same in the worktree. So
  nothing is given while there is an entry that isn't a whole plain path elsewhere, that has the main checkout in its text, or that covers all commands, as `command(*)` does: then `cat .env` isn't unasked in main either
  (`check_closed` in `agy/sandbox.rs`). `agy` has such lists in three places: `~/.gemini/antigravity-cli/settings.json`,
  `~/.gemini/config/config.json` and `~/.gemini/config/projects/*.json`. It also looks for an administrator's file in `/etc/antigravity` or
  `/Library/Application Support/Antigravity`; nobody tried one, so nothing is given where one is.
- **An allow list in `--settings` takes the place of the person's**, so theirs is in it; their `deny` stays. Never use `--add-dir` for
  that, with Claude neither: it brings in the rules, hooks and skills of that directory.
- **`developerInstructions` in a request that opens a Codex thread replace those of the person's configuration.** So
  `add_instructions` in `codex.rs` puts the two together, for a headless run and for a TUI (`TuiLink::open`), after
  `config/read` has said what the person's are. `-c developer_instructions` for `codex app-server` would replace them
  too, and every user of the machine can read an argument.
- **Codex keeps them in a conversation that goes on only if it gets them again.** Its history has them until it is
  summarized. Then Codex writes down anew what the thread was last opened with, so without them the agent forgets where
  it works. They don't come twice before that. Give it its own: with those of another chat, whose TUI it was
  opened in, its agent went by one directory before the summary and by another after it. A copy (`thread/fork`)
  goes by its parent's. What its history doesn't have yet is [added to that](#a-system-prompt-that-changed).
- **`agy` keeps them as rules**, not in a message ([How `agy` is given its instructions](#how-agy-is-given-its-instructions)).

`crates/meridian/tests/live_places.rs` shows where each starts and what it is told, against a scripted model and without an
account. Run it after an update of a CLI. OpenCode and Pi reach that model by a provider of their own in `opencode.json` and
`models.json` (`openai-completions`); `agy` by `"modelProvider": "gemini"` in its `settings.json`, any `GEMINI_API_KEY`, and `GOOGLE_GEMINI_BASE_URL`. Give each a home of its own, and no network.

Where a person finds the session without Meridian, by what they run:

| | In the worktree | In the main checkout, where it started |
|---|---|---|
| `claude --resume` | not listed until `ctrl+w` (all worktrees) | a chat is listed. A spawn is in no list, since Claude leaves headless sessions out |
| `claude --continue` | nothing found | the last chat |
| `claude --resume <id>` | opens it, and works in the worktree from then on | opens it |
| `codex resume` | not listed until the filter is `Repo` or `All` | listed |
| `codex resume <id>` | asks which of the two directories to use | opens it |
| `opencode session list` | listed | listed |
| `opencode -c` | begins a new one | opens it |
| `pi -r` | not listed until `tab` (all) | listed |
| `pi -c` | begins a new one | opens it |
| `pi --session <id>` | offers a fork into the worktree | opens it |
| `agy conversations list` | listed | listed |
| `agy -c` | begins a new one | opens it |
| `agy --conversation <id>` | opens it, and works in the main checkout | opens it |

So the main checkout is the place to look. `spawn show` names it as "Its CLI starts in", with the session's ID.

## A system prompt that changed

What each CLI does with another text for a conversation that is there, by `crates/meridian/tests/live_places.rs`:

- **Claude sends the one it wrote down with the first request**, also after `--fork-session` and `/resume`. With
  `--system-prompt-snapshot off` it sends the launch's own, and leaves what it wrote down, so that the next launch without
  the option has the old one again. Then the first turn reads the whole conversation again (Haiku: 7,114 tokens written to the
  cache in place of 45), and later ones don't. The option came with 2.1.257 (2.1.253 to 2.1.256 were never published). A
  Claude before it takes each launch's own, but ends with `unknown option` if it is given that. Why the option isn't
  always there: Claude's own part of the prompt would be made anew too, and every update of Claude would cost the cache.
- **A compaction and `/clear` end what Claude wrote down before, with the option too.** So a chat needs the option no more after
  them, and `read_tui_hook` says so for the hook's sources `compact` and `clear`. Tried with 2.1.358 by the requests that it
  sends: begun with one text, resumed with a second and the option, then resumed without it. After `/compact`, also with no turn
  before the exit, and in the conversation that `/clear` begins, the second one is sent, and still when that launch has a
  third. After an automatic compaction nothing is written down: the next launch without the option sends its own text and
  writes that down. The conversation that `/clear` left keeps the first text. A headless Claude does the same
  after an automatic compaction, but its adapter doesn't tell the host, so there the option stays.
- **In a TUI with the option every conversation gets the window's text**, `/resume` of another one too. Without it that one
  has its own.
- **Codex goes by what its history has**, so `thread/inject_items` adds the text there as a developer's message. That is in
  the thread's file once Codex has answered, also if it is killed right then. What came before stays in the cache.
  A person's TUI doesn't show it. Where there is no text any more, a message says that the earlier ones no longer hold.
  Say outright that what the new text leaves out no longer counts: told that it replaces the old one "wherever they differ",
  `gpt-5.6-luna` went on with a line that was gone.
- **OpenCode tells the model by itself**, in a `<system-update>` after the conversation, once the session's entry is another one.
  So the adapter writes that again, or deletes it where there is no text any more: the model then reads that it "no longer
  applies". It is on disk once OpenCode has answered. Deleting one that isn't there answers 204 too.
- **Claude's option without a text takes the old one away.** The request then has only Claude's own part.
- **Pi and `agy` take the text of each launch.** The first turn after a change reads the conversation again.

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
- **OpenCode's background service runs on what was cut off**, with nobody asking for it. A bare `opencode` starts that service
  (`opencode serve --service`), and so do most other commands of the CLI. Until Mars 0.56.10, so did a refresh of Mars's list of
  models. OpenCode marks a session in its database while an
  execution runs (`session_v2.time_suspended`), and only an execution that succeeds, fails or is interrupted takes the mark
  away. One that ends with its server keeps it, also after a closed stdin, SIGINT or SIGTERM. When the service starts, it
  gives each marked session a message ("The server restarted while you were working…") and runs it, whichever process it was
  of and however old it is. Our server (`serve --stdio`) never does that.
- **So nothing may run in our server when it ends.** `opencode/rest.rs` cancels the jobs, interrupts every session that
  `/api/session/active` names, waits for each and looks again. A job that still reads as running after OpenCode said that it cancelled
  it is one that an earlier process was killed with: OpenCode lists it for good, and it is let be. For the jobs of a deleted session
  OpenCode answers 404, and nothing runs there. Any other answer leaves it open whether something runs. A subagent has a session and a mark of its own, and runs
  on while its parent is idle. Jobs come first, with `quiet=true`, or the result of each would start its parent again.
  Every end goes through this, by `on_close` or `give_up`. After 10 seconds the adapter reports `session.interrupt` and lets the server end.
  `crates/meridian/tests/live_rerun.rs` shows with a real service that nothing runs on. Run it after an update of OpenCode.
- **Limit: a turn that is killed runs on when the service starts**: its shim or server got SIGKILL, the shim SIGTERM, the
  machine went down, or the server hung for those 10 seconds. An interrupt from the next server does nothing (`interrupted:
  false`), as nothing runs there, and OpenCode has no other call that takes a mark away. Only a further turn in that
  session does: `spawn --continue`, for one.
- **Limit: a service that starts while a turn of ours runs takes that up as well.** Both then ask the model, and OpenCode marks our
  running tool call as aborted while its command goes on.
- **What the service runs on isn't held to what we set.** It keeps the session's directory, model, system prompt and history. It
  doesn't have our environment, so not the policy in `OPENCODE_CONFIG_CONTENT` either: a command that waited for a permission in ours ran
  there unasked, and the project's config, MCP servers and plugins are back.
- **The person can turn the service off**: `opencode service set disabled true`, for all of their OpenCode. Each `opencode` then
  has a server of its own, and neither limit applies. The marks stay, so what was cut off runs once the service is started again.
- **OpenCode's system prompt is an instruction entry of the session** (`…/instructions/entries/meridian`), so the
  conversation keeps it in the bare CLI, a resume and a fork, as with Codex. A config agent would be missing in the bare
  CLI, and the `instructions` of a config are declared void there, after which the model distrusts them.
- **An OpenCode TUI's conversations are read from its requests** (`from_tui` in `tui/opencode.rs`). It opens one, or goes to another
  tab, without a request that says so, and asks for things in tabs at the back too. So a conversation is entered at the first request
  that names it and isn't a read, as many of them have its agent or its model work: `/btw` (`generate`), an empty title, an answer to
  a question, or undoing. Deleting it and `view` don't enter it: the TUI sends `view` by itself for each tab that the person comes past.
  Only a prompt, a `/command` or a skill shows where the person is. A subagent's session has a
  `parentID`. The TUI chooses the ID of a prompt, and the server that of a session.
- **Limit: an OpenCode automation and a plugin's own RPC enter no conversation**, as their addresses name none. OpenCode also starts
  automations by itself, with no request at all. In 2.6.7 the TUI only reads by RPC, and `/goal` is a `/command`.
- **The built-in terminal's WebSocket comes without the password**: the TUI fetches a ticket with it and puts that in the address
  (`has_ticket`). It is the one route on which OpenCode takes a ticket, and it answers 400 for a bad one.
- **`opencode --server` has no option for the model.** A new conversation takes the one of the server's configuration, and one that goes on
  is told by `POST …/model`. The TUI needs `provider/model`.
- **A server that has just started has no models for about a second.** A prompt sent then opens the TUI's dialog "Connect an integration",
  with the text kept. So the shim starts the TUI once `GET /api/plugin` names something, or after 5 s. `/api/model` isn't the one to ask: it lists
  the built-in models a moment before those of the person's configuration are there.
- **`POST …/synthetic` gives a conversation a text that isn't the person's**, under an ID that we choose. The TUI shows its `description`. OpenCode
  saves it, begins the turn and then answers, and it documents none of that order. In a turn that runs, it is read at the next call
  of the model instead of being refused. A post that is saved may begin its turn after its connection broke.
- **The person's prompts have IDs of the TUI's making**, and `session.inbox.delivered` names them when a turn takes them in.
- **Events come up to 70 ms after what they tell of**, and a stream of events says nothing of what was before it.
- **`tui.toast.show` shows a box in the corner of the TUI**, if it names the directory of the tab in front. The person can close it, and an
  error of OpenCode's takes its place.
- **For an unknown `--session` the TUI begins a new session by that ID**, without an error. So the shim asks for the session first.
- **`!command` and the built-in terminal get no `OPENCODE_SESSION_ID`**, though what the agent runs does.
- **An OpenCode MCP server says of each call which session it is from** (`_meta`, `ai.opencode/sessionID`): after `/new` and in a fork too.
  A subagent's is its own, which `parentID` ties to the one that began it. So the shim asks OpenCode about each session that begins to work and that
  no TUI has used (`Link::meet`), and about the sessions above it. In 38 tries, with a model that answers at once, that was on record before the subagent's first call.
- **An MCP server in `OPENCODE_CONFIG_CONTENT` is there for one process**, in every directory, beside those of the person's files. One of the same name
  replaces theirs. The variable may mix OpenCode's old and new forms, so ours goes under `mcp.servers` whatever else is in it. What
  the agent's shell runs gets the variable too.
- **OpenCode's rules can't say "allow, unless the person denies it"**: the last one that matches counts, an agent's own come after all others, and a policy can
  only forbid. So there is no rule for our tool, and the shim answers `permission.asked` for it. In 1,370 looks at the TUI
  the question never showed. A tool that is denied isn't offered to the model at all.
- **OpenCode gives a tool call twelve hours**, and `mcp.*.timeout.execution` changes that. A server that isn't there within two seconds of the first prompt is
  left out of that turn. One that dies in a call gives the model the reason, and is started again for the next.
- **OpenCode keeps what tools a server has** for a month, in its database (`kv`, `mcp/tools/<hash>`): their names and descriptions, under a hash of the
  configuration. Ours is always the same for one build, so it is one server's worth of rows, and OpenCode does nothing by them unless it is given that server.
- **OpenCode keeps the open tabs by the server's address**, and ours has another port each time. So they aren't there the next time, and
  each start leaves two small files in OpenCode's state directory.
- **A fork takes the instruction entry with it**, so only one that began elsewhere is given a new one. OpenCode then says in the
  conversation that its instructions were updated.
- **OpenCode is made to ask by a policy in `OPENCODE_CONFIG_CONTENT`**: it lasts as long as the process and leaves the
  user's `deny` rules. A session's own `permissions` would override those, and stay. Then the project's
  config is left out, with its `deny` rules, MCP servers and plugins, as Claude's is: a policy in it would come first
  and could allow everything. The user's own config could still lift it, so the adapter
  reads that first. What the variable held in the host's environment is replaced.

## What a sandbox policy holds

A launch with a `SandboxPolicy` reports for each axis what holds (`EnforcementReport`). `tests/live_sandbox.rs` is what
`Native` rests on: it runs the real Claude and Codex with a scripted model on Linux and macOS, each denial with a
control.

The words that the code and this page use:

- **Reopened** is an axis that holds, less what the user's own settings open again, such as a directory that they let
  Codex write in, or a command that signs them in to Claude. They know of it, so it is to be told and no reason to refuse. What an administrator's settings open is
  `Partial`, and an axis whose protection is switched off is `Unsupported`. The report keeps every cause, and the worst counts.
- **A weakness** is one cause with all the axes that it weakens, and what a person can do about it. Printed, it is a whole line for
  them. One command that signs in weakens every axis, and is still said once.
- **A stand-in** is an empty file or directory that the engine lays where a protected one is missing, so that nobody can create it.
- **Litter** is what a CLI lays for the same purpose, and leaves behind if it is killed.
- **The ledger** is a directory of the host's, closed to every CLI. In it a file, `stand-ins.json`, says which stand-ins and litter
  there are and which CLIs need them.

| | Linux, macOS | Windows |
|---|---|---|
| Claude 2.1.358, `Deny` | all native, but `ExtraRoots` where the task is a linked worktree of the start directory, and all `Reopened` where a command signs the user in | nothing |
| Codex 0.180.0, `Deny` | all native, but the sockets where the network is open | nothing |
| Claude, `Confirm` | it asks (`Approvals`), without a sandbox | the same, not tried |
| Codex, `Confirm` | as with `Deny`, and it asks for the rest | it asks, not tried |
| Antigravity | in part | nothing |
| OpenCode, Pi | with `Confirm` they ask, in part. No sandbox | the same |
| ACP | refused with `Confirm`, else nothing | the same |

**After an update of Claude or Codex, run that test on both systems, and only then raise `SHOWN` in its `sandbox.rs`.** An
older version than that is never native.

**On Windows a policy with `Deny` sets nothing**, whatever the CLI, and the report says `Unsupported` (`is_given_up` in `adapter.rs`):
no CLI has a sandbox there that holds. One with `Confirm` needs none to ask, so its settings are given there too.

**In Claude a root inside a directory that `deny_read` closes can't be used as its mode says.** In Codex it can, since of two entries
the longer path counts, but on Linux one for reading stays closed. Where a root can't be used, `ExtraRoots` is `Partial`.

**A CLI starts in the directory that the host checked, or not at all**: on Linux and macOS `start_cli` opens it without following a link,
and the CLI starts from that. So a host gives its canonical path.

What no policy promises, whatever the report says: a protected name deeper down (`sub/.claude/`), a script in a writable
directory that a committed hook runs, a hard link into a denied directory from before the launch, the MCP
servers that the host gives a CLI, and with every CLI but Claude the hooks and MCP servers of the user or of a project that they
trust. All of these run outside of the sandbox. **Nor a repository that the agent makes
further in and adds with `git add`:** their owner's next `git status` in the checkout around it goes into it, and obeys its
`config`, so a program named in `core.fsmonitor` runs (git 2.43.0).

**A path that is itself a link isn't held**, so a host refuses one: in Claude's sandbox on Linux an agent can put a directory in the
place of a protected link, and Codex on Linux runs no command at all then. On macOS both hold it.

**On Linux a closed file that is replaced is open to a command that runs then**, with either CLI, and so is one that is made
meanwhile: the sandbox lies over the file that was there when the command began. The next command finds it closed. A closed
directory stays closed whatever is replaced in it, and on macOS a file does too. `tests/live_confinement.rs` in
`crates/meridian` shows it.

**Git takes a directory for a repository if it has `HEAD`, `objects` and `refs`**, and obeys the `config` in it, wherever its `.git` holds
none. An agent can bring that about by renaming `.git/HEAD`. With a file `commondir` git looks for all but `HEAD` where that leads. So a host
has to keep `commondir` and one of the others missing at each root, whatever several agents do together: the rule is with
`Signs` in `crates/meridian/src/git.rs`, and what follows from it in `sandbox.rs` there. A stand-in for `objects` or `refs` is a file
that nobody can run, which git doesn't take for them. Never keep `HEAD` while another will do: whatever lies there makes `git diff HEAD`,
`git reset HEAD` and `git show HEAD` fail as ambiguous, for the person too.

### How an agent under a policy reaches its host

Its shell reaches no socket. So the host names an MCP server (`Sandbox::server`), which the CLI starts outside of the sandbox. It is
approved without asking, under `Confirm` too: the host decides in it what a call may do. Nothing is written into the user's or the
project's files, and it is there in a new, a resumed and a forked conversation (`live_sandbox_reaches_the_host_through_its_server`).

| | How it is given | A call without a limit of ours | Our limit | What the agent sees at the limit |
|---|---|---|---|---|
| Claude 2.1.358 | `--mcp-config`, with an allow rule `mcp__<name>` | ends after 30 minutes without a word of progress | `timeout`, in ms | `MCP server "…" tool "…" timed out after 5s` |
| Codex 0.180.0 | `mcp_servers` in the thread's `config` | ends after 5 minutes | `tool_timeout_sec` | `timed out awaiting tools/call after 300s` |
| Antigravity 1.6.5 | a plugin in the conversation's own directory, with an allow rule `mcp(<name>_<name>/*)` | ends after 3 minutes | `timeoutSeconds` | `timed out after 3m0s: context deadline exceeded` |

- **Each gets a limit of a day** (`CALL_LIMIT_SECS`), since a call may wait for another agent. One of 45 minutes was seen to come back in each.
  Claude's own `timeout` is hard: progress doesn't move it.
- **The server has to answer every request, also with an error.** With so long a limit `agy` waits for ever on one that leaves
  `server/discover` open, before it takes the first message.
- **A launch whose server doesn't start ends with the reason, before the agent does anything**, with Claude and Codex. Codex does that itself, since
  the server is `required`; without that the first request goes to the model without its tools. Claude would go on without it, so the adapter asks (`mcp_status`)
  after the settings and before the first message, until it is `connected`: Claude itself gives up after 30 seconds, and says why
  (`failed`, with `error`). **`agy` goes on without the server and says nothing of it**: nobody found a line of its that does.
- **The server's name has to be one that nobody else has**, and `meridian` isn't: Python's Meridian tells people to add a server of that
  name to Codex. A server of the same name changes ours or takes its place, so the launch is refused, with the file to look in. Codex joins
  the two key by key, and says in `config/read` which file has one. `agy` starts the other in place of ours, and our allow rule
  approves it: a plugin in a directory of that name or with it in `plugin.json`, or the key `<name>_<name>` in `mcp_config.json`, in
  `~/.gemini/config`, `~/.gemini/antigravity-cli` or in the project's `.agents`, `.agent`, `_agents` and `_agent`, also in the directories above. **It isn't seen
  if a plugin of Codex's brings it**, which nobody tried. In Claude ours wins and theirs doesn't start, so nothing is refused.
- **A `plugins.json` or `plugins.txt` in one of those places leads `agy` to plugins anywhere**, so a sandboxed launch with our server is
  refused where one is, whatever it names. `agy plugin install` writes none. **An agent can plant one**: a sandboxed command may create
  `.agents` in a project that has none. That closes only the way to our name. A planted server of another name still runs beside ours,
  outside of the sandbox, which the report says as `Partial`.
- **Its program has to be named by its whole path.** A CLI looks a bare name up on `PATH`, at each start, and starts it outside of the
  sandbox: an agent that can write in one of those directories would put its own there.
- **Codex's thread takes its table of servers in place of the launch flags'**, so ours is in the thread's. It hands the server only
  a few variables and those in `McpServer::variables`. Claude and `agy` hand on all of theirs.
- **Codex in its code mode lets a call go after 30 seconds**, and the agent asks for it again with its `wait` tool.
- **`agy` in strict mode (`Confirm`) refuses every call, whatever is allowed.** So the server isn't there, and the report's `notes` say so.
- **OpenCode, Pi and an ACP agent get none** (`takes_server`): they have no sandbox, so their shell reaches the host. Pi has no MCP.
  A person's OpenCode chat gets one ([OpenCode](#opencode)).

### Temporary files

`Sandbox::temp_dir` can be written like a root of the policy, and is `TMPDIR` for Claude's and Codex's commands. `/tmp` is closed to a Codex with our
profile: without the directory `mktemp` fails, and Python finds no place. So every launch with a policy needs one. The report doesn't count
it among what was granted, and the policy may not close it.

- **Claude has a directory for each user, `/tmp/claude-<uid>`, open to every sandboxed command of all their sessions.** With
  `CLAUDE_CODE_TMPDIR` it uses a `claude-<uid>` in ours, and that one is closed.
- **Claude ignores a longer path without a word**: with `/claude-<uid>` it may have 44 bytes, on both systems. So the engine refuses a
  directory of more than 30 (`TEMP_DIR_BYTES`). A place in `/tmp`, which is `/private/tmp` on macOS, is short enough; one in a home may not be.
- **Codex gets it as `shell_environment_policy.set.TMPDIR`**, which reaches its commands and neither Codex nor the servers: an agent writes
  in there, and those have no sandbox. A person's `include_only` in that table that leaves out `TMPDIR` drops it.
- **`agy` keeps `/tmp`**, which its sandbox leaves open.
- **On macOS `mktemp` without a template fails all the same**: it goes by the system's directory for the user (`/var/folders/…`) and not by
  `TMPDIR`, and that one is closed. `mktemp "$TMPDIR/x.XXXXXX"` works, and so does Python.

### What each CLI runs or obeys in a project

Traced in a scratch home without a network, and tried where it says so. `project_files` has these names. `AGENTS.md`, `CLAUDE.md` and such are left
out: they only go to the model.

| | |
|---|---|
| Claude 2.1.358 | `.claude`, `.mcp.json` |
| Codex 0.180.0 | `.codex`, `.agents` (skills, plugins) |
| OpenCode 2.6.7 | `.opencode`, `opencode.json`, `opencode.jsonc` (an MCP server in it was started), and the skills in `.agents` and `.claude`. It doesn't look for a `tui.json` |
| Pi 1.12.0 | `.pi`, `.agents` |
| Antigravity 1.6.4 | `.agents`, `.agent`, `_agents` and `_agent`, each with its `hooks.json` and `plugins`, and `.gemini/config.json`. Before a sign-in it runs nothing, so only the reading was seen. It also looks for `.codeium.yaml`, whose use nobody knows. It doesn't look for `.agy` |

### The version that runs

`--version` is asked before the start, and a launcher could start another one then. **Both say it once they run and before the first
message:** Claude in its answer to `initialize` (`claude_code_version`), Codex in its answer to `initialize` (`userAgent`,
`<client>/<version> (…)`). Under a policy the adapter compares it (`LaunchRequest::check_version`): another version, or none, ends the
launch with `sandbox_unsafe` before any message. A launch whose version nobody knew is let through, since its report promised nothing.

The others can't be compared, and no axis of theirs is native: `agy`'s first line and Pi's `get_state` name no version. An ACP agent may
say its own (`agentInfo.version`), which nothing reads.

### Claude's sandbox

- **Claude's sandbox confines the shell alone, and its rules the other tools alone**, so every path and host is in both. A
  `Write` rule does nothing: `Edit` stands for all tools that write.
- **In Claude a denial wins at any depth.** What a policy grants inside something closed can't be written, and is reported. So the
  start directory has to be writable as a whole for a task in `crates/foo`.
- **Claude's sandbox keeps `<start>/.git/worktrees` read-only by itself**, so an agent that starts in the main checkout can't commit in a
  linked worktree. `additionalDirectories` would open that, and with it the whole main checkout.
- **Claude joins the lists of all settings, and a single value is the strongest source's**: managed, ours, the project's, the user's.
  So nothing that we pass takes back what a list opens, and that is why it loads none but ours and the managed ones: "What Claude
  leaves out, and gets from us".
- **Claude writes its memory without asking, under any mode**, in the account directory, and later sessions read it. So our settings
  turn memory off (`autoMemoryEnabled`). The file tools can't write in the account directory at all: agents, skills and settings
  there would open the next session. A root inside it can't be written then.
- **`WebFetch` reaches hosts of Claude's own choice, such as `docs.python.org`, whatever the lists say.** So with a list of hosts `WebFetch` is
  denied: an agent gets less than the policy allows, and the shell reaches the allowed ones.
- **`EnterWorktree` makes a worktree in a protected `.claude`**, so it is denied. A subagent with `isolation: worktree` still makes
  one, and can't write in it.
- **`git add -A` fails on Linux in the directory that Claude starts in**, with or without a policy of ours: Claude lays devices over
  `.bashrc`, `.mcp.json` and others, and git adds none. Adding files by name works.
- **On macOS a program that asks the system about certificates, such as curl, fails inside the sandbox** at hosts that are
  allowed. `enableWeakerNetworkIsolation` would mend that and open a way out, so it stays off.
- **`/tmp/claude-<uid>` is always writable**, and it is the shell's `TMPDIR`, unless the launch has [a place for temporary
  files](#temporary-files).
- **On macOS a bash of a policy may miss what `.bashrc` exports**, if the host has no `SHLVL`, as a daemon that launchd or ssh started. A
  bash reads that file for a plain command when its input is a socket and no other shell is around it, by `SHLVL`. The sandbox puts two
  shells around it on macOS, and no `SHLVL` that we could set makes up for them: bash never counts below 0. Its functions,
  aliases and `PATH` are there all the same. A host that gives its CLIs `SHLVL=1`, as a terminal does, has the same shell with a
  policy and without: neither reads the file.

#### What Claude leaves out, and gets from us

A Claude with a policy gets `--setting-sources ""`: no settings but ours and the managed ones, so what holds doesn't depend on
anybody's file, also not on one that is written while it runs. Without a screen it would take the settings even of a project that nobody
trusts. The other ways were tried with 2.1.358. `--setting-sources user` or `project` loads the hooks and allow rules of that
source. `--bare` takes no sign-in from the account. `--plugin-dir` on the project's `.claude` finds its skills, but renames its agents, runs its hooks
and servers, and lets a skill's `allowed-tools` write outside.

With the settings goes much that nobody would look for there, all `CLAUDE.md` files among it. `users.rs` and `carried.rs` read what an agent has to keep
and hand it over (`Carried`):

- **What the user and the project forbid** goes into our settings: `deny` and `ask` rules, `denyRead`, `denyWrite`, `deniedDomains`,
  and `credentials`, which only ever deny in ours. Under `Deny` an `ask` is a no. It is taken from a project that nobody trusts too, since it only closes. A rule's
  `/path` begins at the place of its own file, so it is written out as a whole path. **In `sources` the user's file comes last**: a rule with
  `!` takes back what stands before it. `sandbox.filesystem.ask` is left out, since Claude may let it write.
- **What signs the user in** stands in their settings for some: a variable in `env` (`SIGN_IN`), or a command such as `apiKeyHelper`
  (`HELPERS`). Without it Claude says only "Not logged in". A variable goes into the CLI's environment, where the host's own wins. A
  project's sign the user in only if they trust it.
- **A command that signs in runs outside of the sandbox**, and reads files that an agent may have written. So the report says `Reopened` for every
  axis, and names it. Besides the helpers any provider but Anthropic counts (`PROVIDERS`), whoever turns it on: it may sign in by a
  command that its own files name, such as `credential_process` in `~/.aws/config`, and nobody reads those files.
- **A helper gets nothing else of `env`**, and may then sign in as somebody else without a word. Nobody can know what a command
  needs, so `EnforcementReport::notes` names the variables, never what is in them. A host shows the notes before the launch.
- **`env` in Claude's state is applied all the same**: in `.config.json` in the account directory if that is there and not empty, else in
  `.claude.json`. Ours wins, so our `env` gives each of those variables the value that it would have without, but for those that sign
  in.
- **Two variables open the sandbox of a Claude that loads no settings** (`OPENERS`): `CLAUDE_CODE_PLUGIN_DIRS` loads plugins, whose hooks run
  outside and approve anything, and with `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` a command writes wherever the user may. They are
  taken out of the environment, and our `env` empties them. They were found by giving Claude 2.1.358 every name in its binary that looked like a
  variable of its own, with a directory, a program, a file of settings and `1`. A new version may have more, so do that again.
- **Some variables run a file before the sandbox is there**: `BASH_ENV`, `ZDOTDIR`, `HOME`, `CLAUDE_CODE_SHELL`, `SHELL`, `PATH`, `SHELLOPTS` with `PS4`,
  `LD_PRELOAD`, `LD_AUDIT`, and `GCONV_PATH` with `LOCPATH` all did. So `RUNNERS`, `SHELL_FILES` and those two directories are in our `env` whatever was
  found, with what the host gives, and a later change to Claude's state doesn't matter.
- **Empty isn't always the same as none**, and an ordinary shell has to stay as it is (`live_sandbox_leaves_the_shell_as_it_is`). With an empty
  `ZDOTDIR` zsh looks for its files in `/`, so it is the home directory. A bash that is given any `SHELLOPTS` hands its own `set -e` and `-u`
  on to every script that it calls, so that one is set only where Claude's state has it, and `PS4`, which holds what would run, always. What
  still differs: zsh's `set -x` begins its lines with bash's `+ `.
- **`BASH_ENV` and `ENV` are lost to a person who has them**, and so is a `ZDOTDIR` where an agent may write. What Bash reads from
  `~/.bashrc` and the like stays.
- **What still gets through** is an exported function of bash (`BASH_FUNC_name%%`) that is added to Claude's state between our reading and the start: its
  name can be any. So a host never gives an agent write access to that file.
- **A `CLAUDE_CODE_SHELL_PREFIX` in the user's settings isn't used**, and the notes say so. The host's own is.
- **The instructions** go into the system prompt through `initialize`, on standard input: an argument is too short for some, and
  everybody on the machine can read it. `appendSystemPrompt` there replaces the flag of that name, so the host's own text goes the same way.
  Claude records the prompt with the conversation, and a resume or a fork keeps the first word for word, unless
  [the instructions changed](#a-system-prompt-that-changed): the provider's cache holds. A conversation that began without a policy keeps the instructions and the skill list that it was shown then.
- **Subagents aren't shown that prompt.** They get the same text by `--append-subagent-system-prompt`. Where it is too long for an
  argument, the instructions are only named there, and the lists stay.
- **After a resume the conversation has the project's instructions that it began with, and its subagents have today's**, until the
  host's own text changes, with which both have today's. Without a policy a
  conversation is shown the new ones beside the old.
- **`AGENTS.md` counts where neither the project nor a directory above has a `CLAUDE.md` or `CLAUDE.local.md`**, also in `.claude/` and also from above. That is what
  Claude does (`live_sandbox_takes_agents_md_as_claude_does`). Whoever tries it needs a directory with none above: a home often has one.
- **Rules for some files, and the `CLAUDE.md` of a directory further in, are only pointed to**: Claude loads them when it reads a file
  there, and nothing outside of it can do that.
- **No file that the policy closes is handed over, whatever link or import names it**, and none of the project's instructions from outside of it
  unless the user let Claude include those (`hasClaudeMdExternalIncludesApproved`). Every file is opened by its real path, and
  not if a link has taken a place in that by then.
- **A file that a `deny` rule for Read covers is named in the prompt and not shown, and so is all that it imports.** Claude's own Read
  decides, and the notes tell the person. Claude takes a rule as a pattern of `.gitignore`, so `Forbidden` uses the `ignore` crate. What Claude does beyond that,
  tried with 125 rules: capitals don't matter, braces are plain characters, `[!a]` covers an `a` (so any brackets count as `?` here), `.` or `..` inside a pattern makes it find nothing, and links are
  followed in the part before the first wildcard. A rule that can't be read covers everything. The files in the account directory that the user's own
  `CLAUDE.md` consists of are shown all the same, as Claude does.
- **The project's skills, commands and agents are lists: a name, a description and the file**, which the model reads. So nothing in one takes effect, neither
  `allowed-tools` nor hooks, a `permissionMode` or a command in its text. The Skill tool doesn't know them, and `/name` arrives as text. For an
  agent the model starts `general-purpose` and has it read the file. **An agent so loses its own model, effort, tools and
  limit of turns, and has to read the skills that it names.** Handing agents over by `initialize` would keep those, and Claude drops one
  with a field that it doesn't like without a word, or all of them.
- **What stands at the top of a file is read as YAML, and Claude takes more than that**, such as `description: Use when: it rains`. A skill or agent
  that can't be read so is still in its list, by the name of its file and its first line, and the notes name it.

Everything else that stands in the user's files is gone for a sandboxed agent: their skills, commands and agents, plugins, MCP servers of theirs and of
the project, hooks, memory, model, language, output style and status line. The host passes MCP servers with `--mcp-config`, and those are found.

**The adapter checks it** (`check_loaded`): `get_settings` names each source that Claude loaded, and one that is neither ours nor managed
ends the launch with `sandbox_unsafe`.

#### What else a setting opens

- **Managed settings, an administrator's, are above ours, so what they open is reported**: a list as above, a `sandbox` value that isn't ours, one that we
  don't know, an approving hook, memory, `BASH_ENV`, one of `OPENERS`, and an allow rule for a tool that the policy doesn't settle. Under `Confirm`
  the same for `Approvals`, where every allow rule but one for reading counts. `managed-settings.json` and the files in
  `managed-settings.d` were tried on Linux.
- **The adapter asks the running Claude for them again** (`get_settings`, whose `policySettings` is all of them together) before the
  first message, and gives up with `sandbox_unsafe` if they open anything that they didn't when the report was made, however weak
  the report was: the host decided by all that it said. Claude joins the managed files before anything counts, and so does `read_setup`, or
  two that open something only together would end every launch. macOS preferences and the
  server's settings should be in there, and nobody has seen that. **It holds for the moment of the start:** the server's may
  come later, and Claude takes up any changed settings while it runs. So override what can be overridden.
- **`BASH_ENV`, `ENV` and `ZDOTDIR` don't reach a launch with a policy**, neither from the host's environment nor from `extra_env`, whatever
  the CLI. The file that they name would run outside of the sandbox. Claude gets a `ZDOTDIR` back by our `env` if no agent may write there.
- **Nobody looked at** plugins that managed settings turn on, Windows' registry, `policyHelper`, or whether `SendMessage` reaches the user's other sessions.

### Codex's sandbox

- **Our permission profile is in the thread's `config`, never beside `sandbox`**, which would take its place. The process gets
  `default_permissions` too, or `config/read` fails for a user who has profiles and no default.
- **Codex merges a second `permissions.meridian` with ours, key by key**, and so could open anything. The adapter asks for all
  layers of the configuration before the thread, and gives up with `sandbox_unsafe` if one of the user's or the project's has that
  name. It also compares the profile that the thread says it runs under.
- **A saved thread names its profile, and a bare `codex resume ID` fails without one of that name**, as `codex exec resume ID` does:
  "Could not load saved permission profile". So before the end the adapter hands the thread back (`on_close`): it gives it `:read-only`
  and `on-request`, which every Codex has.
  - **It interrupts a turn that runs, and waits for its end**, since a turn saves its own profile. It also waits for a thread that
    is still opening: `thread/resume` and `thread/fork` save the profile already.
  - **A thread that isn't asked for yet stays unopened**, as when a fork still asks for its parent. A fork would be left
    behind in the user's sessions.
  - **It waits for the answer**: a Codex that ends before it answers saves nothing.
  - **It gives up after 10 seconds without the turn's end, or 2 without the answer**, and reports that. With the 5 that a CLI gets to
    exit, that has to stay within the 30 that the daemon waits for a shim (`CLOSE_LIMIT`).
- **A thread that wasn't handed back**, since Codex hung or was killed, still names our profile. A person goes on with it by
  `codex resume --sandbox workspace-write -a on-request ID`, or `codex exec resume -c 'default_permissions=":workspace"' ID`,
  and from then on without the flags. Without `-a` it keeps the `never` of a `Deny` launch.
- **An `allow` rule in the user's `rules/` runs a command outside of the sandbox, unless the profile denies reading something.**
  Every policy denies the ledger, so there is no launch without that. It is also why none runs under Codex's own `:read-only`.
- **`thread/start` writes into the user's configuration that they trust a directory that it may write in**, and loads that
  project's settings at once. A project that they haven't trusted is `untrusted` for the launch.
- **Codex keeps `.git` closed in every root**, so a git directory that is to be written is a root of its own.
- **Codex filters hosts only with `--enable network_proxy`**, and a command that asks for another host is ended whole.
- **`features.network_proxy` of every configuration is joined with our list of hosts.** Its two switches for sockets and for this
  machine's services are overridden. `managed_config.toml` is above our flags, and a host or a socket can't be taken back, so
  the adapter reads what is in force and gives up with `sandbox_unsafe` if that has more than ours. A name in that table that
  `HARMLESS` in `codex/sandbox.rs` doesn't have counts as more. Without a network the table opens nothing.
- **An administrator's requirements open their hosts and sockets even where the policy has no network.** No layer of
  `config/read` shows them, so the adapter asks for them too (`configRequirements/read`). `requirements.toml` was tried;
  those of the cloud and of macOS should come the same way, and nobody has seen that.
- **A `network_rule` in a rules file opens its host**, and only the files say so: the user's, `/etc/codex`'s and a trusted
  project's. Where hosts are filtered, the report says `Partial` for `/etc/codex` and `Reopened` for the others. Without a network it opens nothing, unless the requirements
  turn the filter on: then the launch is given up.
- **On Linux Codex follows a link in a writable root's path, at each command**, and then everything can be written that the link leads to. So an
  agent that may write in a directory above another agent's root can put a link there, and gains whatever it gets that agent to
  write: any file of the person's. A host mustn't grant a Codex agent a root of which a directory above, or the root itself, can
  be renamed by another agent. In a sandbox on Linux what is itself a root can't be renamed, so it helps to name the path in the
  other agent's policy too: `.git/objects`, `.git/refs` and `.git/logs` for one that may write in the main checkout's `.git` while
  others work in its worktrees. What is protected or denied can't be renamed either. Within one policy the report looks for a
  directory that can (`replaceable_above`). Claude, and Codex on macOS,
  refuse to write through such a link.
- **Codex takes up neither the network's settings nor rules while it runs.** Nobody looked at a remote exec server, or at what further
  tools a user's features add.
- **With an open network Codex leaves local sockets open too.**
- Under `Confirm` Codex's hooks are off, since one of the user's can approve, and so are the user's MCP servers, of which one may
  be set to approve its own tools.
- On Windows Codex gets its own `:read-only`: a profile with paths would change the permissions of the directories themselves, for good.

### Protected files that aren't there

On Linux a missing path can only be protected by something that lies in its place, so the CLIs put an empty file there while a
command runs, and remove it after. That removal also ends the protection of any other sandbox that uses the
place. As tried with Codex 0.180.0 and Claude 2.1.358:

- **Two CLIs of one vendor know of each other**, through a registry in `/tmp` (`codex-bwrap-synthetic-mount-targets-<uid>`,
  `cc-daemon-<uid>/sandbox-mounts`). Whichever ends first, the other stays protected, also with another account or start directory.
- **A Claude and a Codex don't.** Once the one that made the places ends its command, the other can write `.claude`, `.git`,
  `.mcp.json` and all the rest, whichever of the two came first. `live_sandbox_holds_beside_another_vendors_cli` shows it.
- **A CLI that is killed during a command leaves its places**, and its next run doesn't clear them. Git takes them for work, and
  stops at an empty `.git/commondir`.

So `start_cli` lays stand-ins of its own before the CLI runs (`MountPoints`), and a CLI that finds something there leaves it alone:
empty directories, which git doesn't see, an empty `config.worktree`, a `commondir` that says `.`, an empty file for a `.toml`, since
Mars fails over a directory (`mars.local.toml`), and one for `refs` or `objects`. A CLI that starts there
meanwhile reads its own project file, so that one is a file which sets nothing (`project_files`): over a directory
OpenCode answers every request for the project with a 500 (`EISDIR`), and Claude complains of one, and of `{}` too.

- **The ledger says what is laid and which CLIs need it**, by PID and birth: `stand-ins.json` in `Sandbox::ledger`, which `for_cli`
  closes to every CLI, for reading too. Every build has to read it, so a field that comes later needs a default. Whatever lay beside the agents' work they could change, lock or
  lead elsewhere. A launch whose ledger can't be written is refused.
- **A path is in the ledger before anything is laid there, and until that is gone.** The end of an attempt settles its own paths, and a
  launch those in the directories that it needs: the CLIs that are dead are struck off, and what nobody needs is removed. So
  a program that is killed leaves only what its cleanup or the next launch there puts right, and takes nothing from a CLI
  that lives.
- **One lock is for all launches**, so a disk that doesn't answer holds the others up while a launch or an end works on it.
- **A path that leads through a link by then is forgotten**: what was laid is no longer there.
- **The CLIs' own litter is in the ledger too**, if it was missing at the launch, and goes the same way.
- **A stand-in that has something in it by then is somebody's**, and stays. So does whatever has a mode that neither Meridian nor a CLI gives.
- **Git sees the project files**, so a block at the top of the `info/exclude` that all worktrees share names them. While it is
  there, git doesn't show a new `.mcp.json` of the person's either, in any of them. A tracked file gets neither.
- **What a killed Claude left stays, and git sees it, while another Claude runs in that directory**, since that one may use it.
- **No link is followed**, since this runs outside of every sandbox and an agent can make one at any time: `openat2` opens each
  directory without any, and the rest goes by its descriptor. Where one is in the way, nothing is laid, and `RunningCli::warning`
  says so.
- **Two Meridian homes have two ledgers.** With agents of both in one checkout, the stand-ins go with the CLIs
  of the one that laid them, also while the other's still run.

Claude leaves some empty directories in `.git` and `.claude/.cc-writes/` in any case. A new version may leave a name that `LEFT`
in `claude/sandbox.rs` or `HELD` in `codex/sandbox.rs` doesn't have: `live_sandbox_leaves_nothing` finds it.

### The others

- **Antigravity** has a sandbox with these holes. On Linux its shell creates protected files that aren't there, and reaches
  sockets in `/tmp`. On macOS its file tools take `.CLAUDE` for another directory than `.claude`. It can't commit in a linked
  worktree while the main checkout is closed, and has no network whatever the policy says. Under `Confirm` it asks nobody: it
  denies what its strict mode doesn't allow.
- **OpenCode** asks first under `Confirm`, unless the user's configuration has an `experimental.tool.auto` policy. The adapter
  looks for one before it opens a session. One that is added later lifts it within a second.
- **Pi** has only the extension that the launch names, and nothing checks that it asks before every tool.
- **An ACP agent** asks only for what its own configuration says.
