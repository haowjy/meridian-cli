# Rust worker contract model

`worker_protocol.spec.json` ties the model to the Rust it describes. It names the functions and
types of the engine's core and the daemon's state, and records a hash of each and of the model.
`check-specs` fails when either changed since, comments and formatting aside, and runs the model:

```sh
cargo xtask check-specs --all      # what CI runs; without --all, only models the branch touches
cargo xtask spec-approve worker_protocol --no-verify
```

When it fails, compare the model with the code and change the one that is wrong. Only then approve:
that records that you compared them. Without `--no-verify` the approval also checks every history of
the first few steps with Apalache, which takes minutes and needs Java; so does `check-specs --verify`.

The engine's tests replay histories that this model made. After a change to the model, make them again
(`crates/meridian-engine/tests/fixtures/README.md`), or they go on testing the old one.

This model checks Step 2 before the wire is implemented. To run it by hand, from the
repository root with Quint 0.35.1:

```sh
npx --yes @informalsystems/quint typecheck specs/worker_scenarios.qnt
npx --yes @informalsystems/quint test specs/worker_scenarios.qnt --max-samples=1
npx --yes @informalsystems/quint run specs/worker_protocol.qnt \
  --invariant=safety --max-samples=10000 --max-steps=40
```

Use `--init=initRunning --step=runningStep` to start the search in an
open execution, or `--init=initOwed --step=owedStep` to start with an owed
report. The seeded states are reachable prefixes of the scenario tests.

- `worker_protocol.qnt`: the daemon journal, socket, worker log and lock,
  native process, cancel coverage, answers and assignment outcomes.
- `worker_engine.qnt`: message and execution events interpreted by both log
  writer and log reader.
- `worker_delivery.qnt`: debt, delivery and keyed wait consumption.
- `worker_scenarios.qnt`: exact interleavings, including regressions for D48.

D48 makes the journaled delivery intent the reservation, numbers its
command in the same append, and gives headless push reports
`may_join = false`. This bit says whether the message can join a running
execution, not whether later messages can join the one it starts. Only the
frozen events decide an outcome, so a reader skips one it doesn't know, in
the middle of an execution too. A report whose fate is unknown twice releases the
parent's assignment at that moment and shows as one that may not have arrived
until someone reads it. A cancelled report becomes ready only after final log
reconciliation; physical cancellation can complete first.

Simulations check safety for bounded histories, not liveness or the
OS/filesystem implementation.
