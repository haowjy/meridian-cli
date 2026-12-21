# Recorded Claude logs

Each `log.txt` is one Claude process as the holder would log it, in order:
`< ` a line Claude wrote to stdout, `> ` a line written to its stdin, `!signal N`,
`!stop`, `!exit CODE`. Lines are byte-for-byte as recorded.

Claude Code 2.1.345, haiku, `claude -p --input-format stream-json --output-format
stream-json --verbose`, recorded 2026-12-11.

| Folder | Source | Shows |
|---|---|---|
| `late-answer`, `interrupt-control`, `sigint`, `deny`, `holder-daemon-restart` | probe p23345, `work/rust-step1/probe-control-request/` in the docs repo | `can_use_tool` asks: a late answer with an unknown and a repeated one, an `interrupt` and SIGINT while one is open, a deny, and an ask answered by a second daemon after the first was killed |
| `midturn`, `resume` | probe p23279, `rust-rewrite/findings/probe-design-assumptions.md` section 5 | a message sent mid-turn merging into the running turn; a second process after `--resume` |
| `flow-partial-stream` | probe p5173 (Claude Code 2.1.353), `probes/claude-2.1.353/` | `--include-partial-messages` live deltas, `--tools ""` + `--allowedTools mcp__flow__*` + `--permission-mode dontAsk`, in-band interrupt, and warm turn 4 after late `command_lifecycle` `cancelled` |

Stdout and stdin were recorded separately; the order comes from each probe's timeline
(`late-answer` … `deny`), or from its driver's notes (`holder-daemon-restart`: `initialize`
and the answer by daemon 2 after its `initialize` response). For `midturn` and `resume`,
which kept no stdin, the user lines are rebuilt from Claude's `--replay-user-messages`
echoes and placed just before their `queued`. Exit codes for those two are not recorded
and are written as 0.

The `initialize` responses were scrubbed by the probe: the email is `user@example.com`
and the organisation UUID is all zeros.
