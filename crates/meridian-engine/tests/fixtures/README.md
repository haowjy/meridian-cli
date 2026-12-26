# Recorded conversations

Each file is one CLI process, in order: `< ` a line it wrote, `> ` a line written to it, `!exit` its end.

| Files | From |
|---|---|
| `claude/midturn`, `interrupt`, `deny` | Claude Code 2.1.345, haiku, 2026-12-11. `interrupt` and `deny` begin with an `initialize`, which the engine never sends |
| the other `claude/` files | Claude Code 2.1.358, haiku, driven by this engine, 2026-12-25 |
| `codex/` | codex-cli 0.180.0, `gpt-5.6-luna`, driven by this engine, 2026-12-25 |

Settings, tool and plugin lists, signatures, hook details, rate limits and home paths are cut out, and
what `initialize` said of the account is replaced. The lines' order and every field the adapters read are
as recorded.
