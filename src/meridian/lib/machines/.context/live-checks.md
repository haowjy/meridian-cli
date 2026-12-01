# Live-checking a machine call

Unit tests don't cross SSH, so a change to the call, `machine run` or anything that
forwards needs a run between two real machines. Run the branch on both sides without
touching either machine's installed Meridian or its real `~/.meridian`: Jimmy and other
agents use them while you test, and an unreleased build can write state an installed build
can't read. General rules for scratch runs: the KB's `codebase/verifying-changes.md`.

## The far machine (M)

Put everything under `/tmp/<your spawn ID>/` on M:

- Copy the branch's `src/meridian` there.
- Make a venv from the installed tool's Python (`~/.local/share/uv/tools/meridian-cli/bin/python`)
  and add a `.pth` that lists the copied source first, then the installed tool's
  site-packages. Use a `.pth`, not `PYTHONPATH`: `machine run` drops `PYTHONPATH`, and a
  command that re-enters under `-C <project>` would fall back to the installed code.
- Give the venv a `meridian` console script, and a wrapper that sets
  `MERIDIAN_HOME=/tmp/<id>/home` and runs it. Link `mars` and `meridian-sync` from the
  install rather than copying them.
- Copy M's `~/.meridian/machine.json`, `machines.json` and `machine/path` into the scratch
  home. The ID in `machine.json` must match what the near side saved, or the call is
  refused as the wrong machine; without `machine/path` no harness is found.
- For a Pi launch, build the extension bundles from the branch (`npm run build:extensions`);
  bundles copied from an installed build test the old extension.

## The near machine

Use a scratch `MERIDIAN_HOME` holding `machines.json`, `machine.json`, and
`cache/machines/<M's ID>.json` containing `{"path": "<the far wrapper>"}`. That cache decides
which `meridian` the call starts on M, so pointing it at M's installed `meridian` instead is
how to check the refusal of an older far side.

Run every near command under `env -i` with `HOME`, `TERM` and a `PATH` that has the
branch's `meridian` first and `node`. Without `env -i`, your own session's variables go with
the command: the call carries your session's limits, and terminal mode never starts. Run
interactive checks in a private tmux server (`tmux -L <id>`). Give the scratch project the
same committed project ID on every machine, so `--project` and an unnamed project can find it.

`--version` prints the installed package's version on both sides, whatever source runs.
Confirm the overlay by checking a behaviour only the branch has.

## Who can run it

The `prober` profile may not spawn: `meridian spawn` and `meridian inbox` refuse it, so a
prober can check `doctor`, refusals and error texts but not a launch, a message, `spawn wait`
or a dropped connection. Coders may not push, spawn or message either. A check of those
paths runs in the lead's session or in an agent whose profile may spawn.

On M, run Meridian only through the wrapper. `ssh -t M meridian …` against the real home
records SSH's bare `PATH` as the person's (#1185), and every later command sent to M finds
no harness until someone types `meridian machine name` in a login shell there.

Remove `/tmp/<id>` on every machine when done.
