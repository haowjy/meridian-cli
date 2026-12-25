# meridian-harness

Everything specific to one harness, behind one boundary (`src/lib.rs`). Design:
`rust-rewrite/design/harness-adapters.md` in the docs repo (`work/`); the intent states
come from `specs/intent.qnt` at the repo root.

## The boundary

- **Describe** (`claude::describe`, `acp::describe`, `codex::describe`): what the harness can do, as data.
- **Plan a launch** (`claude::plan_launch`, `acp::plan_launch`, `codex::plan_launch`): a pure function from a
  launch request to a `Recipe`. The environment is a launch-only projection, not journaled. In the
  step-1 lockdown the Claude adapter chooses the native flags and supplies empty MCP and
  lockdown settings files; the daemon applies all recipe files and environment
  changes. No prompt or settings content goes on argv (`replace_system_prompt_file` emits
  `--system-prompt-file`, keeping Claude's default prompt snapshot for cache stability and
  compatibility with Claude < 2.1.267; `system_prompt_file` emits `--append-system-prompt-file`).
  `acp::plan_launch` never emits
  `--dangerously-skip-permissions` and never edits user global settings. `codex::plan_launch`
  invokes `codex app-server --stdio`, with the `LOCKDOWN_CONFIG` overrides when requested.
- **The machine** (`StdioMachine::step`): `(state, input) -> (state, outputs)`, no I/O, no
  clock. Inputs are the holder's log records, the daemon's intents and `Restarted`.
  Outputs are harness events, holder actions and intent state changes. An intent only
  ever produces a holder action; its state moves only when its line shows up in the log.
  `TurnEnded` supplies the final text when available. A truncated stdout record
  leaves the remaining turn evidence unreliable, so it ends pending turns with an
  explicit truncation error.

## Intent IDs map to Claude's IDs by identity

A turn's intent ID is sent as the user message's `uuid`, and an interrupt's as its
`control_request` `request_id`. Claude echoes them in `command_lifecycle` (`queued` is the
acknowledgement) and in the `control_response`, so replaying the log reconnects every
line to its intent with nothing stored. Claude 2.1.345 accepts any string as the `uuid`;
the daemon should still mint UUIDs in case a later Claude checks.

An answer is named by its ask (`IntentRef::Answer(ask_id)`): Claude's `control_response`
must carry the ask's `request_id`, and an ask takes one answer (Claude ignores a second,
and gives no reply to any answer). It counts as accepted when the `tool_result` for the
ask's `tool_use_id` arrives.

## Restart

A new daemon builds a fresh `Machine`, feeds it every record of the log from the start,
then `Restarted { pending }` with the intents it journaled and has not seen settle. Feed
`Restarted` only after the holder's writer handoff has completed: until then a frame the
old daemon handed over may still be logged, and calling it not sent would be wrong.
Replay produces the same events as the live run; the daemon drops the ones it already
journaled.

Claude never repeats a `can_use_tool` and `initialize` does not list open asks, so the
log is the only place an ask survives a restart. An ask is open while its `can_use_tool`
has no later `control_cancel_request` for its `request_id` and no `tool_result` for its
`tool_use_id`; `Machine::open_asks` is that set. Claude waits on an ask forever: expiring
one is Meridian's decision (a deny keeps the turn going, an interrupt ends it).

## Never stored

The `initialize` control response holds the account's email and organisation. The machine
never sends `initialize` (asks arrive without it), and it reads only `request_id` from any
control response, so neither reaches an event. The holder's log still has them if some
writer sent `initialize`.

## Cost

`result.total_cost_usd` is cumulative over the native session and carries across
`--resume`, so a run's cost is the sum of each result's `model_usage_since_last_result`
costs instead. `result.usage` is per turn.

## Known gaps

- A `control_request` from Claude other than `can_use_tool` (hook callbacks, SDK MCP
  messages) is counted as unknown and never answered; Claude only sends those after an
  `initialize` that registers them.
- When `--include-partial-messages` is enabled, `stream_event` deltas emit `stream`
  events immediately and the subsequent `assistant` line for that message deduplicates
  already-streamed text/reasoning blocks (while still emitting `tool.start` and usage).
  Without `--include-partial-messages`, `stream` events come one per content block from
  `assistant`.
- Stream and tool events from subagents (lines with `parent_tool_use_id`) are skipped;
  their tool results still close asks.

Recovery reports an unwritten answer as not sent to its daemon intent, **without
reserving the ask ID**. A fresh caller intent can answer that same open ask.
Once an answer appears in the holder log, its ask ID cannot be used again.
If the answer was logged after the ask closed, it is unknown on replay as well
as live; the complete input proves it was not lost before send.

## ACP v1 (`src/acp/`)

One strict generic ACP v1 stdio driver (`acp::Machine`, `acp::plan_launch`,
`acp::describe`) capability-probed from `initialize` and `session/new` responses,
with no per-agent forks:

- **Handshake & system prompt:** lazily boots on the first `Intent::SendTurn` (`initialize` with explicit
  `clientCapabilities: {"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false}` ->
  `initialized` -> `session/load` when `resume_session_id` is set and
  `agentCapabilities.loadSession` is true, falling back automatically to `session/new`
  on error -> optional `session/set_config_option` for advertised `model`/`thought_level`
  or `effort`, waiting for all config RPC responses before dispatching `session/prompt`).
  Both attach `AcpSessionConfig::session_meta` as `_meta` when `Some` (non-null,
  e.g. `agy`'s `_meta.antigravity.systemPrompt.append`). When `initial_system_prompt` is
  set, `Machine` prepends `{prompt}\n\n<!-- meridian:instructions-end -->\n\n{text}` to
  the first turn the process runs, on a new or a loaded session.
  Subsequent turns dispatch `session/prompt` directly; `session/new` errors drop back to
  `Initialized` so the next turn retries `session/new` without re-initializing.
- **Model discovery (`acp::wire::parse_session_created_result`):** extracts `models` and
  `model_names` from `session/new` (and `session/load`) results, preferring
  `configOptions` entries with `category == "model"` or `id == "model"` over expanded
  `models.availableModels`. `acp::Machine` emits `HarnessEvent::ModelsDiscovered` when
  non-empty so callers can refresh their advertised model list from live sessions.
- **Strict permission policy:** answers `session/request_permission` synchronously,
  preserving the exact JSON-RPC `id` (string or integer). Allows only MCP calls matching
  `AcpSessionConfig::allowed_mcp_servers` (`call_mcp_tool` targeting `<s>` or
  `<s>_<8 lowercase hex>`, or `mcp__<s>__*`); denies every native tool and every other
  MCP server. It picks `allow_once` / `reject_once` over the `*_always` kinds, which can
  persist a rule in the agent's own settings. Unrecognized server-to-client requests receive JSON-RPC `-32601`, and
  malformed permission requests receive `cancelled`.
- **Cancel & stream:** `Intent::Interrupt` settles a queued turn immediately during
  handshake (never sending `session/prompt`) or sends `session/cancel` once ready;
  `stopReason: "cancelled"` maps to `TurnOutcome::Interrupted`. `agent_message_chunk`
  and `agent_thought_chunk` map to `StreamKind::Text` and `StreamKind::Reasoning`.
  Updates outside an in-flight `session/prompt` are dropped: `session/load` replays the
  whole earlier conversation as updates, and none of it belongs to the new turn.
- **OpenCode (`opencode acp`):** rides the generic `acp::Machine` directly with zero
  custom driver code (launch `opencode acp`, never `--standalone`, inline `mcpServers`
  on `session/new`). `meridian-flow` isolates OpenCode via `OPENCODE_CONFIG_DIR` (empty
  `{"mcp":{}}`), project-config disable flags, and `OPENCODE_CONFIG_CONTENT` denying
  built-in file/shell/web/subagent actions while keeping `execute` open for Flow MCP.
  Because `execute` still exposes OpenCode's internal `tools.opencode.*` / `tools.automation.*`
  / `tools.generate_*`, Flow still advertises `opencode` with `verifiedIsolation: false`.

## Codex app-server (`src/codex/`)

Dedicated NDJSON JSON-RPC driver (`codex::Machine`, `codex::plan_launch`, `codex::describe`)
for `codex app-server --stdio`:

- **Framing:** inbound Codex messages omit `"jsonrpc": "2.0"`, so the parser classifies
  responses, notifications, and server-to-client requests by the presence of `id`, `method`,
  `result`, and `error`. Server request IDs start at `0` and are preserved verbatim.
- **Handshake & system prompt:** lazily boots on the first `Intent::SendTurn` (`initialize` -> `initialized`
  -> `config/read` under lockdown -> `thread/resume` when `resume_thread_id` is set, falling back automatically to
  `thread/start` on error -> `turn/start`). Both `thread/start` and `thread/resume` include
  `baseInstructions` when `CodexSessionConfig::base_instructions` is non-empty. Notifications
  outside an active turn are dropped so `thread/resume` history replay never leaks into a new turn.
- **Lockdown** leaves a conversation the MCP servers its caller gives it and nothing else. It is
  off unless the caller sets `lockdown` on both `CodexLaunchRequest` and `CodexSessionConfig`;
  without it a thread runs with the user's own Codex settings. Each half closes what the other
  can't:
  - *Launch* (`LOCKDOWN_CONFIG`): turns off the built-in tools, web search, apps, plugins, hooks,
    memories and the skills list, and pins `approvals_reviewer="user"`. A user's `auto_review`
    otherwise approves a write outside the workspace without the client hearing of it.
  - *Thread* (`thread/start` and `thread/resume`): repeats sandbox, policy and reviewer, since a
    resumed thread keeps the values it was saved with, and sets `enabled: false` on every other MCP
    server that `config/read` lists. A failed `config/read` fails the turn.
  - *Turn*: `environments: []`. Codex then has nowhere to run a command or apply a patch, which
    also covers `allow` rules in the user's `rules/`: those run without asking, and no setting
    turns them off. `apply_patch` stays in the tool list and always fails.
- **MCP servers go in the thread's `config.mcp_servers`, never in `-c` flags.** A table there
  replaces every `-c mcp_servers.*` flag, so mixing the two drops the caller's server. Codex still
  merges it with `config.toml`: a user's own server of the same name with a `url` makes
  `thread/start` fail ("url is not supported for stdio").
- **Approvals:** `mcpServer/elicitation/request` accepts only servers in `mcp_servers`;
  `*/requestApproval` always gets `{"decision":"decline"}`; any other server request gets
  JSON-RPC `-32601`.
- **Known leak: the global `AGENTS.md`.** Codex 0.180 always sends `$CODEX_HOME/AGENTS.md` (or
  `AGENTS.override.md`) to the model and has no setting to leave it out
  ([openai/codex#63339](https://github.com/openai/codex/issues/63339),
  [#55157](https://github.com/openai/codex/issues/55157)). The caller's
  system prompt can ask the model to ignore it, which mostly stops it steering replies but not the
  text being sent. `developer_instructions` can't: a resumed thread doesn't take new ones. Don't close it with a substitute `CODEX_HOME`: Codex saves that
  path in its index, so the user's own Codex can't resume the conversation once the folder is
  gone. Keeping the index separate avoids that, but ties the user's sign-in to Codex's private
  file layout and needs symlinks, which Windows restricts. `isolatedDynamicTools: true` should drop the
  file too, but its schema allows it only on ephemeral threads, which can't be resumed.
- **Thread filter:** one app-server connection reports every thread it loaded, including
  subagent threads the model starts with `collaboration.spawn_agent`. Notifications whose
  `threadId` is not this session's thread are dropped, and `turn/completed` must name the
  active turn, so a subagent's turn never ends or bills the parent's.
- **Interrupt & usage:** `Intent::Interrupt` settles a queued turn immediately during
  handshake (never sending `turn/start`) or sends `turn/interrupt` `{threadId, turnId}` once
  active. Per-turn token usage is derived from the `thread/tokenUsage/updated` total delta
  since turn start.
