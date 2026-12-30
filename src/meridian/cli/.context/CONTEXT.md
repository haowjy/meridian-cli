# CLI context

## Startup and parsing

`meridian.command_resolution.resolve_invocation` owns argv-to-dispatch resolution for
both `main` and the shared outside-sandbox MCP tool: global options, passthrough, advanced help,
validation, selective registration and the parsed handler and arguments. Machine forwarding
uses that parse rather than resolving argv again. Mars stays a passthrough even when its argv
contains help or version flags; only Mars decides what those flags mean. Keep root
handlers in `root_commands.py` and registration in `dispatch.py`, so resolving a tool
call does not import the entry point or prepare state. Resolution never prints: failures
raise `InvocationResolutionError` with the startup descriptor and output format. Main
renders the error once; the tool turns the same failure into a refusal. Advanced-help
and command-name validation errors retain text stderr output, even for idle commands.

Read-only invocations avoid preparing runtime state. In-process callers must
provide an invocation scope; the root dispatcher does not fabricate options.

Cyclopts requires a value for optional string parameters, so bare `--fork` and
`--from` become the synthetic value `__SELF__` before parsing. Argument splitting
must skip that value. Mars arguments remain verbatim. After parsing, an identity override
on `--fork` selects the fresh fork mode. Keep that decision after parsing so target
resolution and the mutual-exclusion errors use the user's original flag.

Before forwarding or selecting another project, the CLI recovers a plugin-held shell
session if Meridian IDs are absent. Cross-project selection captures that caller the same
way it captures an inherited caller: it keeps the source identity in `GlobalOptions.caller`
for sender attribution and cancel authorization, but clears the source session from the
target environment.

Help hides generated negation aliases that do not change the default in the
formatter, preserving those forms in the parser for compatibility.

Agent help (`--mode agent`) lists a command when the catalog grants agents some form of
it (`CommandDescriptor.route`), so a new command shows to agents once its descriptor grants
it. `CommandGroupSpec` overrides that per group: `agent_hidden` keeps a granted group off
the root list (setup and adapter plumbing such as `statusline` and `idle`), and
`agent_shown_subcommands` / `agent_hidden_subcommands` adjust its second level, for an
ungranted command agents still run (`sync now`, `artifact serve`) or a granted one they
shouldn't see (`spawn collect`). Only `spawn` uses `-h --advanced`, which reveals its
`ADVANCED_PARAMS` panel; agent help prints the hint itself when it drops that panel.
`session` and `work` accept and ignore `--advanced` on help during their deprecation
window (see `TODO`).
`meridian.dev.lints` fails when agent-facing text (rendered agent help, `lib/launch/`,
`lib/mcp/`, bundled skills) names a command or option agent help hides. A bare `meridian`
primary launch is exempt: agent help leaves primary launch to the person.

`meridian mars hook ...` skips all of that: `entrypoint.main` execs Mars before importing
anything heavy. Mars writes it into agy's `hooks.json` when Meridian ran the sync
(`MERIDIAN_MANAGED=1`), and agy runs it before every tool call, so its cost is per shell
command (~20 ms against ~240 ms through the passthrough). `mars hook` opens no project,
so the passthrough's walk-up start and `--provided-root` work buys it nothing. Keep `entrypoint.py`'s
and `lib/mars_launch.py`'s module-level imports stdlib-only for the same reason;
`meridian.dev.lints` rejects anything else they reach at load. Every Mars subprocess,
this one included, takes its environment from `mars_launch.mars_env`: a variable Meridian
passes Mars goes there. A value that needs the Meridian config (`MERIDIAN_DELIVERS_AGENTS`)
is a `mars_env` argument the caller computes, so `mars_launch` never imports the loader.

`meridian statusline render` uses a separate stdlib-only entrypoint path: each
harness repaint starts a process, so it must not pay for CLI setup or load
the project config. Help goes through normal dispatch; the handler uses the
same renderer. The group owns `--harness` after its command name, where it
selects settings to manage rather than a harness to launch.

`meridian harness-mcp stdio` also enters through the fast path. It serves one tool using
the inherited session identity; stdout belongs to MCP. It execs the Rust helper
`meridian-mcp`, which starts `meridian harness-mcp call` for each tool call
(`lib/mcp/.context/CONTEXT.md`). An admitted call continues in `entrypoint.py` as if its
arguments had been typed. `meridian harness-mcp agy` enters through the plugin-hosted
dispatch because it still owns interactive rows.
The tool passes its wait budget along as an internal argument, not an environment
override: a machine-forwarded wait needs the same cap after crossing the CLI boundary.

The passthrough runs Mars in the working directory and lets Mars choose the root. A typed
`meridian mars` command acts on the project the shell stands in, even one outside the
session's project (`MERIDIAN_PROJECT_DIR`); every other command keeps the session's. An agent
that ran `mars sync` in a scratch project or a worktree used to rewrite the session's checkout.
When Mars finds no project from the working directory, or `--project` named the session's own,
the passthrough adds the session's project as `--root` (`mars_cli.mars_location`), and in the
first case a line on stderr says so. It never adds `--root` under `--user` or a typed
`--root`. Meridian's config for the command is read from the project Mars finds. Both answers
come from `mars --json list` (`_project_root`), so the rule for what counts as a project stays
in Mars. Commands that sync, `validate` included, get Meridian's
bundle as `--provided-root`. Before an `add` or `link` without `--user`, a
`mars doctor` probe asks whether Mars finds a project; on `project_not_found`
the passthrough refuses, so Mars auto-init never writes a project marker in a
bare directory (home is left to Mars, which refuses it). Plain `mars init`
remains project authoring.

## Session browse

Interactive browse is refused inside a managed session because the supervisor
cannot safely transfer the process. Start-from eligibility is independent of
liveness: `--from` reads recorded state, so a running session can be a source.
The launch uses the values shown in the picker; its resolver checks validity.
It always supplies the agent, avoiding the configured default for an agentless
source, and uses `--opt=value` so prompt text beginning with `-` stays a value.

Browse preloads cyclic imports before worker lanes run: concurrent first imports
can see partially initialized packages. Nothing may write to stderr while the
full-screen application runs.

## Spawn output and messages

The root `spawn` handler resolves an omitted background flag from `[spawn] auto_bg`
in the running project's config. Resolve it here, after machine forwarding, so shell
and MCP calls behave alike and the receiving project decides for a remote launch.
Programmatic spawn operations still take an explicit mode.

New spawn subcommands default to JSON unless they surface content agents need
to read directly. The hidden `spawn collect` and `spawn ack` output shapes are
a protocol with the Claude runtime mod in
`src/meridian/claude_runtime/meridian-spawn-watch/hooks/register.ts`; change
its parser and these output shapes together.

`meridian message` frames the message as
text with the sender and, when available, a reply command: recipients otherwise
cannot tell who sent it or how to reply. The reply begins `meridian message`, with
`-C` after the address only for a sender whose ID is not machine-wide. The reply uses the sender's
current chat so it survives `/clear`; its control
socket must exist for a reply route to be offered. A Claude primary binds that
socket only after Claude publishes its inbox; bare or pre-2.1.224 primaries have
no reply route. A socket file can remain after its server dies, so its existence
is not a connection check.

`send_message` (`lib/message/send.py`, shared with `inbox offer`) returns a result and
prints nothing; one printer prints it as text
or `--json`. Kinds are assigned by phase: before the first byte reaches the socket
a failure has the kind of its cause, and after it any outcome without a parsed
answer is `maybe_delivered`, so a script that resends on a plain failure never
resends a message that arrived. Startup errors print the same object under
`--json` through the descriptor's `startup_error` shape. An `@` address goes to
the program in `[message] people` of the user's `config.toml`, read from no other
file: the command runs outside the sandbox, and a repository file is content a
sandboxed session can write.

A `<project>/<role>` address is resolved by `lib/message/search.py` before any of this, and
`send_message` then starts over with the ID it chose. Two rules keep a loose name from reaching
the wrong session: an address sends only when it names the project and role in full and nothing else in that project
matches, and every machine
is asked even after a match here. The search asks other machines with `spawn list --global
--primary`, which older builds answer, so a build that can't be searched is rare; `spawn last-held`
(hidden, internal to the call) is asked only when nobody matches, and an older build refuses it.

A finished spawn the `wake` setting (or `--wake`) allows is woken instead of refused:
`lib/message/wake.py` runs `spawn --continue … --bg` as a subprocess **as the spawn's recorded
owner**: `_owner_env` swaps the sender's spawn and chat IDs for the owner's, so the same command
that re-parents for a typed `--continue` leaves the parent as it was. A sender that became the
parent would cancel the spawn by finishing. What bounds the sender (sandbox, may-spawn, depth)
stays in the environment, so a wake grants nothing its sender couldn't start itself. Under the launch lock, `--continue` checks that
the current launch is still the one the sender chose to wake (`_MERIDIAN_WAKE_LAUNCH`).
A competing sender delivers to the new launch's socket and never starts a second one beside it.

A launch stops taking messages several seconds before its row says it finished, on every harness.
`_send_to_session` is therefore one loop: a socket that is missing, refuses connections or answers
`not_running` proves that nothing was sent, so it re-reads the row and tries again until the launch
ends (then it wakes the spawn or says why not) or 30 s pass. Only those three may be retried; any
other outcome after the first byte ends the loop. A wake first waits for the finished runner to
release the launch lock, or `--continue` would call the spawn still running. Nothing in
`lib/message/` may use `asyncio.to_thread`: Codex's sandbox denies the socket write that wakes
the loop, and the command hangs.

An ended session that isn't woken, a cold refusal, and a running session whose socket stays missing
or refusing for discovery (`no_route`) save the unsent text. For `no_route`, the commands are a resend (`message --prompt-file`)
and `--continue` (after ending the session so it keeps its address); for a running row
that moved chats (`not_running`) or is `cold`, the alternative is `--from`, never `--continue`, which refuses
a running spawn. During discovery, after 2 s, the CLI prints one wait line on stderr.
`_send_to_session` then asks `lib/message/successors.py` which sessions carried the work on, once,
from the outcome: for `not_running` the live ones or else where the work ended, for `cold` and a
woken spawn the live ones only. It is never asked before a delivery or for `no_route`.
A `/clear` is one of these successors; `retry.moved_to` repeats it for older machines, which read
nothing else.

The sending side keeps the text and renders the commands. A remote receiver only describes
the retry. The session-address handler buffers that JSON answer before printing it; inbox
and person addresses still use ordinary forwarding. A chat whose owner moved to another
chat must not be continued by the old owner's spawn ID.

The frame must remain message text so every harness receives it. Claude's
peer-message envelope carries `from` and `from-mode`, which Meridian does not
forge. A chat reference targets its live occupant: native `/resume` can move a
process into a chat started by another run. See
[session reference resolution](../../lib/ops/.context/CONTEXT.md).

[Bootstrap context](../../lib/bootstrap/.context/CONTEXT.md) describes state
preparation after classification.
