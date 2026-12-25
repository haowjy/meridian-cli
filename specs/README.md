# Rust worker contract model

This model checks Step 2 before the wire is implemented. Run it from the
repository root with Quint 0.35.1:

```sh
npx --yes @informalsystems/quint typecheck specs/worker_scenarios.qnt
npx --yes @informalsystems/quint test specs/worker_scenarios.qnt --max-samples=1
npx --yes @informalsystems/quint run specs/worker_protocol.qnt \
  --invariant=safety --max-samples=10000 --max-steps=40
```

Use `--init=initRunning --step=runningStep` to start the search in an
open turn, or `--init=initOwed --step=owedStep` to start with an owed
report. The seeded states are reachable prefixes of the scenario tests.

- `worker_protocol.qnt`: the daemon journal, socket, worker log and lock,
  native process, cancel coverage, answers and prompt outcomes.
- `worker_engine.qnt`: message and turn events interpreted by both log
  writer and log reader.
- `worker_delivery.qnt`: debt, delivery and keyed wait consumption.
- `worker_scenarios.qnt`: exact interleavings, including explicit
  counterexample witnesses for weaker policies.

In the checked policy, durable delivery reservation precedes socket handoff,
headless reports request their own turn, and cancellation acceptance does not
make its report ready. These are model assumptions, not a frozen protocol. The
required-event witness deliberately leaves final-read versus physical cleanup
unresolved. Simulations check safety for bounded histories, not liveness or
the OS/filesystem implementation.
