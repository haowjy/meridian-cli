# What each CLI does that its adapter has to respect

Found by running them. None of it shows in the code as a mistake when it is broken. What holds for all is in the
crate's `AGENTS.md`.

## Where each keeps its conversations

`Harness::store` gives this. It is what a person sets, not a directory inside it with the transcripts, which a CLI may rename.
OpenCode's is from its source and wasn't tried with the program.

| CLI | Store | Without the variable |
|---|---|---|
| Claude | `$CLAUDE_CONFIG_DIR` | `~/.claude` |
| Codex | `$CODEX_HOME` | `~/.codex` |
| Pi | `$PI_CODING_AGENT_SESSION_DIR`, else `sessions` in `$PI_CODING_AGENT_DIR` | `~/.pi/agent/sessions` |
| OpenCode | its database, a file: `$OPENCODE_DB`, where a relative path is to `opencode` in `$XDG_DATA_HOME`, else `opencode.db` there | `~/.local/share/opencode/opencode.db` |
| `agy` | it has no variable | `~/.gemini` |
| an ACP agent | nothing tells | |

In there, by the conversation's ID (`transcript.rs` of each CLI):

| CLI | Conversation |
|---|---|
| Claude | `projects/<directory>/<id>.jsonl`; a subagent's is `<id>/subagents/agent-*.jsonl` beside it and isn't found by ID |
| Codex | `sessions/<year>/<month>/<day>/rollout-<time>-<id>.jsonl`, or in `archived_sessions/` |
| Pi | `<directory>/<time>_<id>.jsonl` |
| OpenCode | the rows of `session_message` and `session_part`, as OpenCode 2 writes them. What only version 1's tables have isn't read |
| `agy` | `<program>/brain/<id>/.system_generated/logs/transcript_full.jsonl` |

- **OpenCode writes to its database meanwhile** (in WAL mode, where a reader holds up nobody): it is opened read-only, in one short transaction.
- **A line may be cut, or hold half of a character** where a CLI cut a text (Claude does). Such a line is mended and not dropped.
- **The name of a file says whose it is, and the file says it too**, but for `agy`'s: Claude in `sessionId` of every line, Codex in its first line, Pi in its header. Pi's ID is all that follows the first `_`, and a person may choose one with a `_` in it.
- **Pi's file is a tree**: the conversation is the branch that ends at the last entry, and what another branch says isn't shown. An entry that can't be used (no ID, no `parentId`, or a
  `leaf`, which another Pi storage writes) never becomes that end: the one before it stays, and the reader marks the conversation incomplete (`Summary::incomplete`).
- **Claude and Codex once had a message's text elsewhere** (`message` or `text` of a Claude line, `payload.text` of a Codex one), as Python Meridian still reads it. Those legacy fields are absent in current transcripts, so the Rust readers don't check them.

Not seen from outside: Pi's `sessionDir` setting and `--session-dir`, and a wrapper program that sets one of the variables itself.

## Tool calls in the feed

Both ends use the harness's call ID. Only a child of the followed conversation contributes child calls;
its tools don't split the parent's text. Input or result may be absent if the CLI doesn't provide it,
and a CLI killed during a call may never send the end.

Child call tracking ends at Claude's idle boundary, at a Codex child turn or thread end, and at an
OpenCode child execution boundary. After a gap, OpenCode keeps in-flight child calls only for sessions
still reported active; it cannot recover missed child tool events from the parent's transcript.

| CLI | Input and output | Native transcript compared to the stream |
| --- | --- | --- |
| Claude | `tool_use.input` and matching `tool_result.content`; the child stream identifies its parent tool call. | The long shell result was already a persisted-output notice in JSONL and stream, not the complete shell output. The native sidecar holds the rest. |
| Codex | Tool item fields: e.g. `command`, `changes`, `arguments`, and `aggregatedOutput` with `exitCode` for a command. Child tool items follow a known child thread. | The rollout's `item_completed` held the same full command output as `item/completed`. |
| Antigravity | `tool_info.parameters` and `tool_info.output` or `tool_info.error`, paired by step index. An invocation can identify a child with `subagent_info`, but its own calls aren't in the parent stream. An edit may give only the file path, with no result. | The long command came as a preview pointing to a separate native file. The parent stream does not have the complete tool record. |
| OpenCode | The name comes from `session.tool.input.started`, the finished input from `session.tool.called`, and the result from `session.tool.success` or `session.tool.failed`. On a missed stream, the main transcript's tool part gives the same call ID, input and result. A known child has its own events, but the catch-up transcript only covers the main session. | The native database's tool part matched the stream's `content`, including OpenCode's own long shell preview. |
| Pi | RPC `args` and `result`, paired by `toolCallId`. Pi has no built-in subagent tool with a child stream. | RPC had additional structured output that was not in the session JSONL. |

Meridian previews Codex command output and OpenCode success content only, up to 16 KiB of UTF-8 text
or compact JSON. This leaves ordinary command outputs in the feed while avoiding a second copy of long
outputs already recoverable in the native transcript. The preview marks the original byte count. Other
payloads are kept as received; the CLI itself may already have shortened them.

## Claude

- **A message that starts an execution goes to Claude as `priority: "later"`**, or one Claude starts by itself
  in between would take it.
- **Claude calls the model before it writes a message down**, so neither `started` nor an event of a reply that was
  running already proves that Claude has saved the message. The first event of a reply that began later does, and so
  does `result`, which comes alone after a failed call. With an API that answers within 0.1 s the model is faster than
  the write, which is what `CLAUDE_CODE_EAGER_FLUSH` prevents, though not for a message that joins.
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
- **What Claude refuses by itself comes as `system/permission_denied`**, with a `message` whose first sentence is the reason and
  the rest advice to the model (2.1.358). Our own denial of a `can_use_tool` raises none, so nothing is reported twice.
- **`AskUserQuestion` comes as `can_use_tool` too**, and `updatedInput.answers` takes any words for each question. Allowed
  without them, the model is told that the person didn't answer.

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
  `headless_args` in `tui/codex.rs` keeps the settings for a headless run and leaves out what is for the screen.
- **A Codex TUI's conversations are read from its requests and their answers** (`TuiLink` in `tui/codex.rs`). A side
  conversation (`ephemeral`) and a subagent's (`parentThreadId`) aren't the person's and are left out; one
  whose request ID begins with `tui-dynamic-` is held but not shown. `thread/unsubscribe` ends nothing: an
  execution goes on in a conversation the TUI has left.
- **What the person's own arguments say of the sandbox and of approvals, Meridian takes out of the TUI's** and names in each request that
  opens a conversation (`read_passed` in `tui/codex.rs`). A TUI with `--remote` refuses them when it resumes (0.180.0: "Permission overrides
  are not supported when resuming a remote task"), also as `-c`, and the server's arguments don't change a conversation that was saved. `--profile` the
  TUI drops without a word with `--remote`, and `codex app-server` takes none, so a chat refuses that one.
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
- **`codex app-server` picks its own port and says so on stderr** (`tui_server_port`). One that Meridian
  picked could be taken before Codex binds it.
- **Codex doesn't notice a message sent twice**, even with the same `clientId`. So one that it may have is never sent
  again: the turn that would take it says whether it did.
- **Codex's request to allow a file change names only its item.** The paths and the diff came before in that item
  (`item/started`), and the adapter puts them into the request's detail as `changes`.
- **Codex's answers to most approvals have no room for words**, so the reason of a denial goes as a `turn/steer` just before
  it. The turn waits for the answer, so the model reads both together.

## Pi

- **Pi gets every message as `prompt` with `streamingBehavior: "steer"`**, idle or busy. After its `steer` and
  `follow_up` commands, an idle Pi keeps the message and runs nothing.
- **Pi writes a message down between its `message_start` and `message_end`.** Killed at the first, Pi loses the message.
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
- **Pi has no permissions of its own**, so it runs every tool unasked. It gets `--no-extensions`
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
  an execution that ends on a tool the model never answered, was denied. That ends the execution, so its agent can't go on.
  What a deny rule of the settings refuses is in no such list, and the agent goes on: only the text of the tool's error, `permission
  check failed`, tells it (1.6.7).

- **`agy --sandbox` does not hold with `--dangerously-skip-permissions`**: passing both lets commands write outside the workspace and reach the network. So `--sandbox` counts as a permission argument in `tui/agy.rs`.
- **`agy` forks only as `agy acp`** (`session/fork`), which saves the fork without a message or a model call. A plain
  `agy --conversation` then resumes it. Nothing of the conversation is cached.
- **`agy acp` runs without our `--settings` while it makes a fork**: it takes none. As traced on Linux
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
  A TUI that opens a spawn's conversation has its instructions from its own launch, and those of the spawn's last launch from there. They are
  the same text twice, unless the agent's profile has changed since.
- **All rules together have about 60,000 bytes, and each file 24,000.** What is over the first is only named in the prompt, and the
  person's rules went before ours. So ours take at most 28,000: the beginning, and the end, where the host says where the agent
  works. The lines between are in `whole.md` beside them, and the prompt says so.
- **The directory counts as a workspace**: the prompt lists it, and `agy` may write there without asking. It also runs
  the hooks of such a directory.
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
- **Only the last `--settings` counts, and an allow list in it takes the place of the person's.** So what the person passed, or else saved, goes into
  ours (`agy::policy_settings`, and for a chat the rule `mcp(meridian-next-chat_meridian/*)`). Their `deny` rules stay. A `settings.json` that isn't JSON, as with a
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
  9 `/compact`, 1 an error), field 3 the last step. An `agy` that is killed leaves none. Idle, it closes the database 20 to 40 s after a turn (seen on macOS and
  Windows), and `<ID>.db-wal` and `-shm` go away. Whoever reads after that makes both again, and can't take them away
  with a connection that only reads, unless it opens the database as `immutable=1`.
- **What the person queues during a turn is in the TUI alone** until that ends. After an Esc it is back in the box, after an error it is sent.
- **Its terminal sandbox has a `/proc` of its own processes only.** Its shells get an address and a token of `agy`'s server in any case.
- **`agy server` and `--server` run conversations in a process that all windows of a home share**, and that finds the person's sign-in in
  the system's keyring, whatever `HOME` is. Never start one in a test without a dead proxy and a dead session bus.

## What holds an agent to its policy

An agent's `Policy` becomes arguments, settings and a hook in `<cli>/policy.rs`. Seen on Linux with Claude 2.1.358, Codex 0.180.0,
`agy` 1.6.7 and OpenCode 2.6.7.

**Denied commands are refused by a hook of ours.** A hook of the person's may rewrite a command (`rtk git stash list` for `git stash list`), and a
CLI's own rules see only what comes out of it. In Claude and Codex all hooks get the command as the model wrote it. `agy` runs them in the order
of their names, each with what the last one made of it, so ours begins with a control character. A refusal counts in every mode. Claude and `agy` get the rules
of their own too, for a command that another hook turns into a denied one, and for when hooks are off. Codex has none for one launch.

**No CLI refuses by itself when the hook fails.** So the command of the hook ends in what refuses (`refusing_command`, `guarded`), for a program that
is gone or crashes. A hook that takes too long is worse: each CLI then lets the call run. So the hook has its own, much shorter deadline
(`DECIDES_WITHIN_SECS`), and the CLI's limit is an hour.

- **Claude**: exit code 2 refuses, any other failure lets the call run. Our hook is in the one `--settings` that counts, beside the
  person's hooks, which stay. `--disallowedTools` holds with `--dangerously-skip-permissions` too.
  Unless `[harness.claude] allow_native_subagents` is true, it also denies Claude's own Explore, Plan and general-purpose agents.
- **Where the CLI's own arguments say what it may do unasked, `Policy::approval` is none**, and ours name no mode, no sandbox and no permissions
  (`adapter::own_permissions`). Each of those would take the place of what the person gave. For Codex, each request that opens a conversation names
  the person's (`Policy::own_permissions`). What a profile denies holds all the same.
- **Codex leaves out a hook that it doesn't trust, without a word.** It trusts one whose hash it was given, which we compute as it does. A
  new version may do that in another way, so the launch asks `hooks/list` and doesn't start unless ours is there and runs.
  - The hook sees no tool that runs at the provider, and not `update_plan`. A setting takes those away (`SWITCHES`).
  - An agent that asks has a permission profile and not `workspace-write`, in which no agent can commit in a main checkout: Codex closes each
    `.git`. With a rule for the repository it can. Its hooks and `config` stay closed, since they name programs that git runs outside of
    the sandbox later.
  - **A conversation that is resumed or copied keeps the permissions it was saved with**, whatever the server's arguments say. So each request that
    opens one names ours (`add_to`), also those of a chat's TUI.
- **`agy --mode auto` works headless.** It runs a command in its sandbox, and a model decides on one that is to leave that. A refusal ends the
  turn, and so does each command that asks in a spawn in `confirm`, as nobody can answer there.
  - Rules for `write_file(<directory>)` open and close directories for the sandbox too. So it can commit there, with the repository's hooks and
    `config` closed. In `auto`, the agent runs `meridian` outside the sandbox once the model approves it.
  - **A `toolPermission` of `always-proceed` that the person saved goes above every mode**, so a launch in `auto` or `confirm` names its own. The
    default mode is `auto` now, so `confirm` has to be said as `agentMode: ""`. It asks about commands, and not about edits.
  - A shared server runs hooks in its own environment, without our marker. So a spawn and a chat both have `--no-server`.
  - Our hook is in the directory with its instructions, which counts as a workspace: its sandbox would let the agent change the hook. A deny rule
    for `write_file(<directory>)` closes it, for the shell too. `agy` runs it beside the person's hooks, and only it can refuse
    `run_workflow` and `invoke_subagent`: `permissions.deny` doesn't know them.
- **OpenCode** has ordered rules (`permissions`, each with an action, a resource and an effect), and the last that matches counts. Ours are Mars's
  `tools.opencode_permission`, which the daemon puts into `Policy::opencode_rules` under OpenCode 2's names: Mars 0.57 still says `bash` and `task`, and the
  session API takes those with 204 and then holds nobody to them. Both spawns and chats put them in the session, where they
  come after all others — including any `agents.<name>.permissions` in `opencode.json` — and hold for subagents too. The session keeps them and a
  fork takes them along, so each opening compares them and puts ours there (`opencode::set_rules`).
  - **They are the conversation's, whichever chat shows it**: one chat has those of several agents (`Telling::policy`), and what it puts
    there stays after it, for a bare OpenCode too. A subagent takes those that its parent had when it began, and keeps them.
  - Its rules see a command only after the person's plugins: `git stash *` didn't match once their plugin had made it `rtk git stash list`. A rule
    covering the whole shell (`*`) still matches; for specific command patterns, `leaves_open` says so.
  - Ours come after the person's own, so what they deny and a profile allows is allowed, and what it asks before is asked. OpenCode's own agent files do
    the same. `leaves_open` says so.
  - A profile that denies all it doesn't name (`*`) would take Meridian's tool from a chat as well, so `set_rules` lets that through right behind that rule.

**A profile's `ask` stays a question where the CLI can be held to it in an open agent** (`Harness::asks`), and is a denial anywhere else, which the start says.

- **Claude**: `permissions.ask` holds with `--dangerously-skip-permissions`, and so does a hook that answers `ask`. The hook decides on commands, as only
  it sees them before a hook of the person's has changed them (`rtk git stash list` ran unasked with the rule alone). The rules are for tools, and for commands as above.
- **OpenCode**: `ask` holds with nothing else closed, except that OpenCode checks a project's saved "Always allow" approvals after all rules, the
  session's included (only `deny` is checked before them). So an approval saved earlier in that project silences a profile's `ask` for later agents
  there too; `leaves_open` says so whenever there are `ask` rules.
- **Codex**: not for one launch. A `prompt` rule is read only from files in `~/.codex/rules`, a project's or the system's, and is refused where the
  approval policy is `never`; a hook can't answer `ask`. This is from its source, 0.180.0.
- **`agy`**: `permissions.ask` counts for nothing with `--dangerously-skip-permissions`, and neither does a hook's `ask` or `force_ask`. In `auto` a rule asks, but it only knows
  how a line begins: `date && touch x` ran unasked past `command(touch)`. Headless, nobody can be asked. Our hook denies all of these.
- **Pi** has no rules.

## An agent that works elsewhere than its CLI starts

Seen on Linux with real CLIs and a scripted model, each started in a main checkout for an agent that works in a linked
worktree of it (Claude 2.1.358, Codex 0.180.0, `agy` 1.6.5, OpenCode 2.6.7, Pi 1.12.0).

- **A relative path means the start directory**, in a command and in a file tool, with every CLI. Only `agy`'s file tool
  refuses one. Each command begins there again, whatever the one before did with `cd`. With `cd <worktree> && …` and full
  paths, files and commits land in the worktree, also after a resume and in a fork.
- **`Policy::folders` carries the worktree (and confirmed `[workspace]` folders) in every approval mode**, for both spawns and chats. In `auto` and `confirm`, the folders save a question and are no fence in any of the three CLIs (a reviewer or person can still approve writes outside them).
  - **Claude** gets `Policy::folders` in `permissions.additionalDirectories` in every mode (`claude/policy.rs`). In `auto` and `confirm`, Claude otherwise asks before each edit outside its start directory; in `open` (`--dangerously-skip-permissions`), Claude's own `sandbox.enabled` still mounts directories outside the start directory read-only for shell commands unless they are in `additionalDirectories`. The setting loads nothing of the worktree's: no `CLAUDE.md`, rules, skills, agents, hooks or servers. Never use `--add-dir` for this: it brings in the rules, hooks and skills of that directory.
  - **Codex** gets `Policy::folders` in its sandbox filesystem rules in `auto` and `confirm` (where `auto_review` can still approve writes outside them); in `open`, `sandbox_mode="danger-full-access"` already lets it work anywhere.
  - **`agy`** gets `read_file`/`write_file` allow rules for `Policy::folders` in `auto` and `confirm` (`agy/policy.rs`). In `open`, `--dangerously-skip-permissions` already lets `agy` read, edit and run commands in a linked worktree even when the person's settings have `toolPermission: proceed-in-sandbox` or `enableTerminalSandbox: true`.
- **Accepted limit: a relative `deny` rule in a repository's settings is not repeated for a linked worktree.** Claude and `agy` resolve relative rules (such as `Read(/.env)` or `denyRead: ["./.env"]` in `.claude/settings.json`) against the start directory (the main checkout) only. Meridian does not parse or rewrite repository settings for a linked worktree, so a relative `deny` rule that closes a file in the main checkout does not close the matching file in a linked worktree.
- **Claude and Codex can take an agent in the place of their own prompt**, with what is appended behind it: Claude with `--agents <json>
  --agent <name>` (2.1.358), Codex with `baseInstructions` in the request that opens the thread. Claude has to be told at every start.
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
  cache in place of 45), and later ones don't. The option came with 2.1.257; an older Claude takes each launch's own and fails
  with `unknown option` if given it. Why the option isn't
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
  and taken again with the next tick, and so is one with a request that failed. Mending a look with concurrent endings is
  brittle because each event order needs its own rule.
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
  (`opencode serve --service`), and so do most other commands of the CLI. OpenCode marks a session in its database while an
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
  doesn't have our environment: a command that waited for a permission in ours ran there unasked.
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
  no TUI has used (`Link::meet`), and about the sessions above it. Nothing makes that faster than the subagent's first call, but it always was in tests with a model that answers at once.
- **An MCP server in `OPENCODE_CONFIG_CONTENT` is there for one process**, in every directory, beside those of the person's files. One of the same name
  replaces theirs. The variable may mix OpenCode's old and new forms, so ours goes under `mcp.servers` whatever else is in it. What
  the agent's shell runs gets the variable too.
- **OpenCode's rules can't say "allow, unless the person denies it"**: the last one that matches counts, an agent's own come after all others, and a `policy` can
  only forbid. So there is no rule for our tool unless a profile closes all that it doesn't name, and the shim answers `permission.asked` for it. The TUI was never
  seen to show the question. A tool that is denied isn't offered to the model at all.
- **OpenCode gives a tool call twelve hours**, and `mcp.*.timeout.execution` changes that. A server that isn't there within two seconds of the first prompt is
  left out of that turn. One that dies in a call gives the model the reason, and is started again for the next.
- **OpenCode keeps what tools a server has** for a month, in its database (`kv`, `mcp/tools/<hash>`): their names and descriptions, under a hash of the
  configuration. Ours is always the same for one build, so it is one server's worth of rows, and OpenCode does nothing by them unless it is given that server.
- **OpenCode keeps the open tabs by the server's address**, and writes two small files per address in its state directory; a server on a new port starts without earlier tabs.
- **A fork takes the instruction entry with it**, so only one that began elsewhere is given a new one. OpenCode then says in the
  conversation that its instructions were updated.
