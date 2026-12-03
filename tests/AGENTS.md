# Testing

## Test tiers

- Default gate: `uv run pytest-llm` runs `testpaths` from `pyproject.toml` and stops at the first failure.
- Full automated suite: `uv run pytest tests/` or `tests/smoke/scripts/extended.sh`
  adds `tests/extended/`, all integration tests, and any pytest modules under
  `tests/smoke/` and `tests/e2e/`.
- Cheap executable smoke: `tests/smoke/scripts/cli.sh` runs a local CLI workflow
  with disposable state and no network or model calls.
- Live tests: select the test path and pass `--live` or set `MERIDIAN_LIVE_TESTS=1`
  to allow real harness credentials and model calls. Automation skips these by default.

## Where a test goes

A test lives in the lowest tier that can check its contract:

- `unit/`: pure decisions as tables of cases; no I/O, threads or real time.
- `contract/`: wire and disk formats against recorded fixtures, without the real binary.
- `integration/`: one real boundary called in-process: the state store on a real
  filesystem, an adapter on a recorded native store, a command through the in-process
  CLI runner.
- `platform/` and `extended/platform/`: what only exists across processes: signals,
  process groups, cross-process locks, the agy watcher.
- `smoke/`: the real CLI end to end.

## Test design

Prefer smoke tests over unit tests; a smoke test or probe that calls a model uses a
cheap one. Keep no new test the user didn't ask for
(`/testing`). A test you keep or propose protects a hard-to-reach pure core, a named
regression at its real seam, or an external contract. Reuse existing
coverage and remove weaker duplicates.

Make flaky tests deterministic or delete them; do not hide them with retries,
longer timeouts or load-dependent skips. Before deleting one, verify that another
test catches the behavior.

No test waits on real time to decide its result. Production code that waits takes a
`Clock` (`src/meridian/lib/core/clock.py`), defaulting to the real one; a test passes
`tests/support/fakes.py::FakeClock` and calls `advance`. Wait for an event instead of
sleeping: a step-handled callback, a byte a fake process writes to a pipe, or
`tests/support/process_observation.py::until`. Wait for one before asserting that
something did not happen, or the assertion passes without checking anything. A test's
timeout is only a hang guard: use `process_observation.HANG_GUARD`, which a passing run
never reaches.

Before deleting, merging or moving tests, run
`uv run --extra dev python -m meridian.dev.coverage_diff` and restore each lost check it
reports; its `-h` explains the verdicts and what it can't see.

Source-tree structural checks belong in `src/meridian/dev/lints.py`, not tests.

Run a finite CLI command (no exec, detach or background repair) through
`tests/support/cli.py::run_meridian_in_process`. Start a real interpreter only where
the process is the contract: one row per JSON envelope, stdin, environment or
startup. Tests that run the real CLI need a fake harness executable on `PATH`: Mars
checks harness installation even for dry runs. Upgrade fixtures must come from a
real older build (`uvx --isolated`), not the current build. Control-socket
isolation must cross interpreter boundaries; a parent fixture's patch does not.
After `importlib.reload()`, reference classes through the live module: reload
creates new class objects, so a previously imported class can break `isinstance`
and `pytest.raises` checks on the same worker.

[.context/CONTEXT.md](.context/CONTEXT.md) covers runtime adapter gates and fake fidelity.
