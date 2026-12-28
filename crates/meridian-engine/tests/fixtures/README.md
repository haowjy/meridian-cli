# Recorded conversations

Each file is one CLI process, in order: `< ` a line it wrote, `> ` a line written to it, `!exit` its end. Of a server they are
the lines of `HttpLine` and `HttpRequest` in `contract.rs`, without the password.

| Files | From |
|---|---|
| `claude/midturn`, `interrupt`, `deny` | Claude Code 2.1.345, haiku, 2026-12-11. `interrupt` and `deny` begin with an `initialize`, which the engine never sends |
| `claude/fork`, `codex/fork` | Claude Code 2.1.358, haiku, and codex-cli 0.180.0, `gpt-5.6-luna`, driven by a probe, 2026-12-27: a fork of a session in the middle of a tool call. Codex's request IDs are changed to the engine's, and the reply's old turns are cut out with the notice that they are deprecated. The `thread/read` reply in `codex/fork` was recorded from another thread, 2026-12-28, shortened and given the ID of the fixture's parent |
| `agy/denied` | Antigravity's `agy` 1.6.4, `gemini-4-hydrogen-low`, 2026-12-27, driven by a script with the engine's flags and `toolPermission: strict` |
| the other `agy/` files | the same `agy` and model, driven by a probe, 2026-12-27. `!SIGINT` is a signal sent to it and `!eof` the end of its stdin. `broken-line` has a line of the probe's own that isn't JSON |
| the other `claude/` files | Claude Code 2.1.358, haiku, driven by this engine, 2026-12-25 |
| `acp/` | driven by a probe, 2026-12-27, with the IDs of its requests changed to the engine's: `agy-*` Antigravity 1.6.4, `gemini-4-hydrogen`; `grok-tools` and `bad-resume` Grok 1.0.104, `grok-4.7`; `opencode-*` OpenCode 2.6.7, `deepseek-v4.1-flash`. All but the two `-tools` were offered files and a terminal, which the engine never does. Extensions (`_…`) and the choices of a setting are cut out |
| `codex/attached/` | codex-cli 0.180.0, `gpt-5.6-luna` at `low`, driven by this engine beside a real TUI (`tests/live_codex_tui.rs`), 2026-12-27. `{"stream":…}` is the host saying that the connection is open or lost. Other threads' lines are cut out, and the old turns' items in the first reply. Up to 40 pieces of a text in a row are joined into one, and temporary directories are `/work` |
| the other `codex/` files | codex-cli 0.180.0, `gpt-5.6-luna`, driven by this engine, 2026-12-25. In `join-and-interrupt` the `layers` and the thread's `activePermissionProfile` are by hand |
| `pi/conversation`, `resume`, `fork` | Pi 1.11.0, `deepseek/deepseek-flash`, driven by this engine (`tests/live_pi.rs`), 2026-12-27, with an extension that asks before each command. `resume` and `fork` go on from `conversation` |
| `pi/retries`, `wakes`, `asks-at-start`, `ask-timeout` | Pi 1.11.0, driven by a probe, 2026-12-27: a rate limit from a made-up provider, and extensions that wake the model by themselves, ask before Pi reads its input, and stop waiting for an answer. The ID of `get_state` is changed to the engine's in `asks-at-start` |
| `opencode/` | OpenCode 2.6.7, `opencode-go/deepseek-v4.1-flash` at `low`, driven by this engine, 2026-12-27. `lost-` had only their event stream cut. The messages' IDs are shortened to letters. All but `resume`, `fork` and `bad-resume` are of 2026-12-28. A process opens `join-and-interrupt`, one opens its session again in `resume`, and one forks it in `fork` |

Settings, tool and plugin lists, credential IDs, signatures, hook details, rate limits and home paths are cut out, and
what `initialize` said of the account is replaced. Of Pi, the pieces of tool calls' arguments and the messages that
`turn_end` and `agent_end` repeat are cut too. The lines' order and every field the adapters read are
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
  [ "$file" = randomRunToExit.itf.json ] && trace="$traces/random278.itf.json"
  jq -c '{vars, states: [.states[-1] | {s: {attempts: {"#map": [.s.attempts."#map"[]
    | select(.[1].log != []) | .[1] |= {commands, log, engine}]}}}]}' "$trace" > "$file"
done
```
