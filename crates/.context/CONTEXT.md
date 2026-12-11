# The Rust workspace

The repo root is a virtual Cargo workspace (`members = ["crates/*"]`) beside the Python
package's `pyproject.toml`. Two products live here:

- `meridian-sync`: the autosync binary, shipped as its own maturin wheel and pinned by
  the Python package. Its release rules are in its `AGENTS.md`.
- The Rust Meridian, step 1 of the rewrite: `meridian-hold`, `meridian-harness` and
  `meridian` (binary `meridian-next`). It is installed beside Python under its own name
  and home (`MERIDIAN_NEXT_HOME`, default `~/.meridian-next`; sockets in
  `/tmp/meridian-next-<uid>/`) and reads or writes none of Python's state. It is not
  in the wheel. The design it builds is in the docs repo under
  `work/rust-rewrite/design/`.

## Which process owns what

| Process | Owns | Never |
|---|---|---|
| `meridian-next` (CLI) | client-side startup coordination via `start.lock`, request retries and rendering | writes thread state |
| `meridian-next daemon` | every journal, report and input file; the per-user `daemon.lock`; recovery at start | holds a harness's pipes; launches with its own environment |
| `meridian-hold` | one harness process: its stdin and stdout, its group, its exit, and the run log, which is also its lock | parses what the harness says; signals a process it did not create |
| the harness | the conversation, in its own store, resumable without Meridian | |

The crate pages hold each part's rules and the test or spec that checks each one:
[holder](../meridian-hold/.context/CONTEXT.md), [Claude adapter](../meridian-harness/.context/CONTEXT.md),
[daemon](../meridian/.context/CONTEXT.md). The Quint models of the rules are in
[`specs/`](../../specs/).

## Layout, and where it came from

- **The root at the repo root, not a subdirectory.** uv and ruff keep `Cargo.toml` next to
  `pyproject.toml`; Codex's `codex-rs/` exists because its root belongs to pnpm, and
  costs `--manifest-path` on every call. rust-analyzer only finds a `Cargo.toml` at the
  folder root or one level down, which `crates/meridian-sync` alone did not satisfy.
- **Flat `crates/`, directory name = crate name**: uv, ruff, Zed, herdr; matklad's
  "Large Rust workspaces", which ruff cites.
- **`meridian-hold` has no `[dependencies]`**: std plus a few hand-declared OS calls,
  checked in CI by `cargo tree -p meridian-hold`. It is a separate binary, not a module
  of the daemon (herdr links its holder into a tokio crate, which is what this avoids).
  It gets its own size profile.
- **The daemon uses tokio's current-thread runtime**, as herdr and uv do; one writer of
  state needs waits, not parallelism. No SQLite yet (step 2).
- **Shared versions in `[workspace.dependencies]`, only for crates two members use**;
  lints from `[workspace.lints]`; one `Cargo.lock` at the root, which the version
  tooling (`src/meridian/dev/versions.py`) also rewrites for `meridian-sync`.
- **Rejected**: a `codex-rs/`-style second root; nesting crates; uv's pedantic clippy set
  (the gate stays `clippy -D warnings`, as `meridian-sync` had); cargo-deny, nextest and
  an MSRV job until the dependency set or test time asks for them.

## Platforms

Linux and macOS are built and tested (the kill matrix runs on both). Windows is best
effort: every crate compiles for `x86_64-pc-windows-gnu` (a CI check), and the holder
and daemon refuse to launch there until their `platform` modules gain a Windows half
(suspended creation, a job object, byte-range locks, a local socket).

## Gate

`cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D
warnings`, `cargo test --locked --workspace`. CI also builds with `crash-points` and
runs the deterministic kill matrix on Linux (job `rust-crash-matrix`). The full-disk
cases, macOS and the paid live Claude cases run by hand, as
`crates/meridian/.context/CONTEXT.md` says.
