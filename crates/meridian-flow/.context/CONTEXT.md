# meridian-flow

Local CLI runner daemon and stdio MCP proxy for Meridian Flow. Connects outbound over
WSS to Flow, prepares per-chat workspaces under `<home>/workspaces/<cwdKey>/`, and drives
local harnesses through `meridian-hold` and `meridian-harness` (or in-process HTTP for
`local`).

## Tool Isolation & `verifiedIsolation` Matrix

Flow sessions must restrict models to Flow MCP tools (`flow`) and never leak local files,
shell access, or the user's own MCP servers. `config::detect_clis` only sets
`verifiedIsolation: true` when isolation is enforced end to end with no known bypass:

| Harness | `verifiedIsolation` | Isolation mechanism | Why `false` (when `false`) |
|---|---|---|---|
| `claude` | `true` | `--tools ""`, `--allowedTools mcp__flow__*`, `--strict-mcp-config`, `--setting-sources project`, `PermissionMode::DontAsk` | — |
| `local` | `true` | In-process OpenAI-compatible HTTP client; only Flow MCP tools are exposed | — |
| `codex` | `false` | `codex app-server --stdio` lockdown flags (`read-only`, `on-request`, shell/web/plugins/apps disabled) + `mcpServer/elicitation/request` allowlist | Codex 0.179 runs `readOnlyHint` MCP tools from `~/.codex/config.toml` without elicitation, and still injects `~/.codex/AGENTS.md`. |
| `opencode` | `false` | `OPENCODE_CONFIG_DIR=<home>/opencode-config` (empty `{"mcp":{}}`), inherited `OPENCODE_CONFIG` removed (its MCP servers would merge past the overlay), `OPENCODE_DISABLE_PROJECT_CONFIG=1`, `OPENCODE_CONFIG_PROJECT_DISABLE=1`, `OPENCODE_CONFIG_CONTENT` V2 `permissions` denying all 11 built-in file/shell/web/subagent actions (`shell`, `read`, `edit`, `write`, `grep`, `glob`, `list`, `webfetch`, `websearch`, `task`, `subagent`) plus `"mcp": {}`. Never deny `"*"` or `"execute"`, because OpenCode invokes MCP servers through `execute` (`await tools.flow.<tool>()`). | Leaving `execute` enabled still exposes OpenCode's internal `tools.opencode.*`, `tools.automation.*`, and `tools.generate_*` utilities. |
| `acp` (`agy`) | `false` | ACP `initialize` declares `clientCapabilities` with `fs.readTextFile=false`, `fs.writeTextFile=false`, `terminal=false`; ACP `session/request_permission` allows only `flow` MCP; workspace registers an `agy` plugin (`.agents/plugins.json`, `.agy/plugin.json`, `.agy/hooks.json`) running `meridian-flow hook-guard --harness agy` on `PreToolUse` (`matcher: "*"`) to block native tools (including `read_file`, which does not prompt over ACP) and user-global MCP tools (e.g. `mcp_meridian_meridian`). | `acp` is a generic ACP v1 driver (`MERIDIAN_FLOW_ACP_CMD`) that may launch non-`agy` CLIs which ignore `.agy/hooks.json`. |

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
