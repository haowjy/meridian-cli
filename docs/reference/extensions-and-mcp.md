# Extension commands and the MCP server

Meridian declares some operations once and offers them two ways: `meridian ext` on the command
line and `meridian serve`, an MCP server on stdio. Both call the same registry in process, so
neither needs a separate app server. Use them to check a mermaid diagram in docs, to read a spawn
report from another tool, or to hand an MCP client a few Meridian operations.

```bash
meridian ext commands --json                                  # what is registered
meridian ext run meridian.mermaid.check --args '{"path": "docs"}'
```

The second command prints the result (blocks found, blocks valid, one entry per block) and exits 0.

## `meridian ext`

| Command | Does |
| --- | --- |
| `meridian ext list` | Registered commands, grouped by extension namespace |
| `meridian ext show EXT_ID` | The commands of one namespace, with their summaries and surfaces, e.g. `meridian ext show meridian.mermaid` |
| `meridian ext commands [--json]` | Every command. `--json` returns `schema_version`, `manifest_hash` and one object per command (`fqid`, `extension_id`, `command_id`, `summary`, `surfaces`) |
| `meridian ext run FQID [--args JSON] [--work-id ID] [--spawn-id ID] [--request-id ID] [--json]` | Run one command in process |

`FQID` is `extension_id.command_id`, for example `meridian.mermaid.check`. `manifest_hash`
changes when a command's schema, summary or surface changes, so a client can cache the list and
compare the hash. `surfaces` says where a command is offered: `cli`, `mcp`, or both. Work, spawn
and request IDs are tracing context that the server's telemetry records.

`ext run` prints the command's payload. With `--json` (or `--format json`) a success is
`{"result": ...}` and an error is `{"status": "error", "code": ..., "message": ...}`.

| Exit code | Meaning |
| --- | --- |
| 0 | Success |
| 1 | The command does not exist, is not on the CLI surface, or returned an error |
| 7 | `--args` is not a JSON object |

## `meridian serve`

`meridian serve` starts a FastMCP server on stdio. Register it with an MCP client:

```json
{
  "mcpServers": {
    "meridian": { "command": "meridian", "args": ["serve"] }
  }
}
```

It offers two tools. They reach only the commands whose `surfaces` include `mcp` (today
`doctor`, `hooks run`, `models list`, `report search`, `report show`, `spawn list`,
`spawn show`, `spawn stats`, `spawn wait` and `mermaid check`; `meridian ext commands --json`
is the live list).

**`extension_list_commands`** takes no arguments and returns the same fields as
`meridian ext commands --json`, limited to the MCP surface:

```json
{
  "schema_version": 1,
  "manifest_hash": "a3f9c2b1d8e74f06",
  "commands": [
    {
      "fqid": "meridian.mermaid.check",
      "extension_id": "meridian.mermaid",
      "command_id": "check",
      "summary": "Validate mermaid diagram syntax in a markdown file or directory",
      "surfaces": ["cli", "mcp"]
    }
  ]
}
```

**`extension_invoke`** runs one command:

```json
{
  "fqid": "meridian.mermaid.check",
  "args": {"path": "docs"},
  "request_id": "req-abc123",
  "work_id": "docs-cleanup",
  "spawn_id": "p42"
}
```

Only `fqid` is required; `args` defaults to `{}`. A success returns
`{"status": "ok", "result": ...}`. An error returns
`{"status": "error", "code": "...", "message": "..."}` with one of these codes: `not_found`,
`surface_not_allowed`, `args_invalid`, `capability_missing`, `handler_error`.

`meridian serve` has no project root of its own, so it writes no telemetry to a project; its
events go to stderr and `meridian telemetry` does not show them.

Run against 0.30.0: `ext list`, `ext show`, `ext commands --json`, and `ext run` for a success
(exit 0), a missing path (`not_found`, exit 1), a missing required argument (`args_invalid`,
exit 1), a non-object `--args` (exit 7) and an unknown command (exit 1). The MCP tools were not
called from a client.
