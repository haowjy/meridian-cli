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

The MCP stdio server (`meridian serve`) has no project root, so it has no runtime directory to
write segments into. It emits to stderr only, and `tail`, `query` and `status` never see those
events.
