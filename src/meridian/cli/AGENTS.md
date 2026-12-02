# CLI startup

Give each real subcommand an exact `COMMAND_CATALOG` descriptor. Longest-prefix
fallback otherwise makes a missing `spawn` subcommand inherit the parent's
bootstrap and telemetry policy.

Keep handler imports local and command implementations out of `app_tree.py`:
selective registration depends on importing only the requested group. Normalize
argv before classification, including fork and continue forms.

For `-C` to another project, clear project-scoped inherited environment for the
whole invocation; attribution from the source project cannot cross that boundary.
`GlobalOptions.caller` keeps the displaced caller for attribution and authorization
without putting it back in the environment. Commands that authorize against local
ownership set `authorizes_caller` in the catalog; session callers cannot forward them.
A claimed ID reaches another project without `-C`, so nothing clears the caller's variables
for a command that only reads, waits on or signals it: code that keys state by the caller
goes through `lib/state/caller.py`, never `os.environ`, and a launch into another project
(`--continue`) re-runs under `-C` in `project_reentry.py`. So does a command another machine
sent with no `-C` or `--project` whose descriptor `needs_project` (the default; set `_never` by hand, or an
`Unless` over the arguments such as `--global`, which the refusal names): its current directory is that machine's home, so
it runs in the project its `Target` IDs' claims name, else the one checkout of the caller's
`here_project` held here. Without either it is refused before bootstrap, whose errors are
swallowed. A `joins_work` launch whose caller resolved a task folder outside its main
checkout needs a typed `--task-dir` on the receiving machine; reads do not. A `-C` that names no directory fails.

`--project <id>` is `-C` with the folder `project_identity.find_project_root` finds, resolved
in `main` only after `forward_or_parse` returns a parse (so on the machine that runs the
command, and never for help). `GlobalOptions` keeps two facts apart:

- `project_named`: the user named the project. Read by the refusal of a machine call with no
  project (`_run_in_named_project`), `--continue` re-entry (`project_reentry.py`), `locate`'s
  choice between a claimed ID and an older one with the same number (`project_named_scope`,
  `unclaimed_hint` in `lib/ops/locate.py`), `spawn ack` and the hooks commands.
- `project_root`: the root to install (`chdir`, `MERIDIAN_PROJECT_DIR`).

`-C`, and `--project` naming a folder other than the current project, set both, so the
environment is cleared as for any `-C` to another project. `--project` naming the current
project sets only `project_named`: nothing moves, the environment is kept, and relative paths
resolve from where the user is.

A command that prints a JSON error of its own for failures raised before its handler
(`idle`, `message`) names the shape in its catalog descriptor's `startup_error`; `main`
asks the catalog, never the command name. A reply line that sends a message includes
the address followed by any project-selection options.

Any command may run on another machine. `main` calls `machine_forward.forward_or_parse` once,
right after global options and the `--` split and before `mars`, `-C`'s `chdir`, re-entry,
bootstrap, autosync and repairs: it uses the shared command resolution without running the handler, reads `--machine`
and the values of `Target`-marked parameters (`params.py`), and either sends the raw argv
there and exits, or returns the parse. Nothing is prepared here for a command that runs
there. A `Target` parameter can also use `ForwardInHandler` for addresses that need
a result processed on the sender's side: startup resolves the machine and runs the handler
here, before local bootstrap or `-C`. Mark a parameter `Target` only when its
reference says where the command runs; a reference the command reads while it runs here
(`spawn --from`, `inbox offer`'s session) stays plain, and asks the other machine for what it
needs (`lib/machines/ask.py`). Mark `Stdin` the parameters whose `-` reads
stdin. Mark caller-authored files with `Carried.PROMPT`, `Carried.REASON` or
`Carried.REFERENCES`; the shared marker declares the parameter name and reference rules.
Handlers pass that same marker to `caller.read_parameter_text`, never a parameter-name
string or a receiver-local path open in a v3 machine call. References
prefer the receiver's own path, then its matching context, then an absolute-path copy.
Relative reference values are the receiver's only. `--prompt-var KEY=@file` cannot cross.
The command-tree lint calls `dispatch.register_all_commands`, including nested reports,
and checks exact catalog coverage and markers on textual parameters only.
A new descriptor sets `effect="none"` only when no form of it changes anything (a
`_read_*` class says what startup prepares, not what the command does), `repeat` when
repeating a lost call needs other advice. Set `converses` only for a command that exchanges
stdin bytes after the handshake (`serve`). Outside terminal mode, ordinary forwarded
commands get empty stdin unless a `Stdin` parameter is `-`. Terminal mode depends on the
caller's terminal and session variables, never on which command it is.

Session browse returns a re-entry decision; the handler execs it only after the
full-screen app closes. Build help profiles per invocation rather than mutating
shared `App` objects.

[.context/CONTEXT.md](.context/CONTEXT.md) describes the startup pipeline.
