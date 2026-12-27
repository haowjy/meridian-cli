# Recorded conversations

Each file is one CLI process, in order: `< ` a line it wrote, `> ` a line written to it, `!exit` its end. Of a server they are
the lines of `HttpLine` and `HttpRequest` in `contract.rs`, without the password.

| Files | From |
|---|---|
| `claude/midturn`, `interrupt`, `deny` | Claude Code 2.1.345, haiku, 2026-12-11. `interrupt` and `deny` begin with an `initialize`, which the engine never sends |
| `claude/fork`, `codex/fork` | Claude Code 2.1.358, haiku, and codex-cli 0.180.0, `gpt-5.6-luna`, driven by a probe, 2026-12-27: a fork of a session in the middle of a tool call. Codex's request IDs are changed to the engine's, and the reply's old turns are cut out with the notice that they are deprecated |
| the other `claude/` files | Claude Code 2.1.358, haiku, driven by this engine, 2026-12-25 |
| the other `codex/` files | codex-cli 0.180.0, `gpt-5.6-luna`, driven by this engine, 2026-12-25 |
| `opencode/` | OpenCode 2.6.7, `opencode-go/deepseek-v4.1-flash` at `low`, driven by this engine, 2026-12-27. `lost-` had only their event stream cut. The messages' IDs are shortened to letters. A process opens `join-and-interrupt`, one opens its session again in `resume`, and one forks it in `fork` |

Settings, tool and plugin lists, credential IDs, signatures, hook details, rate limits and home paths are cut out, and
what `initialize` said of the account is replaced. The lines' order and every field the adapters read are
as recorded.

# Histories from the Quint model

Each file in `quint/` is a trace that Quint 0.35.1 made of `specs/`, cut down to its last state and, of
that, to the attempts' commands, logs and engines. `core_trace.rs` replays them. All but one are the
scenario of that name in `shim_scenarios.qnt`; `randomRunToExit` is from a random run. From the
repository root:

```sh
traces=$(mktemp -d)
npx --yes @informalsystems/quint@0.35.1 test specs/shim_scenarios.qnt --max-samples=1 \
  --out-itf="$traces/{test}.itf.json"
npx --yes @informalsystems/quint@0.35.1 run specs/shim_protocol.qnt --init=initRunning \
  --step=runningStep --max-samples=3000 --max-steps=60 --n-traces=300 --seed=0x1 \
  --out-itf="$traces/random{seq}.itf.json"

# Replay all of them whole, in every state:
QUINT_ITF_DIR="$traces" cargo test -p meridian-engine --test core_trace quint

# Make the files here again:
cd crates/meridian-engine/tests/fixtures/quint
for file in *.itf.json; do
  trace="$traces/${file%.itf.json}Test.itf.json"
  [ "$file" = randomRunToExit.itf.json ] && trace="$traces/random299.itf.json"
  jq -c '{vars, states: [.states[-1] | {s: {attempts: {"#map": [.s.attempts."#map"[]
    | select(.[1].log != []) | .[1] |= {commands, log, engine}]}}}]}' "$trace" > "$file"
done
```
