# Meridian Pi extensions

Meridian-owned TypeScript extensions run inside the separately installed Pi
runtime. Coordination bundles load according to the launch profile;
`meridian-idle` and `meridian-message` load only for interactive primaries and
`meridian-permissions` only when the bound policy needs its handler.
Meridian does not bundle or control Pi itself.

| Bundle | Responsibility |
|---|---|
| `managed-bash` | `bash` / `bash_manage`, owned shell tasks, logs, `/ps*` |
| `meridian-spawn-watch` | Canonical child-spawn observation, result notifications, `/spawn*` |
| `session-boundary` | Bounded launch-correlated native entry/exit observations |
| `meridian-idle` | Primary TUI idle sensing and push/warn notification timers |
| `meridian-message` | Primary TUI control socket: `meridian message` becomes a custom message (`[meridian-message]`) that starts a run, or joins the one that is going or about to start ([contract](.context/delivery-contract.md#incoming-messages)) |
| `user-append-prompt` | The user's or project's `APPEND_SYSTEM.md`, which Pi skips when Meridian passes `--append-system-prompt` |
| `tool-rules` | The `promptGuidelines` of tools that extensions add, which Pi drops when Meridian passes `--system-prompt` |
| `meridian-permissions` | Scoped tool rules, allowlist backstops, and interactive/headless `ask` |

Both launch roles load managed-bash and spawn-watch when enabled in `[harness.pi]`.
Session-boundary is always loaded, with tool-rules when the launch has an agent and user-append-prompt
when it doesn't. Meridian-idle and meridian-message load only for
interactive primary launches. Meridian-permissions receives a typed launch-local policy in an internal
environment variable and loads only when flags alone are insufficient. Both roles
retain native skill, context-file, and prompt-template discovery.
Spawned RPC suppresses ambient extensions unless `load_all_pi_extensions = true`.
See the [integration contract](../lib/harness/.context/pi-integration.md).

meridian-permissions decides nothing itself: it asks the tool-policy evaluator about each tool
call and blocks, prompts or lets it run on the answer (see `.context/CONTEXT.md`).

Meridian-idle marks every core call `--interactive` but `idle activity`. User input
cancels timers synchronously and queues its return behind any in-flight arm without
awaiting the CLI. A run arms at `agent_settled` (after retries, compaction and queued
continuations), with the last prompt and reply. Due push/warn timers call
`meridian idle fire`; the core decides whether to notify.

It also reports `spawn list`'s `activity`, with idle notifications on or off: `idle` at
`session_start`, `turn_active` at `agent_start` (once per run: a retry's second start is
not sent again) and `idle` at `agent_settled`, through the same queue so edges arrive in
order. A `ctx.ui` prompt opened mid-run (`ui_prompt_start`, Pi 0.84.4 and later) reports
`waiting`, and its `ui_prompt_end` reports `turn_active`; a prompt opened between runs
reports nothing, and one still open when the run settles ends with the run's `idle`. With idle on the arm carries the end; when the arm fails or its reply has
`activity_error`, the end is reported with `idle activity idle` instead.

## Build and verify

From the repository root:

```bash
cd src/meridian/pi_runtime
pnpm install --frozen-lockfile
pnpm run verify:extensions          # build + Vitest, including bundle smoke
pnpm run verify:extensions:loop     # repeat locally
```

`pnpm run build:extensions` builds without running tests. It writes stable bundles
under `dist/extensions/<name>/index.js` for all eight extensions. Change source,
never generated output. Projection prefers the package's built bundles, then the
stable install root `~/.meridian/pi/extensions/`; missing artifacts fail launch.

Import Pi packages only from their package roots (`@earendil-works/pi-tui` and
`@earendil-works/pi-coding-agent`), not loader-sensitive subpaths.

The boundary bundle smoke uses an isolated Node process with Pi's native lifecycle
registration API. Build before running
`tests/integration/launch/test_pi_run_boundary.py`, which consumes those records.
For real-runtime verification use the [manual gate](../../../tests/smoke/pi-manual.md)
and relevant [quiescence scenarios](../../../tests/smoke/pi-rpc-quiescence.md).
Use a cheap model and distinguish live smoke from automated fixture coverage.

## Task and spawn controls

- **`/ps`** lists managed Bash tasks; `/ps:logs`, `/ps:kill`, `/ps:clear`, and
  `/ps:b` (alias `/ps:background`) inspect/control them. Waiting is available
  through `bash_manage(action='wait', bash_id='b-…')`, not a `/ps` wait command.
- **`/spawn`** lists the canonical direct children of the parents this session owns,
  including foreground children and results already delivered; `/spawn:clear` hides
  finished ones. `/spawn:show`, `/spawn:log`, and `/spawn:cancel` inspect/control a
  child. A resumed primary owns every primary generation of its chat, so its list
  includes what earlier generations launched.
- **`/spawn:wait <p-id>`** waits through the same store as `meridian spawn wait`
  (30-minute subprocess cap; CLI checkpoints can return earlier).
- Tracked background Bash sends an advisory one-shot ping after
  `_MERIDIAN_PI_TASK_PING_INTERVAL_MS`. Log activity rearms it unless
  `_MERIDIAN_PI_TASK_PING_RESET_ON_ACTIVITY=false`.

`/reload` preserves live shell ownership. Like a cold restart it starts no turn on an
idle lead: a resumed session's prompt cache is cold. Results owed from before it arrive
at the next tool boundary, or once a run ends normally.
A cold process restart preserves records but cannot recover process handles:
formerly running Bash rows show `ownership_lost`. Inspect those processes manually
or explicitly detach the row to release tracking. Persisted PIDs never authorize
signalling after restart.

Detach releases quiescence tracking, not process ownership. A live Pi owner still
terminates detached groups on normal shutdown. Kill/abort wait for owned work and
queued output to finish, escalating TERM-resistant groups to SIGKILL.

Unattended tracked background results remain owed until explicit consumption or
exact native custom-message admission. Successful tool-bearing turns steer a fresh,
revalidated bounded batch into the next inference; results that finish later retain
the native-idle follow-up fallback. One automatic message contains at most 32
members and 64 KiB of UTF-8 content; selected reports are read sequentially and at
most 64 KiB each. Larger backlogs remain owed for later native opportunities.
Queueing is not proof of delivery. See the canonical
[delivery contract](.context/delivery-contract.md) for discovery cadence,
sequencing, revalidation, truncation guidance, and restart/crash limits, and the
[extension architecture](.context/CONTEXT.md) for ownership and build rationale.
