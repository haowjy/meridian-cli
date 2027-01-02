# Harness notes

Meridian runs agents on five harnesses. Each has a shortcut that launches it as your primary
session, and each behaves a little differently once it runs:

| Harness | Launch as primary | Meridian runs it |
|---|---|---|
| Claude Code | `meridian claude` | yes, also for spawns |
| Codex CLI | `meridian codex` | yes, also for spawns |
| OpenCode | `meridian opencode` | yes, also for spawns |
| Pi | `meridian pi` | yes, also for spawns |
| Antigravity (`agy`) | `meridian agy` | headless spawns; interactive sessions held by its plugin |

Bare `meridian` launches the harness your default model routes to. Which harness a model runs
on comes from Mars, not from the model's name. To see where a model goes, or to force a harness
for one launch:

```bash
meridian mars models resolve sonnet --json    # which harness and model this alias becomes
meridian spawn -m MODEL --harness claude -p "task"   # force the harness for one spawn
```

`--dry-run` on any launch prints the command Meridian would run, with the permissions the
harness will enforce, and starts nothing. Every section below opens with it. To see which
harness programs a machine has on its `PATH`, run `meridian machine name --json` (this
machine) or `meridian machine status` (the machines you saved). `meridian doctor` does not
check harnesses.

On this page: [working rules](#working-rules-every-agent-gets), [Claude](#claude), [Codex](#codex), [OpenCode](#opencode), [Pi](#pi),
[agy](#agy-antigravity).

To customize what Claude Code, agy, or Pi shows in its footer, see
[Harness statuslines](statusline.md).

## Working rules every agent gets

When you launch an agent, its profile takes the place of the harness's own system prompt. That
keeps a storyteller from also being told it is a coding assistant, but it drops a few habits any
agent needs. Meridian adds those back in a short `# Working rules` section, for spawns and
interactive sessions, new and resumed:

- keep files and changes the agent didn't make;
- check the exact path before deleting or overwriting;
- treat a new message as an addition to the task;
- carry on after the conversation is summarized;
- run independent tool calls at the same time.

Some harnesses get a line or two of their own: Codex and Pi, which tools to edit files with, and
Codex, that its updates are hidden once it finishes; OpenCode, which messages come from OpenCode
and not from you.

To read the exact text, preview an agent on a Codex model. The rules are in
`developerInstructions`:

```bash
meridian spawn -a reviewer -m MODEL --harness codex --dry-run -p "task"
```

So a profile doesn't need to repeat them. If your agent should work differently, say so in its
profile. A launch without an agent doesn't get this section.

## Claude

```bash
meridian claude --dry-run
meridian claude --continue c123
```

Install Claude Code from [docs.anthropic.com](https://docs.anthropic.com/en/docs/claude-code),
and link `.claude` in the project (`meridian mars link .claude`): Meridian runs only the
harnesses the project links.
Claude is the harness with the most mature primary session. In a scratch project without Claude
credentials the dry run stops with `cannot find a model for harness claude ...
(native_auth_unavailable)`: Meridian only routes to Claude when it can sign in.

### Prompt caching

A harness's prompt cache expires if the session sits idle, and the next turn then pays to
reprocess the whole conversation. An agent that waits on children is the usual case. This
section is the reference for how Meridian sets Claude's cache lifetime. The per-harness table of
cache lifetimes, with what to change for each, is in [notifications.md](notifications.md); the
`spawn wait` yield that keeps a waiting agent inside its cache is also there.

Three places can set `CLAUDE_CODE_PROMPT_CACHE_TTL`. The first one that applies wins:

1. **Claude's `settings.json` `env` block.** Claude reapplies it after launch, so an entry
   `CLAUDE_CODE_PROMPT_CACHE_TTL=1h` there overrides everything below. Remove the entry to use
   Meridian's policy.
2. **Meridian, for a non-interactive Claude spawn whose agent has `mode: subagent` or that runs
   no agent profile.** Meridian sets `CLAUDE_CODE_PROMPT_CACHE_TTL=5m`. This is a
   process-environment override: it replaces the inherited value and any `--env` or `[env]`
   value. It applies to resumes (`meridian spawn --continue`) too. A spawn resumed from a
   `mode: primary` agent follows that profile's current `mode`, read again at each launch.
3. **The session itself.** A spawn of a `mode: primary` agent gets no variable from Meridian. Its
   TTL is the launching environment plus any `--env` or `[env]` value, or, when none is set,
   Claude's default: one hour within subscription usage, five minutes otherwise. Interactive
   primaries keep their own environment and Claude cache settings.

Why five minutes for subagent-mode spawns: Claude treats `claude -p` as a main conversation,
which on a subscription would otherwise write the more expensive one-hour cache. A subagent-mode
agent that waits longer than five minutes rebuilds its cache; keep its waits short (see the wait
yield in [notifications.md](notifications.md)). A `mode: primary` role orchestrates for hours, so
Meridian leaves its TTL to the session.

To give a spawned primary-mode agent the one-hour cache, set it where Meridian passes
environment:

```bash
meridian spawn -a lead --env CLAUDE_CODE_PROMPT_CACHE_TTL=1h -p "..." --bg
```

```toml
# meridian.toml, or ~/.meridian/config.toml for every project
[env]
CLAUDE_CODE_PROMPT_CACHE_TTL = "1h"
```

For an interactive primary, set the cache in Claude's own settings, not Meridian's: the
`promptCacheTtl` setting, or `ENABLE_PROMPT_CACHING_1H=1` in the `env` block of
`~/.claude/settings.json`. The main-conversation TTL variable needs Claude Code 2.1.242 or later.
Meridian does not change Claude's subagent TTL (`CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL`) or turn
caching on when it is off. See
[Claude Code's cache controls](https://code.claude.com/docs/en/prompt-caching#choose-the-ttl-yourself).
(These settings were not run for this page: they take a paid Claude session to observe.)

To confirm a miss, compare the cache-read and cache-creation tokens in
`meridian spawn show ID --verbose`: a high creation count beside a low read count means the cache
was rebuilt.

The [idle state reminder](notifications.md#keepwarm-and-the-state-reminder) offers
`compact-now` only once the latest response's input reaches `compact_min_tokens`
(100,000 by default). Set it under `[harness.claude.idle]` to change when Claude offers
to compact. A conversation under
[`min_warm_tokens`](notifications.md#small-sessions-may-go-cold) (also 100,000) gets no reminder, so
to be offered compaction sooner, lower both.

### Claude keeps its own copy of the system prompt

Claude records the system prompt on a conversation's first request and reuses the record on every
later request and resume, even when a later launch passes different text, until the conversation
is compacted. That keeps a continued conversation's prompt cache warm.

It also means a continued conversation keeps the agent it started with: after you edit a profile
or a skill, `--continue` still runs the old text. To apply the edit to the same conversation, or
to hand it to another agent, fork it:

```bash
meridian spawn --fork-fresh p12 -p "Carry on with the updated profile."
meridian spawn --fork-fresh p12 -a reviewer -p "Review what you just built."
```

A fork runs on its own system prompt: its agent's body and skills, and, for an interactive
session, its own chat ID and work and task directories. Meridian passes
`--system-prompt-snapshot off` on the fork and on each later `--continue` of it, because Claude
copies the source's record into the fork and would go back to it. A fork to no agent (`-a ""`)
still runs the old agent's body when the project has a `.claude/agents` file for it, because Claude
restores the agent it saved with the conversation.

`--continue -m MODEL` does the same when the new model has its own
[instructions](reference/agent-profile.md#your-own-instructions-append_instructions), or the old
one had. What each costs in prompt cache:

| Launch | Prompt cache |
|---|---|
| `--continue` | Kept |
| `meridian spawn --fork`, same agent, nothing edited | Kept: the system prompt is the same |
| `meridian --fork` of an interactive session | Conversation re-read once: the prompt names the new chat |
| `--fork-fresh` that changes the agent, its skills or its text | Conversation re-read once |
| `--continue -m` another model | Conversation re-read once, as with any model change |
| A later `--continue` of either | Kept, unless a Meridian or Claude Code upgrade changed the prompt since |

Resumed with plain `claude --resume`, such a session goes back to its old prompt; continue it with
`meridian --continue`. A fork made before Meridian did this still has its source's agent: fork it
again. Claude Code before 2.1.257 has no such option, and doesn't need it: it uses the prompt it
is given.

### Messages from other sessions

`meridian message <primary chat or spawn ID> "text"` to a Claude primary goes through Claude
Code's own cross-session peer lane, so Claude decides whether the message is delivered.
Meridian can report only that the message was posted. Address a primary by chat ID or spawn
ID; both survive `--continue`. A message to a spawned `claude -p` session uses Meridian's own
control socket and no Claude gate. See [messaging.md](messaging.md).

Claude's `crossSessionInbound` setting, in `~/.claude/settings.json` or under `/config`
("Messages from your other sessions"), picks the policy for messages that arrive from other
sessions:

| Value | Behavior |
|---|---|
| `accept` | Deliver straight to the session's queue. |
| `hold` | Park messages for review. |
| `refuse` | Turn peer messages away; a reply that needs a route fails. |

With the setting absent, Claude checks that the sender's permission mode is no looser than the
receiver's. A message that does not state the sender's mode is held for approval when the
receiving session bypasses prompts. That includes `permissions.defaultMode: "auto"`. Meridian
never states a mode, because an agent could then use `meridian message` to steer a bypassed
session past review. The hold shows as "Held peer message ... not delivered to Claude (1 held)",
and ends when you approve it or it expires. A headless host has no approval surface, so it
expires.

To stop the prompt, set `"crossSessionInbound": "accept"` in `~/.claude/settings.json`. It
applies to every peer message that session receives, not only Meridian's, so a session that
bypasses prompts then acts on another session's message without review. `"refuse"` is the
opposite: no peer message arrives, including `meridian message`. A repository or managed
settings file can tighten the value but cannot loosen it.

### Bundled mods

Interactive Claude primaries load Meridian's Claude Code mods, which ship inside the package,
with `--plugin-dir`. Spawned (`claude -p`) sessions load only the first.

- **meridian-session-boundary**, always: records the native session and its messaging socket at
  SessionStart.
- **meridian-idle**, interactive primaries: the idle push and the cache warning. Meridian's
  core schedules the notices; the mod sends the state reminder and keepwarm prompts. See
  [notifications.md](notifications.md).
- **meridian-first-turn**, interactive primaries: submits the starting prompt as the first user
  turn, so it is not on the `claude` command line, where `ps` shows it. The launch keeps the
  prompt as a positional argument when the mod will not run: it was not found, the passthrough
  args hold `--bare` or `--safe-mode`, `CLAUDE_CODE_SIMPLE` or `CLAUDE_CODE_SAFE_MODE` is set,
  or Claude is older than 2.1.314.
- **meridian-spawn-watch**, interactive primaries, on by default: when the lead goes idle it
  collects results from finished background children, submits them as a new turn, and
  acknowledges them once that turn starts. Turn it off with
  `harness.claude.spawn_watch.enabled = false`
  ([reference/configuration.md](reference/configuration.md)).

## Codex

```bash
meridian codex --dry-run
meridian codex --continue c123
```

Install Codex from [github.com/openai/codex](https://github.com/openai/codex) and link `.codex`
in the project (`meridian mars link .codex`); an unlinked harness is refused with
`disabled_target`. In a scratch project without Codex, the dry run stops with `cannot find a model for harness codex ...
(cli harness codex is not on PATH)`.

`meridian codex` is a managed primary, not a black-box TUI. Meridian:

1. starts Codex's `app-server`,
2. connects an observer to it,
3. creates or resumes the Codex thread with the agent's instructions delivered through Codex's
   hidden instruction channels, so they stay out of the visible prompt,
4. attaches the real Codex TUI to that server (`codex resume <thread-id> --remote <ws-url>`).

A Codex spawn uses `app-server` too, without the TUI: Meridian starts the thread, then sends
your task as its first turn. `meridian spawn --dry-run` prints that command and those requests
([Preview with `--dry-run`](spawning.md#preview-with---dry-run)).

You get a real Codex thread ID, session tracking, idle detection, and `meridian message` into
the running TUI. The reasons for each step are in the Codex notes beside the harness code
(`.context/codex-managed-primary.md` in the source tree).

**Startup is slower than plain `codex`.** A fresh launch creates the thread and runs one small
bootstrap turn before the TUI appears, because Codex cannot attach a TUI to a thread until one
turn has completed. Meridian prints each phase (`Starting Codex app-server...`, `Connecting
managed observer...`, `Creating fresh Codex thread...`, `Materializing rollout...`, `Attaching
Codex TUI...`). A resume skips the bootstrap. Meridian does not change your Codex model or
reasoning defaults for it.

**Finding the chat ID.** The session's first line names it: `Meridian started (agent: reviewer,
chat: c123)`. Give that ID to another agent so it can `meridian message c123 "..."`. To keep it in
view as the conversation scrolls, add `thread-name` to Codex's status line in
`~/.codex/config.toml`; it shows that line until you rename the thread:

```toml
[tui]
status_line = ["model-with-reasoning", "current-dir", "thread-name", "context-remaining"]
```

A session you fork keeps the first line of the one it came from. Run `!echo $MERIDIAN_CHAT_ID` in
the fork for its own ID, or ask the agent: it is told the new one.

### Changing the agent or model of a Codex session

To hand a Codex conversation to another agent, fork it:

```bash
meridian spawn --fork-fresh p12 -a reviewer -p "Review what you just built."
```

The fork runs with `reviewer`'s profile, skills and guidance. Codex keeps the skills and guidance a
session started with, so Meridian adds one message with the new ones that tells the model the
earlier ones no longer apply. The conversation itself stays. The same happens whenever those
instructions change, for example on `--continue -m MODEL` when the model has its own
[instructions](reference/agent-profile.md#your-own-instructions-append_instructions), or on the
first continue after an upgrade that changed them. A continue that changes none of them adds
nothing. Add `--dry-run` to see whether a launch would send the message, and its text.

The old skills stay in the conversation, marked as replaced, until Codex compacts it. If they would
get in the way, start clean with `--from p12` instead of a fork.

If Codex refuses the message, the run goes on with the skills and guidance it had before, and its
report says so: `meridian spawn wait` and `spawn show` print the warning, and an interactive session
prints it when it closes. The next `--continue` sends the message again.

**A managed attach that fails stops the launch.** `meridian codex` does not open plain
Codex instead, because the hidden instructions and session tracking are the point of the
command. Find the failing phase (app-server start, observer connection, bootstrap turn, TUI
attach):

```bash
meridian spawn show ID
meridian session log ID
```

and read the spawn's `stderr.log` (see [troubleshooting.md](troubleshooting.md#where-a-spawns-files-live)).

**Terminal.** The Codex and OpenCode TUIs attach directly to your terminal; Meridian puts no PTY
between them. `Ctrl+Z` stops the launcher and the TUI together, and `fg` in the same shell
resumes both. A TUI killed with `kill -9` cannot restore the terminal, so the screen may keep
stale content, a hidden cursor or mouse mode. Run `reset` after the shell returns. Normal exit
needs nothing.

**Workspace roots.** Roots from `[workspace.*]` go to the managed `app-server` as
`sandbox_workspace_write.writable_roots`, resolved to absolute paths. The attach command does
not repeat them: Codex rejects `--add-dir` on `resume --remote` because it would override the
session's permissions. A root that does not exist on disk is skipped and reported as a
`workspace_missing_root` or `workspace_local_missing_root` finding
([troubleshooting.md](troubleshooting.md#workspace-findings)).

**Approvals.** Meridian surfaces Codex's approval and user-input requests; it never answers
them for a primary. The TUI shows the prompt and you answer there, including for a turn that
`meridian message` injected. A spawned Codex agent has no one to ask, so its requests are
refused at once and recorded.

**Messages and moving threads.** A message to a Codex primary starts a turn if the session is
idle, and joins the running turn otherwise. The route serves only the thread Meridian started.
After you move the TUI to another thread (`/new`, `/fork`, `/resume`), messages are refused, so
no injected turn runs where you cannot see it. The refusal lasts until relaunch;
`--continue` and idle detection stay on the first thread.

**Cancelling.** `meridian spawn cancel ID --force` on a managed primary ends the launcher
first, pauses briefly so Codex can shut down cleanly, then terminates the app-server and TUI and
their child processes. While a session is live, passive cleanup leaves its app-server alone.

## OpenCode

```bash
meridian opencode --dry-run
meridian opencode --continue c123
```

Install OpenCode from [opencode.ai](https://opencode.ai) and link `.opencode` in the project
(`meridian mars link .opencode`). Without it on `PATH`, the dry run
stops with `cannot find a model for harness opencode ... (cli harness opencode is not on PATH)`.

**Versions.** OpenCode 2.x is the supported target. `harness.opencode.version = "auto"` (the
default) probes `opencode --version`. A 1.x install still works as a frozen fallback: no new
features, and idle notices are push-only. Pin a version with `harness.opencode.version = "v1"`
or `"v2"`, or the `MERIDIAN_HARNESS_OPENCODE_VERSION` variable
([reference/configuration.md](reference/configuration.md)).

Like Codex, a managed OpenCode primary attaches its TUI directly to your terminal (see
Codex's terminal notes above, including `reset`). To start it on a task, pass the first prompt:

```bash
meridian opencode -a reviewer -p "Review the last commit"
meridian opencode -a reviewer --prompt-file task.md
```

Meridian sends the prompt to the session before the TUI opens, so it runs as your agent on your
model, and the TUI opens on the answer as it streams. What you type next stays on that agent
until you switch in the TUI.

**If OpenCode's server or TUI can't start, the launch stops.** As with Codex, Meridian does not
open plain OpenCode instead: that session would run without your agent's instructions and
permission rules. The error gives the reason, what to try and where the server's log is:

```text
error: The opencode launch stopped: OpenCode backend failed to start (exit=1).
Error: ...

Run `opencode` on its own to see whether it starts without Meridian.
Server log: ~/.meridian/projects/.../spawns/p123/launches/1/stderr.log
```

1. Run `opencode` in the same directory. If it fails too, fix what it reports.
2. If it works, read the server log, and preview the launch with `meridian opencode --dry-run`.
3. Launch again. If the error says the session had already started, run the
   `meridian --continue c123` it prints instead: your first prompt may already be in that session.

If the server dies after that, the TUI reports only that it could not connect. The launch then ends
with a warning that the opencode server stopped, its last output, and the `meridian --continue`
command for the session.

**A cancelled or timed-out session stays stopped.** OpenCode 2 resumes unfinished turns when its
background service starts, which running `opencode` by itself does. Meridian stops everything in
the session first, subagents included, so there is nothing to resume. It can't do that when it is
killed itself (`kill -9`, a crash, a power cut) or when OpenCode hangs. OpenCode may then continue
a native subagent, or a session you had switched to one of your own agents, without the
permission rules Meridian gave the launch. After such a kill, open the session in `opencode` and
interrupt it if it is running.

Differences from Codex:

- **Native config is untouched.** Meridian passes the model, prompt, permissions and workspace
  grants through the launch config. It rejects invalid inherited OpenCode JSON instead of
  silently dropping it.
- **A continue keeps your native choice.** A message injected later runs with the last committed
  agent, model and variant, not the launch model. On 2.x a message carries text only, so the
  server uses the session's last model. On 1.x, an agent you switched to in the TUI after the last
  committed turn is not followed.
- **Moving sessions.** The message route refuses once the TUI leaves the first session. Creating
  a new session (`ctrl+x n`) or switching (`ctrl+x l`) sends no event of its own, so a message
  sent before you type anything there still goes to the first session and reports delivered.

`--dry-run` lists the serve, inspection, bootstrap and attach stages and uses cached model
resolution without probing OpenCode, so it cannot say which default model a normal launch would
find. The launch validates availability.

## Pi

```bash
meridian pi --dry-run
meridian pi --continue c123
```

The dry run prints the full command: `pi --system-prompt <prompt file> --session-dir
<dir> --session-id <uuid>` followed by one `-e <path>` per extension, then the `Permissions:`
block. Without an agent, the first flag is `--append-system-prompt`
([why](#your-agent-replaces-pis-prompt)). It needs `pi` on `PATH`, or `MERIDIAN_PI_BINARY` set to it, and `.pi` linked in the project
(`meridian mars link .pi`); without the link it stops with `explicit_harness_excluded`. It does not probe the
version; a real launch does.

**Versions.** Meridian does not bundle Pi. It runs `pi --version` and `--help` before a launch,
and requires a stable Pi from 1.1.0 up to, not including, 2.0. An older, prerelease,
unrecognized or newer-major version fails before any model work. The version range is the
managed extensions' peer contract. Spawned runs rely on Pi 1.1's lifecycle events and need that
runtime.

| Role | Runs as |
|---|---|
| Primary | the native Pi TUI; Pi's own extension, skill and context discovery stays on |
| Spawn | `pi --mode rpc`; native skills, context files and prompt templates stay on; ambient extensions are off unless `harness.pi.load_all_pi_extensions = true` |

### Extensions

Meridian loads its own extensions into Pi with `-e`. The compiled JavaScript ships inside the
Meridian package, so a launch builds nothing.

- **managed-bash**, when `harness.pi.background_tasks.enabled` is true (default): `bash` and
  `bash_manage` tools, the `/ps` commands and background task records. Set
  `harness.pi.disable_managed_bash = true` to turn it off (the older spelling of
  `background_tasks.enabled = false`).
- **meridian-spawn-watch**, when `harness.pi.spawn_watch.enabled` is true (default): the
  `/spawn` commands to see children and wait, and delivery of finished children's results at a
  tool boundary or when the lead is idle. It never starts a turn on a resumed or reloaded lead
  before you act. After you stop a turn with Esc, or a turn ends in an error, results wait too:
  they arrive once a turn you prompt for ends normally. To read one sooner, use `/spawn`.
- **session-boundary**, always, no toggle: records Pi's own lifecycle so Meridian can verify
  which session exited. Only a clean `quit` counts; a session switch or reload does not.
- **user-append-prompt**, launches without an agent, no toggle: adds your own
  `APPEND_SYSTEM.md` to the system prompt ([below](#your-own-system-prompt-files)).
- **tool-rules**, launches with an agent, no toggle: keeps the rules your own extensions' tools
  add to the prompt ([below](#your-agent-replaces-pis-prompt)).
- **meridian-idle**, interactive primaries only: feeds idle notices and the cache warning
  ([notifications.md](notifications.md)).
- **meridian-message**, interactive primaries only: serves the primary's control socket from
  inside Pi, so `meridian message` reaches it. A message shows in a box labelled
  `[meridian-message]`, like a finished child's report, so you can tell it from what you typed. An
  idle Pi starts a turn for it; what you type meanwhile joins that turn. During a turn the
  message appears after the current tool calls or reply. If it arrives during a retry wait, the
  retry goes first. If the run fails or you press Esc first, the message stays in the chat and
  starts nothing: the agent reads it with your next prompt. A message that arrives just after
  you press Enter waits up to 30 seconds for your turn to start and joins it. Pi returns
  nothing for a message, so the sender sees `posted`, not
  `acknowledged`. During a manual `/compact`, or while `/tree` summarizes a branch, the extension
  refuses the message (kind `refused`: nothing was sent, so send it again once Pi is done). If the
  socket cannot be set up, Pi shows a "Meridian messaging is off" notice.

A primary does not stop when a child notification arrives. A spawn finishes when its parent is
idle, its descendants are done, and every result it owes has been delivered.

### Your agent replaces Pi's prompt

Pi's own system prompt tells the model it is a coding assistant. When you launch an agent, its
profile takes that prompt's place, so a storyteller or a reviewer isn't also told to be one:

```bash
meridian pi -a reviewer        # the profile replaces Pi's prompt
meridian pi                    # no agent: Pi's prompt, then Meridian's instructions
```

The second line has no agent only when neither `primary.agent` nor a package of the project
[names a default one](agents.md#make-an-agent-the-default-for-meridian).
Spawns, resumed sessions and forks follow the same rule.

- **Pi still adds** your `APPEND_SYSTEM.md`, the project's `AGENTS.md`, its skill list, MCP
  servers, the working directory and, in newer versions, the model's name. Every tool keeps its
  description, and the rules an extension's tool adds to the prompt (`promptGuidelines`) stay.
- **Pi leaves out** its one-line tool list, the rules for its built-in tools, general advice such
  as "Be concise in your responses", and where its own documentation is. Meridian's
  [working rules](#working-rules-every-agent-gets) still tell the agent to use `read`, `edit` and
  `write` for files. Put anything else your agent needs of that in its profile.

A session an agent started before Meridian replaced the prompt changes on its next resume or
fork. Where the model accepts a new system message partway through, as current Claude, GPT and
Kimi models do on their own APIs, Pi sends the agent's prompt as an update and the cache holds,
but Pi's old prompt stays at the top of that conversation. On other models Pi rewrites the top,
and the first turn reads the whole conversation uncached. Start a new session for a clean prompt.

### Your own system prompt files

To give every Pi session the same extra instructions, put them in Pi's `APPEND_SYSTEM.md`.
Meridian launches, primaries and spawns alike, use it as plain `pi` does:

```bash
echo "Answer in British English." >> ~/.pi/agent/APPEND_SYSTEM.md   # every project
echo "Never edit generated/." >> .pi/APPEND_SYSTEM.md               # this project only
```

A project file replaces your user file rather than adding to it, and Pi reads it only in a
project you trust. A spawn cannot ask you, so trust the project first: run `pi` there and use
`/trust`. With an agent, the text follows Meridian's instructions and the profile. Without one it
comes right after Pi's own prompt, and Meridian's instructions follow it. An edit applies to the
next launch, or after `/reload`.

`SYSTEM.md` replaces Pi's own prompt, and is found the same way. It applies to launches without
an agent. An agent's profile replaces it too, as it does `model_instructions_file` on Codex. Put
instructions every agent should follow in `APPEND_SYSTEM.md` instead.

### Long background commands in a spawn

A `bash` command a Pi spawn leaves running in the background sends the agent one ping after 55
minutes, so it looks at the job instead of waiting on a hung one. New output, or a `bash_manage`
call on the task, restarts the clock. For a job you expect to run quietly for hours, set a
longer interval at launch:

```bash
meridian spawn -a coder -m MODEL --prompt-file train.md --task-ping-interval 3h
```

`MODEL` is one that routes to Pi. `--no-task-ping-reset-on-activity` pings after the interval even
while the job logs, for a command that can print forever without finishing.
`pi_task_ping_interval_seconds` under `[timeouts]` sets the interval for every spawn.

### Where Pi keeps sessions

Agent and auth state are in `~/.pi/agent`, or `PI_CODING_AGENT_DIR`. Sessions go where Pi keeps
them, for primaries and spawns alike: `PI_CODING_AGENT_SESSION_DIR` when set, otherwise
`<agent dir>/sessions/--<cwd>--/`, so plain `pi -r` lists them. Pi's own `sessionDir` setting is
not followed, because Meridian passes the store with `--session-dir`. A resume uses the store the
chat recorded.

### Cache

Interactive Pi primaries default `PI_CACHE_RETENTION=long` when you have not set it; an inherited
or configured value always wins, and `short` returns Pi's own default. Spawned RPC sessions are
untouched. The idle extension reads the effective value and Pi's provider to schedule the cache
warning for `anthropic` and `openai` (OpenAI is scheduled against 30 minutes, which is about how
long its `24h` retention lasts). Other providers get the push notice only.

### Models

Mars owns aliases and routing. To compare what Meridian offers for Pi with what Pi lists:

```bash
meridian mars models list --harness pi --all --live
pi --list-models
```

A listed model has not proved it can run; only a launch does.

## agy (Antigravity)

```bash
meridian mars link agy                  # once per project: adds the .agy target
meridian mars sync                      # installs the plugin and Meridian's skills into .agy
meridian agy -a reviewer                # starts agy in your terminal
```

Meridian creates the session row, starts `agy` in your terminal and waits for it to
exit. The project's agy plugin binds agy's first conversation to that row, and the
Meridian MCP server serves its messages and idle notices; no Meridian runner sits
between you and `agy`. A conversation you start with `/clear`, or with plain `agy`,
gets its own row. The launch requires a terminal on stdin and stdout (`--dry-run`
works anywhere). `meridian mars link agy` needs a project Mars root. In a fresh
project, `meridian init --link agy` initializes the project and links the target (separate
several with commas: `--link claude,codex,agy`).

A dry run prints `agy`, the working directory and the `_MERIDIAN_AGY_*` environment the command
sets, then a permission report distinguishing native, partial and unsupported fields.

```bash
meridian agy -m neon --effort low -a coder -p "fix the failing test"
meridian agy --continue c12     # starts the resume; keeps the chat's model, agent and approval
meridian agy --dry-run          # preview argv, cwd, env and permissions
```

After you send a prompt and exit, copy the printed `meridian --continue <chat>`
command to return to the conversation. There is no Meridian resume command if
the plugin never registered a chat or if it registered more than one in the same run.
On `--machine`, agy runs inside the bridged terminal and the printed command names
the machine to resume on.

What Meridian maps for you:

- **Model and effort** are one choice. Mars folds `--effort` into the model slug (`gemini-3.8-flash`
  plus `high` is `gemini-3.8-flash-high`). A continue always passes `--model`; `agy` resumes on
  your default model otherwise.
- **Directories and work items.** The command starts in the project. `--work`, `--from`,
  `--task-dir` and `-p` attach to the session row and its `work`/`task` links the same as
  for other harnesses. Workspace and context roots, `--task-dir`,
  `--work`'s directory and this project's Meridian runtime root (for ambient work directories)
  become `--add-dir`, except roots that would load another plugin, skills or agents. A pointer
  to an absent plugin does not exclude a worktree. Skipped roots stay reachable by absolute path
  but may not be writable under `--sandbox`.
- **Approval.** No `--approval` adds no flag. `--approval auto` adds `--mode auto`;
  `--approval never` and `--yolo` add `--dangerously-skip-permissions`. `--approval confirm` is
  refused: `agy` has no mode that asks before every edit.
- **The agent's `deny` and `ask` rules** that `agy` can enforce are merged into one inline
  `--settings` value. `meridian agy --dry-run` lists what each rule became and what `agy` does
  not catch (commands run through a wrapper, rules with globs or `..`). They apply only to the
  launch Meridian prepares, not to an `agy` you run by hand.
- **Sandbox.** `--sandbox workspace-write` or `--sandbox read-only` passes `--sandbox`.
  It confines shell commands, but the project and `/tmp` stay writable. `agy`'s file tools, and
  commands `agy` lets the model run with `BypassSandbox`, run outside it, so deny the tools you
  don't want used.
  `agy`'s terminal sandbox also blocks all shell network. An agent that sets one of those two
  sandboxes and asks for network (`network: allow`, or `network: allowlist` with a host left
  after `network-deny`) with unset `approval` therefore runs without the sandbox: Meridian omits
  `--sandbox` and adds `toolPermission: "always-proceed"` to `--settings`, which also skips
  approval prompts (`deny` rules still apply). `--sandbox danger-full-access` with unset
  `approval` does the same. To keep the sandbox and the prompts, pass your own `toolPermission`
  in `--settings` after `--`, or `--approval auto`. `approval: never` always turns the sandbox
  off, even when the agent also sets `network: deny`.
- **Refused:** `--fork`, `--fork-fresh`, `-f`, `--skills`, `--goal`,
  `--approval confirm`, `--network*`, `--autocompact*`, `--timeout`. Arguments after `--` go to
  `agy`. These refusals apply to interactive launches, not runner-owned spawns.
  A chat open in another `agy` is refused: close that one first.

### Headless spawns

```bash
meridian spawn -m neon -p "reply OK"
meridian spawn -a reviewer -p "review this change"
meridian spawn --continue c12 -p "continue the review"
```

Mars routes to agy when it serves the requested model. The default order is Claude,
Codex, Pi, OpenCode, then agy. No `.agy/` target or plugin is required when the project
sets no `targets`. An explicit target list must permit agy. To exclude it from spawns,
set `spawn.deny_headless_harnesses = ["agy"]`.

A runner owns each spawn and starts `agy -p ''` with stream-json input and output.
Messages sent mid-turn are queued as later turns; the runner waits for their results.
Background Meridian children hold the spawn open and wake it with their reports.
`spawn done`, `spawn rearm`, cancellation and timeouts use the shared runner lifecycle.
The plugin does not register a primary row, run an idle watcher, or send notices for these spawns.
`spawn show` reports the native conversation ID, final response and this launch's usage;
`session log` reads agy's native transcript. A continue keeps the conversation and model.

What a spawn's `approval` does depends on its `sandbox` and `network`, because agy's terminal
sandbox blocks all shell network and `--mode auto` forces that sandbox on:

| Agent asks for | Meridian passes | Result |
|---|---|---|
| `approval: never` | `--dangerously-skip-permissions` | No sandbox, no prompts |
| `approval: default` or `auto`, with `danger-full-access`, or with `workspace-write`/`read-only` plus network (`allow`, or an `allowlist` with a host left after `network-deny`) | `toolPermission: "always-proceed"` in `--settings` | No sandbox, no prompts. An allowlist is not enforced: every host is reachable |
| `approval: default` with `workspace-write`/`read-only` and no network | `--sandbox`, and `toolPermission: "proceed-in-sandbox"` in `--settings` | Commands run in the sandbox without prompts |
| `approval: auto` otherwise | `--mode auto`, and `--sandbox` when the agent sets one | agy decides each action, sandbox on |

`deny` rules hold in every row, also when a hook of yours
[rewrites commands](reference/agent-profile.md#denied-commands-and-your-own-hooks), and scoped `ask` rules become denies so the model can report the
refusal. A `toolPermission` in a `--settings` you pass replaces Meridian's; one in your
`settings.json` does not. `meridian spawn --dry-run` lists each part of the policy agy won't
enforce as `unsupported`. If agy auto-denies an approval-required action and returns no response,
the spawn fails with an explanation instead of reporting an empty success.

Otherwise, agy 1.5.21 sandboxes shell commands by default, even without `--sandbox`; project and `/tmp` writes remain possible, but Meridian
writes under `~/.meridian` fail read-only. Meridian registers the MCP tool and adds
`mcp(meridian/meridian)` to
`~/.gemini/antigravity-cli/settings.json` before starting agy, including for
background spawns. For example:

```bash
meridian spawn -m neon -p 'Use mcp_meridian_meridian to run spawn list.'
```

The tool uses the spawn's own Meridian identity even in an unsynced checkout.
It takes arguments such as `{"args":["spawn","list"]}`.
Whole-tool denies need the native agent's tools list; the permission report checks that
file and warns when it is stale. Platform command grants and built-in-agent denies are
not enforced on agy.

A completed spawn's conversation can be resumed natively without Meridian. To move its
row to an interactive primary, use `meridian agy --continue <spawn id>` explicitly.
Using its chat ID refuses the ownership change. Opening it with plain `agy --conversation`
leaves the spawn row unchanged and the interactive conversation untracked.

### The profile without `--agent`

Fresh interactive launches and spawns use a custom agent (`--agent`) by default. Run
`meridian mars sync` to write its file under `.agy/agents/`. A spawn without that file
composes the profile into its first stdin message instead, without `--agent` or a plugin.
With `custom_agent = false`, spawns use this first-message delivery too.

Sync also puts the full text of the profile's loaded skills in that file. agy keeps the file as
its instructions when it compacts a long conversation, so the agent keeps its profile and those
skills. A spawn's first message carries only the skills the file doesn't hold as they are now:

- skills you add with `--skills`;
- skills from your `~/.mars` or from Meridian itself, which Mars keeps out of a project's agent
  files;
- a skill you edited since the last sync, or your own copy of a project skill. The message tells
  the agent to follow this version instead of the one in the file.

Run `meridian mars sync` after you edit a skill to move its text back into the file. agy reads the
file only when a conversation starts, so a continued spawn gets its skills in the message again if
the file has changed since then.

When agy compacts, it keeps the start of a long first message and cuts the rest: on agy 1.6.4,
about 49,000 characters stay. Meridian puts the report instructions near the top so a spawn still
reports properly afterwards. Text further down, such as a large `-f` file or a long `--skills`
skill, can be lost, so give a long-running spawn a path to read instead.

If custom-agent billing changes, set `[harness.agy] custom_agent = false`, run
`meridian mars sync`, and launch fresh. The sync removes agent files Mars wrote; the command
then runs agy's default agent, and the plugin hook delivers the profile body and its loaded
skills in a system message headed `# Agent Profile: <profile>`. A resume keeps the block; after
compaction the hook injects it again. Conversations that started as custom agents keep that
mode when continued.

With the setting off, a profile's whole-tool denies (`edit: deny` on a reviewer) are not
enforced because the default agent has all of agy's tools. Scoped `deny` and `ask` rules still
apply through `--settings`. Set `custom_agent = true`, sync, and launch fresh to use custom
agents again.

### What an interactive session can do

Meridian adds the server `meridian` to agy's user-wide
`~/.gemini/config/mcp_config.json` before launching agy. The project's registration hook
also adds it if you start plain `agy`. Since agy reads the file at startup, restart
agy to pick up an entry the hook added. Meridian keeps existing server entries and
warns if the `meridian` command or args differ from what it expects, or if it cannot
read the config. The hook logs these warnings to `agy/hook-errors.log` under
Meridian's state directory.

Once registered, the server starts in every agy session on the machine, and the
tool is listed from the first turn. A plain agy session without the project hooks
can see it, but it cannot run Meridian commands. The next Meridian launch of agy
restores the entry after `agy mcp remove meridian`; to stop it for good, follow the
[uninstall steps](uninstalling.md).

The model calls `mcp_meridian_meridian` with the arguments after `meridian` in
`args` (for example, `{"args":["work","show"]}`). It allows `spawn`, `message`,
`inbox`, the granted work lifecycle commands, `notify`, help and read-only commands.
Config writes, root launches and other ungranted actions are refused.
These commands go through the tool on the first attempt, not through a shell or
`BypassSandbox`. Meridian allows `mcp(meridian/meridian)` in `~/.gemini/antigravity-cli/settings.json` so calls do not prompt once agy has loaded that file. On the first hook call the session also
gets the same spawn and prompting guidance other harnesses get at launch, worded for the tool, plus
any [`append_instructions`](reference/agent-profile.md#your-own-instructions-append_instructions)
resolved for the launch;
its own chat and spawn IDs arrive one message later, so the first prompt lacks them.

A model's shell command recognizes the registered conversation when it receives the
conversation ID and can read Meridian's state. For example, `meridian work show` shows the
session's attached item. The default terminal sandbox can hide that state, so use
`mcp_meridian_meridian` there: `["work", "show"]` shows the item without changing shell permissions.
Antigravity's typed `!` shell does not pass a conversation ID, so it does not pick up the
session's attached item. If that shell can read Meridian's state, pass the item name to
`meridian work show`.

- **A row in `meridian spawn list --primary`.** The first prompt registers the conversation;
  it owns the children it spawns.
- **Messages.** `meridian message <spawn or chat> "..."` prints `queued`: `agy` cannot take a
  push, so the message reaches the model at its next model call. The plugin confirms it by finding
  it in `agy`'s transcript and queues it again if it is missing, up to three sends.
- **Waking for messages and child results.** An idle session wakes when a message or a child
  result is ready while its watcher runs. At the end of the first turn the plugin asks the
  model to start the watcher, a background task run with system Perl. It keeps running
  and wakes the session through agy's own `agentapi send-message`, so a wake costs only the
  model calls that handle it. agy's terminal sandbox blocks that command, so a session with
  the sandbox on (agy's default; `approval: never` turns it off) wakes when the watcher exits,
  and the model is asked to start it again in the same turn.
  The plugin never asks in `agy -p`. If you or the model decline twice, it asks less often.

  For example, to have an interactive agy session send a task to a configured `coder`, ask
  it to run `["spawn","-a","coder","--bg","-p","Review the latest commit for regressions."]` through
  the tool and end its turn. Let it start the watcher if asked. The session can answer other
  prompts while the coder works. When the coder finishes, the next turn gets the result and
  instructions to acknowledge it. Reports are included up to a shared 64 KiB delivery
  budget. Use `spawn show` if you need the rest of a truncated report. The session
  does not need to block on `spawn wait`. A result already collected by `spawn wait`
  is not delivered again.
- **The watcher and Meridian tool grants.** The watcher runs in `agy`'s terminal
  sandbox, which hides `~/.meridian`, and MCP tools require approval unless allowed. So
  `meridian agy`, `meridian spawn` and the plugin (when a conversation registers) add
  `read_file(<home>/.meridian/agy/watch)` and `mcp(meridian/meridian)` to `permissions.allow` in
  `~/.gemini/antigravity-cli/settings.json`. That folder holds only the watcher script, lock files
  and empty timestamp files: message text, senders and secrets stay outside the sandbox. Every other key in the file is kept, a file
  Meridian cannot parse is left alone, and the rules are added again if `agy`'s `/config` removes
  them. `agy` reads the file only at start, so restart an `agy` that began before the rules existed.
- **Reading.** `meridian session log`, `session search` and `spawn --from <chat>` work on an
  `agy` chat as on any other. Google does not document the transcript format; entries Meridian
  does not recognize are skipped and the log says it is incomplete. Native `agy` subagents are
  not sessions and do not appear in `spawn list`.

When upgrading Meridian, check the [upgrade notes](upgrading.md) for releases that
need a project sync or an agy restart.

### Limits

- A message to a session whose watcher is not running waits until you type. Child results
  stay available through `spawn wait` if you cannot run the watcher.
- On agy 1.5.19 and later, other non-daemon tasks or subagents can still wake an idle
  session after 30 minutes. A model turn from that wake restarts the cache-warning clock.
- After you stop a turn with Esc, a message or a finished spawn still wakes the session, and the
  screen shows a `[Meridian] The user pressed Esc…` line. It tells the model to leave the work you
  stopped alone until you ask for it again; a draft in your input box stays there. With agy's
  terminal sandbox on (its default), nothing can wake the session after Esc: the message waits and
  arrives with the next prompt you type. The idle push and cache warning still go out, but the
  state reminder and keepwarm pings are skipped until another turn has run.
- `agy` often offers the tool only from a conversation's second prompt.
- `spawn cancel` on an interactive `agy` primary is refused ("this session runs in agy; end it there"), and
  `--fork` refuses an `agy` chat. `meridian --continue <chat>` starts the resume.
- A message `agy` never showed its model is not delivered. The sender is told late: the notice
  goes out when the next `agy` server or primary session starts, in any project.
- A conversation with no registered row gets an error from the tool, not a command run. Close
  the other `agy` process holding it, or send another prompt.

Antigravity's terms permit headless CLI use and calling it as a tool or subagent from
another harness. Meridian uses only agy's supported CLI; it does not read its credentials.

### Idle notices and keepwarm

When agy's cache warning fires, the state reminder asks the model to update its work item,
if it has one, and can offer `compact-now`. To turn off the reminder and its `compact-now` choice, set
`state_reminder = false` under `[harness.agy.idle]`.

Whether you start with `meridian agy` or plain `agy` with the Meridian plugin, the reminder
offers `compact-now` only if the latest response's input reaches `compact_min_tokens`
(200,000 by default for `agy`; 100,000 globally). To offer it sooner, lower `compact_min_tokens` under
`[harness.agy.idle]`, and `min_warm_tokens` too if you go below 100,000: a conversation under
[that size](notifications.md#small-sessions-may-go-cold) gets no reminder or ping. Start agy in a herdr terminal or tmux pane and leave it in the foreground
there so Meridian can verify the terminal. If the model chooses `compact-now`, Meridian types
`/compact` while the cache is warm. Meridian leaves tmux copy mode, clears the input box,
types `/compact`, checks for exactly `/compact` and its active slash suggestion before sending
Enter, and waits up to three minutes for confirmation. This works with a custom statusline.
A draft left in the input box is deleted, not saved: send or copy it before you step away.
If Meridian skips compaction after typing, `/compact` can remain in the box. Leave the terminal
alone while compaction is running. Outside herdr or tmux, the reminder still asks for the update but does not offer
to compact.

When idle prompts end (after `compact-now`, `stop-waiting`, the last ping, a cold deadline,
or auto-compaction), Meridian stops sending prompts silently without an extra wake turn. The
daemon watcher stays running so messages from other sessions and finished spawns can still
wake the session.

An `agy` session gets the idle push notice and cache warning like other harnesses
([notifications.md](notifications.md)). Google publishes no cache window and it varies by model,
so Meridian reads the latest model from the conversation's transcript at each turn end and
estimates 30 minutes (`1800` s) for Gemini models and 5 minutes (`300` s) for Claude and any
other or unknown model. A mid-session model switch takes effect on the next turn.

`agy` defaults `warn_minutes` to `5` instead of the global `10`, so Gemini sessions get the cache
warning, state reminder and keepwarm out of the box (25 minutes into a 30-minute Gemini window;
a 5-minute window gets the push only unless you lower `warn_minutes`). Setting `[idle] warn_minutes`
globally overrides it; set `[harness.agy.idle] warn_minutes` to override just `agy`, or set
`ttl_seconds` if your model's cache lasts longer:

```toml
[harness.agy.idle]
enabled = true              # false turns off the push and the warning
warn_minutes = 5            # default for agy (5, not 10); below the cache's lifetime or there is no warning
state_reminder = true       # at the warning, ask the model to update its work item and offer compaction
compact_min_tokens = 200000 # default for agy (200,000, not 100,000)
min_warm_tokens = 100000    # below this size: no reminder or pings, and messages need no --wake
keepwarm = false            # true: keep the cache warm with Meridian messages after the warning
keepwarm_pings = 3          # at most this many per stretch (the reminder takes the first)
```

With `keepwarm = true`, Meridian sends up to `keepwarm_pings` prompts at and after the
warning, one lead apart. A ping only goes out when the session can be woken. Typing `/compact`
counts as a return and ends the old stretch. Automatic compaction stops remaining keepwarm
pings on agy just like on Claude. Unlike Claude's ping, agy's ping runs an ordinary turn that can use tools. A ping
still queued when the cache goes cold is dropped. See the
`[harness.<harness>.idle]` keys in [the configuration reference](reference/configuration.md).

State is under `~/.meridian/agy/`; only its `watch/` folder is visible to `agy`'s sandbox.
Uninstall steps, including removing the settings rule, are in [Uninstalling Meridian](uninstalling.md).
