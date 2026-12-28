# Adding a harness to Meridian

A harness integration supplies an adapter, projection, transport, event semantics,
and native transcript reader. Keep harness-specific behavior in `lib/harness/`;
shared launch and streaming code consume those ports. Pi is the worked example:
see [pi-integration.md](pi-integration.md) and the build notes at the end.

## Start with runtime evidence

Probe the real binary before designing the adapter. Use a cheap model and capture:

- `--version` and `--help`, including model, prompt, session, and permission flags;
- one successful turn and one provider/model failure;
- streaming/RPC acknowledgements, tool results, usage, and terminal events;
- native session storage, resume, fork, and session-switch behavior (Meridian follows a
  native `/resume` on a best-effort basis; `meridian --continue <chat>` and
  `meridian session browse` are the reliable ways to resume, because they record which
  run owns the chat);
- ambient extension, skill, context-file, and config discovery;
- cancellation, EOF, and process-group cleanup.

Do not infer identity from cwd, timestamps, or the newest transcript. Determine how
an integration can assign an entry identity and obtain launch-correlated exit
identity. If it cannot prove an exit, return unresolved evidence.

## Adapter and registration

Read these contracts before implementing:

- [Harness intent](../AGENTS.md)
- [Harness architecture](CONTEXT.md)
- [Adapter API](../adapter.py) and the defaults adapters build on
  ([`adapter_base.py`](../adapter_base.py))
- [Launch intent](../../launch/AGENTS.md)

`HARNESS_EXTENSION_TOUCHPOINTS` in
[`harness/__init__.py`](../__init__.py) lists the registration
seams. Add the `HarnessId` member, then call `register_harness` with `LaunchPorts` (adapter,
spec class, projection ports, semantics) and `ProcessPorts` (extractor, transport map, idle,
route and event ports); import the
modules in `_run_bootstrap()` and register the adapter in
`HarnessRegistry.with_defaults()`. Beyond those, a harness declares what it can do
and the rest of the code asks the adapter or the registry:
`contract.bootstrap_mode` marks a managed primary, `contract.workspace_roots` says how
it takes workspace roots, and `read_last_model()`, `read_context_tokens()` and `native_session_evidence()`
read its native session files. CLI help and shortcuts derive from `HarnessId`.

Two places outside `lib/harness/` still name harnesses, and a new harness edits
them when it needs the behaviour: `HarnessConfig` in `config/harness_models.py` (its
`[harness.<id>]` table is dropped until it has a field), and the optional candidate
listing in `ops/session_repair.py`. The name branches left in `launch/`, such as Pi's
session role and drain coordinator or OpenCode's version env, are behaviour only that
harness has. Everything else outside `lib/harness/` imports only the contract in
`adapter.py` and asks the registry, or `command_ports.py` for what short-lived commands
need; `meridian.dev.lints` rejects importing a
harness's own module, `adapter_base` or `legacy_native_stores` from there. Do not add another harness-name list or
`== "claude"` branch outside `lib/harness/`; give the adapter a capability instead.

A harness may use different ownership for interactive and headless sessions. agy
runs interactive sessions without a runner and registers `PluginPrimaryPorts`;
its plugin holds primary rows, identified by `plugin_hosted.holds_row`. Its headless
spawns register ordinary `ProcessPorts` and disable the plugin in the launch env.
`PLUGIN_HOSTED` names interactive ownership, not a prohibition on spawning.
If the plugin hosts sessions, expose `shell_session.resolve(environ)` in the harness
package. Return the live hold's spawn, chat and source project for the shell's exact
native ID, or `None` when it has no valid match. The CLI calls this through
`plugin_hosted.resolve_shell_session` before it changes projects.

The adapter declares capabilities and a `HarnessContract`, resolves `SpawnParams`
into a launch spec, and projects composed content onto the harness's actual
instruction and user-turn channels. Declare every `SpawnParams` field in
`consumed_fields` or `explicitly_ignored_fields`; import-time accounting rejects
uncovered fields.

An agent's prompt should replace the harness's own. Read what that drops, and put a rule the
agent still needs on this harness in `RunPromptPolicy.working_rules`
([Working rules](../AGENTS.md#working-rules)).

Use `env_defaults()` for launch-aware values that explicit child environment may
override, and deliver forced adapter policy through `project_launch_env()`; agent/auth
directories and native transcript stores need explicit contracts, not blanket
config isolation.

### Native identity

Native-session adapters opt into the base template with `native_identity = True`.
Implement the primitives rather than overriding `plan_native_identity()` or
`finalize_native_identity()`:

| Port | Responsibility |
|---|---|
| `native_store_for_launch()` | Resolve the absolute store from child env/cwd and operation, without writes |
| `pin_native_store()` | Pin that store in the child environment |
| `assign_session_id()` | Retain a resume ID or assign an owned create/fork ID |
| `validate_intent()` | Reject unsupported sources or identity operations before exec |
| `refused_identity_flags` | Reject passthrough selectors that would contradict the bound identity |
| `continues_in_source_store` | Declare operations that retain the source namespace |
| `resolves_untracked_source` | Declare whether raw resume references can be resolved |
| `resolve_native_session_file()` | Resolve and validate the exact ID within its recorded store |
| `classify_store_move()` | Say why a resume's store differs from the recorded one, as a `NativeStoreMove` (`project_moved` or `config_root`, with the adapter's `fix` line for the latter); the default `None` means no move, and the resume reports the transcript missing |
| `locate_native_session()` | Find other native files for a recorded ID, within the recorded config root only; used on a tracked `--continue` whose recorded file is missing. One distinct file is linked back and used, several refuse. The default finds none |
| `tui_recovers_directory` | `True` when the harness's own TUI asks for a new directory once its recorded one is gone; a `--continue` that relocate could not repair then offers "launch anyway" (Pi, OpenCode) |
| `native_cwd()` | Return the directory the harness itself records for the session, or `None` |
| `plan_native_relocate()`, `apply_native_relocations()` | Plan and apply what `session relocate` changes in the harness's own state. Relocate decides the move (`cwd_from` is `native_cwd()`, `cwd_to` its rebased form); the harness only changes its own record, using the `--native` file when given (a harness without one refuses it: the base method refuses `--native` unless `native_transcript_choice` is set, and a harness implements `_plan_native_relocate`). The plan names the `source` file apply acts on; apply gets only plans without a refusal; defaults change nothing |
| `observe_after_exit()` | Return `PostExit` evidence; do not bind or persist it |

An adapter that must create the native session itself before exec (Codex fork today)
overrides `create_session_before_exec(request)`; the default returns `None`. The request
names the operation (`create` for a fresh launch, `fork` with its source session; a resume
never calls the port) and carries the native store, the prepared launch surface (`None` for
a spawn fork a background worker launches), the working directory, and a child environment
built from the base one. `HarnessPrelaunchState.route_payload` carries in-memory launch facts to the
bundle's `primary_message_route`, which receives a `PrimaryRouteContext`. The guarantees
are in [launch's CONTEXT.md](../../launch/.context/CONTEXT.md).

Launch owns entry binding, exit allocation, and invocation attribution. Transcript
reads use the recorded `(harness, native_store, id)`; ambiguity is an error, never a
reason to choose a replacement.

## Projection, transport, and facts

Projectors translate the resolved spec into argv/env or transport payloads. Split
launch modes only when their protocols differ. Declare `_PROJECTED_FIELDS` and
`_DELEGATED_FIELDS`, and run `check_projection_drift()` at module import.

A projector either applies a profile's `tools`, `sandbox`, and `approval` or drops
them without a warning. Record which in the
[Permissions by harness](../../../../../docs/reference/agent-profile.md) table when you
add a harness.

Define passthrough policy per flag: model overrides can be last-wins, but identity,
transport mode, and managed extension selectors must not silently contradict
Meridian's launch. Keep native skill, context-file, and prompt-template discovery
enabled for spawns as it is for primary sessions. Suppress an ambient code-loading
surface only when the integration owns it explicitly; Pi suppresses extensions
because Meridian selects its RPC bundles. Keep interactive starting prompts in the
harness's supported prompt channel and apply the shared argument-size guard where
prompts use argv.

A connection implements start, stop, event streaming, cancellation, and supported
control messages. Keep RPC acknowledgements independent of event consumption;
bound writes, acknowledgements, and shutdown waits. Treat uncertain prompt delivery
as uncertain, not an invitation to replay it.

Register event-name descriptors through the bundle's `HarnessSemantics`. Payload
resolvers classify outcomes that depend on content. Shared normalization dispatches
by harness first; never add harness event names to shared `semantics.py`. If a
stream multiplexes child sessions, expose `primary_event_scope` so child terminal
events cannot finish or fail the parent.

Extractors fold live attempt facts: report text, native reply IDs, and usage.
Count each usage increment once; absent or malformed operands stay unknown. A
native-turn fallback may read only replies named by this attempt's events from
its recorded store. Stderr is diagnostic, not identity or completion authority.

Bootstrap order is load-bearing: adapter bundle registration, projection drift
guards, extractor wiring, then cross-adapter field accounting.

## Pi extension build

TypeScript sources live under `src/meridian/pi_runtime/extensions/`. Build all
bundles before launch:

```bash
cd src/meridian/pi_runtime
pnpm install --frozen-lockfile
pnpm run verify:extensions
```

Output is `dist/extensions/<name>/index.js`. Projection prefers the package's
built bundles and falls back to `~/.meridian/pi/extensions/`; it does not copy
extensions into per-launch agent directories. A missing required bundle fails
with build guidance. The Python distribution includes the compiled JS as package
data, so end users do not build extensions during a launch.

See the [extension contributor guide](../../../pi_runtime/README.md),
[Pi integration contract](pi-integration.md),
and [delivery contract](../../../pi_runtime/.context/delivery-contract.md)
for ownership and crash semantics.

## Native transcripts and Mars

Implement transcript resolution, parsing, capture qualification, and witnesses for
the harness's native format. `session log`, export, search, and archives read native
transcripts, not a Meridian runner-history copy. Schema changes must update the
exact readers and their focused checks together.

Mars owns model aliases, listing evidence, and launch routing. Provide a harness
model namespace and launch route; do not route by model-name patterns or display
curation. For Pi, compare:

```bash
meridian mars models list --harness pi --all --live
pi --list-models
```

A listed model still needs a successful real launch to prove runtime eligibility.

## Verification

Verify the smallest useful seam first, then the full project gate:

1. Import/bootstrap, field accounting, argv/env projection, event semantics,
   usage folding, and exact native-identity validation.
2. Real cheap-model success and failure, cancellation, control injection,
   resume/fork, and readable `session log`.
3. Primary and spawned launch shapes separately. For Pi use the
   [manual gate](../../../../../tests/smoke/pi-manual.md) and relevant
   [quiescence scenarios](../../../../../tests/smoke/pi-rpc-quiescence.md).
4. Built wheel/sdist contents and an installed-package launch. Pi artifact
   checks live in `scripts/verify-pi-extension-artifacts.py`.
5. Before shipping harness/lifecycle changes, run the explicit
   `scripts/preflight.sh full`: Ruff, Pyright, locked Pi dependency install and
   bundle build, every Python test, and `uv build --no-sources`. Routine branch
   pushes run the 60-second fast gate instead; full/compatibility CI runs on
   dispatch/nightly. See [development setup](../../../../../DEVELOPMENT.md).

Automated fault fixtures protect destructive or hard-to-reproduce boundaries;
real-runtime smoke proves the CLI workflow. Report those evidence types separately.
