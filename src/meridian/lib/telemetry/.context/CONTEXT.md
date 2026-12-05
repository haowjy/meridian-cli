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
have no process-wide project root. Their daemon samples RSS about every ten seconds and
records one `mcp.memory.threshold` event per process at each of 1, 4 and 16 GiB, with
swap where available, native thread IDs, names, CPU times and Python stack locations.
On macOS it reports Python threads only; psutil's thread indices there do not match
their native IDs. Stack locations do not include source text or locals.

With no held rows, the report goes to stderr, outside `telemetry query`. When agy
holds rows, the daemon writes the report to each row's runtime root through
`LocalJSONLSink` with the row's spawn ID as owner. Each copy lists the held
conversations in that root, not in other projects. The daemon writes directly to
the sink rather than changing the process-global router or making shutdown wait
for a flush.
