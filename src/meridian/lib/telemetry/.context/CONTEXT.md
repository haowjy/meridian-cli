# Telemetry context

## Segment files

Each process writes its own JSONL segments under the project's runtime directory, so no two
writers share a file and nothing needs a lock:

```text
<project_runtime_root>/telemetry/<owner>.<pid>-<seq>.jsonl
```

- `<owner>` is the logical writer: `cli`, `chat`, or a spawn ID.
- `<pid>` is the OS process ID.
- `<seq>` counts rotations for that owner and pid. A new writer starts at one above the highest
  `<seq>` already on disk for its `<owner>.<pid>-*` pattern (`LocalJSONLSink._next_sequence`).

`meridian telemetry status` prints these names. Retention (`retention.py`) parses `<owner>`,
`<pid>` and `<seq>` out of the name; a file named `<pid>-<seq>.jsonl`, with no owner, is the
legacy format and is read as having none, so retention can still age it out.

## Rootless processes

The rootless `meridian serve` command writes its events to stderr only.

The harness MCP servers (`meridian harness-mcp stdio` and `meridian harness-mcp agy`)
sample RSS about every ten seconds. A poll that first reaches any of 1, 4 or 8 GiB
records one `mcp.memory.threshold` event listing every threshold newly reached.
The report includes swap where available, native thread IDs, names, CPU times and
Python stack locations. On macOS it reports Python threads only, without CPU times:
psutil's thread indices there do not match their native IDs. Stacks do not include
source text or locals.

`lib/mcp/` knows no harness: a server that serves sessions passes `serve_stdio` a
`report_targets` hook naming where each copy goes and what it adds. agy's
(`ConversationHolds.memory_report_targets`) files one copy in each held row's runtime root
through `LocalJSONLSink`, with the row's spawn ID as owner, and adds a
`held_conversations` field listing the rows in that root. The thread snapshot is process-wide; hold thread
names can include prefixes of conversation IDs from other projects.

With no targets, the daemon uses the invoking spawn's runtime root and ID
if the environment names both. If it has neither a held row nor a complete caller identity,
it writes to stderr, outside `telemetry query`. The daemon uses the sinks directly rather
than changing the process-global router or making shutdown wait for a flush.

At 8 GiB the watcher marks the report's data with `"stopping": true` and
prints the report location to stderr. It then schedules the same serving
task cancellation as SIGTERM, so agy's outer cleanup can close held rows.
A pending stdin read on a harness pipe or socket must be cancellable for
that cleanup to run while the client still has stdin open. The process
exits with status 1 even if cleanup finishes.
A separate daemon thread forces this process to exit five seconds after
the crossing if reporting or shutdown stalls. Remove the ceiling once
the cause of unbounded MCP memory growth is fixed.
