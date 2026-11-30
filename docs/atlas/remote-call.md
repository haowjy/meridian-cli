# A call to another machine

- View: a request's path

One command sent to a saved machine, for example `meridian message jimyao-minibox/c2041 "..."`
from a session on `homebox`. No link stays open between machines: each call is one `ssh`
connection. The command line it runs is always the same three words, and the command, its text
and who is calling travel as one JSON line on stdin, after the other side says it is ready.

```mermaid
flowchart LR
  caller["session on homebox<br/><small>chat c20391</small>"]:::client
  cli["meridian on homebox<br/><small>call_machine, the only way to call</small>"]:::module
  saved["machines.json<br/><small>the entry: ssh target and ID</small>"]:::files
  cache["path cache<br/><small>where meridian is over there</small>"]:::files
  ssh["ssh<br/><small>BatchMode, no terminal, new each call</small>"]:::external
  run["meridian machine run<br/><small>on minibox</small>"]:::module
  child["the command<br/><small>a child with a stripped environment</small>"]:::module
  target["session c2041<br/><small>gets the framed message</small>"]:::client
  caller -->|"1. message jimyao-minibox/c2041"| cli
  cli -->|"2. finds the target"| saved
  cli -->|"3. finds the binary's path"| cache
  cli -->|"4. <path> machine run"| ssh
  ssh -->|"5. starts it as the user"| run
  run -.->|"6. ready line: ID, name, version"| cli
  cli -->|"7. the request, one JSON line"| run
  run -->|"8. runs it"| child
  child -->|"9. delivers through the control socket"| target
  run -.->|"10. one result line: exit code, output"| cli
  %% at caller 0 0
  %% at cli 330 0
  %% at ssh 660 0
  %% at run 990 0
  %% at child 1320 0
  %% at saved 165 170
  %% at cache 495 170
  %% at target 1320 170
```

## caller

The sending session. Who it is (machine ID, chat ID, project, and its `kind` from its record)
goes in the request, so the receiver can say who wrote, how to answer, and whether it may
change the inbox. Its limits go too: every variable `env_registry` marks a caller limit (its
spawn depth, its `max_depth` and its caller boundary).

- Kind: client

## cli

`call.call_machine` returns one of three answers. `NotSent` means no ready line came, so nothing
was sent and a repeat is safe (`unreachable`, `auth`, `host_key`). `Unanswered` means the
request went out and no whole result came back: a command whose catalog descriptor has
`effect="none"` reports `unreachable`, any other `maybe_delivered` with what to check before
repeating it. `Answered` carries the exit code, stdout and stderr, which reach the caller
unchanged, stderr first. It never sends twice by itself.

- Kind: module
- Paths: `src/meridian/lib/machines/call.py`, `src/meridian/lib/machines/ssh.py`, `src/meridian/lib/machines/results.py`, `src/meridian/lib/machines/ask.py`, `src/meridian/cli/machine_forward.py`

Time limits are kept together in `call.py`: 15 s for the ready line, an hour for a command sent
there, 30 s for a read a command here needs to go on, 70 s for a message such a command sends on.

## saved

The machine's entry in `~/.meridian/machines.json`. The ready line's ID must match the saved one.
The same ID under a new name rewrites the entry, and a different ID stops the call.

- Kind: files
- Paths: `src/meridian/lib/state/saved_machines.py`

## cache

`~/.meridian/cache/machines/<machine id>.json`: the path of `meridian` there and its version. A
non-interactive SSH login gets a short `PATH`, so the binary is found once and remembered. When
the cached path runs no Meridian (`ssh` exits, not 255, before a ready line), it is found again
once. Only a path of plain characters (`SAFE_PATH_RE`) goes on the command line.

- Kind: files
- Paths: `src/meridian/lib/machines/discover.py`

## ssh

The OpenSSH client. `BatchMode=yes`, so it never asks for a password, and `-T`, so a long request
line passes whole. An exit of 255 before the ready line is reported by `ssh.not_connected`, which
also tells a caller in its harness's sandbox that it is `sandboxed`. Meridian keeps no
connection open. A user who wants reuse sets `ControlMaster` in `~/.ssh/config`.

- Kind: external
- Keys: the user's SSH keys and `~/.ssh/config`, which Meridian never touches.

## run

`meridian machine run`, the receiving end. Nothing the user typed is on its command line. It
checks the request's version (1 or 2; the caller sends 2), the caller's block and its limits,
and that the caller's machine ID isn't its own (a copied home). It runs any command; the
child's `_MERIDIAN_MACHINE_CALL` makes `call_machine` refuse forwarding again. Only an
in-process `ask_machine` read may call once from there; its caller block says `inside_call`,
so its receiver cannot call again. `machine run` itself refuses to run under the marker,
or in any Meridian session (`has_session_env`), where the
request would be a local process's word: over SSH the environment has none. An older build
that reads only version 1, or has no `machine run`, fails before the request is sent, and the
caller says to update Meridian there.

- Kind: module
- Paths: `src/meridian/cli/machine_run.py`

## child

The command runs as a child with only selected variables kept, plus the caller's limits; the
caller boundary gets this machine's PID namespace. Its `PATH` starts with a directory holding
only `meridian`, then the `PATH` recorded from the last `meridian` a person typed in a terminal
here (`~/.meridian/machine/path`), else SSH's. With no `-C` or `--project`, a command that needs
a project (`spawn`, `work list`, `config show` and the others whose catalog descriptor's
`needs_project` says so) runs in the project that issued its spawn or chat ID, which the ID's
claim records, or is refused with kind `usage`. `machine run` ends the child's process group at
the request's limit, or when stdin closes, and still answers.

- Kind: module

## target

The receiving session. The message arrives framed with the sender (`jimyao-homebox/c20391`) and a
reply address, which works when homebox is in minibox's own saved list. The reply's options come
after the address, so the line still begins `meridian message`, which a harness sandbox lets
out.

- Kind: client
- Paths: `src/meridian/lib/message/reply.py`
