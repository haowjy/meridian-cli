# meridian-flow

Local CLI runner daemon and stdio MCP proxy for Meridian Flow. Connects outbound over
WSS to Flow, keeps per-chat `cwd` workspaces under `<home>/workspaces/<cwdKey>/` clean
(writing the `agy` isolation plugin there only for `HarnessKind::Agy`), stores
only the per-session runtime files each harness actually reads under
`<home>/sessions/<threadId>/` (with zero disk I/O for `local`), and drives local harnesses
through `meridian-hold` and `meridian-harness` (`driver.rs`, `session.rs`, integration tests
in `tests/session.rs`) or in-process HTTP for `local`.

## Module Layout & Holder Artifact Lifecycle

- `driver.rs` owns harness launch planning (`HarnessKind`, `HolderProcessSpawner`),
  `opencode_isolation_env` / `OPENCODE_ENV_REMOVE`, `HarnessMachine`,
  and `meridian-hold` lifecycle/cleanup.
- `session.rs` owns `SessionManager` state transitions, Stop unwind queuing, warm-idle
  eviction, and `HarnessEvent` -> `RunnerRuntimeEvent` mapping; its behavioral test suite
  lives in `tests/session.rs`.
- `HolderProcessSpawner` cleans up per-run holder artifacts (`runs/<uuid>.log`,
  `runs/<uuid>.holder.stderr`, and Unix `run/hold/<hash>.sock`) when a holder's tail task
  exits, or when `spawn_and_admit` fails, once
  `meridian_hold_client::lock_status` is `Free` or `Missing`. `sweep_orphaned_holders`
  remains at daemon startup for crash recovery.
- A session's log stream (`LogSender`) ends in one of three ways, and each settles the turn:
  the CLI's exit record; an `Err` when the holder never started, whose message becomes
  `RunEnded.error` with code `launch_failed`; or a plain close when the holder was killed
  (its log lock is free with no exit record). Don't fake `Stderr`/`Exit` records for a failed
  launch: the harness machines ignore stderr, so the cause would be lost.

## Per-Session System Prompt Delivery & Workspace Layout

`prepare_workspace` validates `cwdKey` and `threadId` up front before any disk I/O and
never writes `CLAUDE.md`, `AGENTS.md`, or skill trees into `<home>/workspaces/<cwdKey>/`.
It writes only what the selected harness reads (`Local`: zero disk I/O; `Claude`: `cwd` +
`system-prompt.md` + `mcp-config.json`; `OpenCode`: `cwd` + `system-prompt.md`; `Codex`:
`cwd` only; `Agy`: `cwd` + `agy` plugin; `Acp`: `cwd` only), and `SessionManager`
delivers `agentPrompt` through each harness's native per-session hook.

A CLI process serves a turn only when its `LaunchKey` (harness, `agentPrompt`, model, effort)
matches what the turn needs; otherwise `SessionManager::begin_turn` closes it and launches a
new one, which must then receive the current prompt on resume as well as on a new session
(`claude` is the exception; see its row).
It resumes whenever Flow sent `resumeSessionId`, because Flow leaves out `priorConversation`
exactly then. For the same reason `local` replaces its system message in place instead of
dropping its history.

| Harness | System prompt delivery | `cwd` (`workspaces/<cwdKey>/`) |
|---|---|---|
| `claude` | `--system-prompt-file <home>/sessions/<threadId>/system-prompt.md` + `--setting-sources ""` (replaces coding persona; keeps Claude's default prompt snapshot for cache stability and compatibility with Claude < 2.1.267, so `--resume` replays the session's first prompt and a changed one reaches only new sessions) | Clean (empty) |
| `codex` | `thread/start` and `thread/resume` `baseInstructions` (a new value on resume wins) | Clean (empty) |
| `opencode` | `OPENCODE_CONFIG_CONTENT` `default_agent: "flow"` + `agents.flow = { mode: "primary", system: "{file:<system-prompt.md>}" }`. The key is `agents`: V1's `agent` silently drops `system`. Never inline the prompt: OpenCode expands `{env:X}` and `{file:x}` inside it, leaking the user's secrets into the session | Clean (empty) |
| `agy` | `session/new` and `session/load` `_meta.antigravity.systemPrompt.append` (`replace` is silently ignored; a load without it keeps the old prompt) | Only `.agents/plugins.json`, `.agy/plugin.json`, `.agy/hooks.json` |
| `acp` | Prepended with `<!-- meridian:instructions-end -->` to the first turn each process runs, resumed sessions included, since user text is the only way a changed prompt can reach a custom ACP binary (`MERIDIAN_FLOW_ACP_CMD`) | Clean (empty) |
| `local` | `role: "system"` message in HTTP chat history | Zero disk I/O (not created) |

## Tool Isolation & `verifiedIsolation` Matrix

Flow sessions must restrict models to Flow MCP tools (`flow`) and never leak local files,
shell access, or the user's own MCP servers. `config::detect_clis` only sets
`verifiedIsolation: true` when isolation is enforced end to end with no known bypass:

| Harness | `verifiedIsolation` | Isolation mechanism | Why `false` (when `false`) |
|---|---|---|---|
| `claude` | `true` | `--tools ""`, `--allowedTools mcp__flow__*`, `--strict-mcp-config`, `--setting-sources ""`, `PermissionMode::DontAsk` | — |
| `local` | `true` | In-process OpenAI-compatible HTTP client; only Flow MCP tools are exposed | — |
| `codex` | `false` | `codex app-server --stdio` with the harness crate's Codex lockdown: built-in tools, web search, apps, plugins, hooks and skills off, the user's MCP servers switched off per thread, no local environment, approvals sent to the runner and declined. See [the adapter page](../../meridian-harness/.context/CONTEXT.md#codex-app-server-srccodex). | The user's global `~/.codex/AGENTS.md` is still sent to the model: Codex has no setting to leave it out. The system prompt ends by telling the model to ignore it (`CODEX_IGNORE_AGENTS_MD`), which usually works but is not isolation. |
| `opencode` | `false` | `OPENCODE_CONFIG_DIR=<home>/opencode-config` (empty `{"mcp":{}}`), inherited `OPENCODE_CONFIG` removed (its MCP servers would merge past the overlay), `OPENCODE_DISABLE_PROJECT_CONFIG=1`, `OPENCODE_CONFIG_PROJECT_DISABLE=1`, `OPENCODE_CONFIG_CONTENT` V2 `permissions` denying all 11 built-in file/shell/web/subagent actions (`shell`, `read`, `edit`, `write`, `grep`, `glob`, `list`, `webfetch`, `websearch`, `task`, `subagent`) plus `"mcp": {}`. Never deny `"*"` or `"execute"`, because OpenCode invokes MCP servers through `execute` (`await tools.flow.<tool>()`). | Leaving `execute` enabled still exposes OpenCode's internal `tools.opencode.*`, `tools.automation.*`, and `tools.generate_*` utilities. |
| `agy` | `false` | ACP `initialize` declares `clientCapabilities` with `fs.readTextFile=false`, `fs.writeTextFile=false`, `terminal=false`; ACP `session/request_permission` allows only `flow` MCP; workspace registers an `agy` plugin (`.agents/plugins.json`, `.agy/plugin.json`, `.agy/hooks.json`) running `meridian-flow hook-guard --harness agy` on `PreToolUse` (`matcher: "*"`) to block native tools (including `read_file`, which does not prompt over ACP) and user-global MCP tools (e.g. `mcp_meridian_meridian`). | `agy` hook-based isolation is not yet verified bypass-free (`agy` fails open on hook errors or timeouts). |
| `acp` | `false` | Generic custom-ACP escape hatch (`MERIDIAN_FLOW_ACP_CMD`, unadvertised when unset). ACP `initialize` sets `fs`/`terminal` capabilities to `false` and `session/request_permission` allows only `flow` MCP; clean workspace (no `agy` plugin). | Arbitrary user-configured ACP binaries cannot be verified for tool isolation. |

## `agy` Plugin Hook Contract (`workspace.rs` & `hook_guard.rs`)

- `agy acp` 1.6.1 ignores a bare `<cwd>/.agy/hooks.json`; it loads the hook only when all
  three workspace plugin files exist: `.agents/plugins.json` (`{"entries":[{"path":".agy"}]}`),
  `.agy/plugin.json`, and `.agy/hooks.json`.
- `meridian-flow hook-guard --harness agy` is a hidden subcommand that reads the
  `PreToolUse` JSON payload from stdin, evaluates `toolCall` with
  `meridian_harness::acp::is_mcp_tool_allowed(&tool_call, &["flow"])`, and prints either
  `{"decision":"allow"}` or `{"decision":"deny","reason":"..."}` to stdout with exit 0.
- `agy` fails open on missing or invalid hook JSON, so `hook-guard` always prints a valid
  deny JSON line on malformed input, missing `toolCall.name`, unknown harness, or stdin
  read errors.

## Per-Harness Model Discovery (`model_discovery.rs`)

- **Cache-first startup:** `ModelDiscoveryStore` loads `<home>/model-cache.json` on startup
  (tolerating missing, empty, or corrupt files) and publishes initial `Vec<InstallationInfo>`
  immediately over a `tokio::sync::watch` channel so `register` never blocks on CLI probes.
  Cache writes are atomic (`temp file -> flush -> sync_all -> rename`).
- **Detection:** `config::detect_clis` runs `<binary> --version`, bounded to 10 s each. A
  custom `acp` agent that rejects or never answers it is still advertised, as version
  `custom`, when its program would launch. Cached models apply only to the command they came
  from (for `acp`, the whole `MERIDIAN_FLOW_ACP_CMD`), so changing agents never advertises
  the previous one's models. To run an `agy` outside `PATH` and `~/.local/bin`, set
  `MERIDIAN_FLOW_AGY_BIN`; through `MERIDIAN_FLOW_ACP_CMD` it runs as generic `acp`, without
  the isolation plugin.
- **Probe protocols (bounded to 8 s; each probe leads its own process group on Unix, and the
  group is killed and the leader reaped on completion/error/timeout, so npm-shim grandchildren
  and ACP-started MCP servers don't outlive it):**
  - `codex`: spawns `<codex_bin> app-server --stdio`, runs JSON-RPC `initialize` ->
    `initialized` (via `meridian_harness::codex::wire`) -> paginated `model/list` (up to 10 pages via `nextCursor`), skipping
    `hidden: true` entries and recording `displayName` in `modelNames`.
  - `opencode`: runs `<opencode_bin> models` in a temp cwd under the same isolation env as
    `opencode acp` sessions (`opencode_isolation_env`, `OPENCODE_CONFIG` removed), so it lists
    only providers those sessions can use; strips ANSI escapes, keeps unique trimmed
    `provider/model` IDs with no internal whitespace.
  - `agy` and `acp`: share `probe_acp_models` (`<agy_bin> acp` for `agy`; `MERIDIAN_FLOW_ACP_CMD`
    for `acp`, only when configured) in an isolated temp dir, running `initialize`
    (`fs: false`, `terminal: false`) -> `initialized` -> `session/new`, and parsing via
    `meridian_harness::acp::wire::parse_session_created_result` (preferring
    `configOptions[category="model" | id="model"]`, falling back to `models.availableModels`).
    Live `session/new` responses in `SessionManager` also emit `HarnessEvent::ModelsDiscovered`
    and feed directly into `ModelDiscoveryStore` under `"agy"` or `"acp"` (never overwriting
    `"opencode"`). Each probe `session/new` leaves a native session in the agent's own store
    (agy writes a conversation database per session), so the refresh loop probes `"agy"` or
    `"acp"` only when the cache has no models for that harness's detected command and version;
    live captures keep it current after that.
  - `claude`: never probed (`capabilities.models = None`).
  - `local`: refreshed alongside CLI probes via `local_llm::discover_local_models`, updating
    both `SessionManager::update_local_model_endpoints` and advertised `installations`.
- **Background refresh & mid-connection re-register (`ws::run_once`):**
  - Runs an immediate concurrent probe pass after startup, then refreshes every 15 minutes,
    on `SIGHUP` (Unix), and on WS reconnect. Probe failures/timeouts preserve the harness's
    last known cached models.
  - `ws::run_once` re-sends `register` (with current `activeTurns` and `warmSessions`) only
    after the initial `hello.ack` has been received and only when `installations` changed.
    Subsequent `hello.ack` frames on the same open WS only update `heartbeat_ms` and never
    re-attach the outbox or abandon active turns.
