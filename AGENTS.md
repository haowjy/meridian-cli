# meridian-cli

Meridian lets agents in Claude Code, Codex, OpenCode and Pi spawn each other.
It launches, tracks and reports; orchestration belongs in agent prompts, not here.

## Who It's For

- **The person running agents.** They use several harnesses, kill and restart things,
  and come back to sessions days later. They must be able to drop Meridian at any time
  and keep working in their harnesses.
- **The agent calling `meridian`.** It can't ask what a flag means: it reads `-h` and
  the output, and scripts parse the JSON.

## Engineering

This codebase is yours: how it's built is your call, and you'll keep building on it.
Product decisions are Jimmy's.

**Choose the simpler system, not the smaller change.** When a case doesn't fit, change the
design so it does instead of adding a branch, flag or special case. Judge a choice by the
code it leaves: a bigger change, or more deletion, is the right one when less is left to
understand. Fix structural debt in the same PR, whatever its size; a found fix too large for
the PR gets its own PR now.

**Fix the root cause.** Gather the problems a probe, a review or Jimmy finds, trace each to
its cause, and fix the cause: no guard, retry or special case where the problem showed up.
Several problems often share one cause. A rare edge case with no fix at its cause can be left
as it is.

## Design Constraints

- A session Meridian starts stays a native session in the harness's own store, resumable
  without Meridian: the user can drop Meridian at any time and lose nothing.
- Meridian gets killed mid-write all the time: every write is atomic, every read survives
  a half-written file, and recovery runs at startup.
- A new build reads what older builds wrote. A flag, config key, hook name or JSON field
  keeps working for one minor release after it's deprecated.
- Meridian signals only processes it verified as its own, never starts cancelled work and
  never widens a workspace.
- Secrets, a session's transcript and turn text the user excluded never reach a session
  that wasn't meant to see them.
- Harness specifics stay in `lib/harness/`. A new harness is one adapter plus
  registration and a new command is one module; a change that has to touch ten files
  means the abstraction is wrong, so fix the abstraction.
- State lives under `~/.meridian/` as files; SQLite may index them but is never the only
  copy. A project's repo-local `.meridian/` is never created.
- Linux and macOS are supported. The Rust build also runs on Windows, where a feature may be
  missing if it says so, and a person may be asked for permission more often. Python's Windows
  branches stay untested; add no new ones. Resolve the OS home with `get_home_path()`;
  `get_user_home()` is Meridian's state directory (`~/.meridian`), not the OS home.
- Core operations work without git.
- Comments only for what the code can't show and a wrong edit would break silently;
  no decision IDs.

How the code keeps the first five today, what checks them and where it falls short:
[.context/design-constraints.md](.context/design-constraints.md).

## Commands

Use `uv`, never `pip` or raw `python`.

```bash
uv sync --extra dev                              # install
uv run pytest-llm                                # default test gate, stops at first failure
uv run pytest tests/                             # full automated suite
uv run ruff check . && uv run ruff format .      # lint, format
uv run --extra dev python -m pyright --warnings  # types: 0 errors, 0 warnings
uv run python -m meridian.dev.lints              # source-tree rules
tools/atlas check docs/atlas/atlas.config.mjs   # the system atlas
cargo xtask check          # the five below
cargo xtask check-layers   # Rust crates: dependencies, purity, layers (xtask/src/layers.rs)
cargo xtask check-clients  # Meridian's plugins in other CLIs, in a stand-in (needs Node)
cargo xtask check-context  # Rust guides: links, and names the branch removed
cargo xtask check-specs    # Quint models against the Rust code they describe (specs/README.md)
cargo xtask check-pr-body  # the branch's open PR, or a body file, against the PR template
```

The full automated suite skips `live` tests, which use real harness credentials and
may incur model cost. To opt in, pass `--live` or set `MERIDIAN_LIVE_TESTS=1`.

Pyright (and so the pre-push hook) and the Pi run tests need `node` on `PATH`. Without it
pyright can't install its runtime and `test_pi_run_boundary.py` fails; an agent's shell may
not load the node a person's login shell has.

[docs/atlas/](docs/atlas/README.md) maps the system as released: what runs where, the code,
the data on disk, and Mars and meridian-comms around Meridian. Each state machine has a
`.context/state-machines.md` beside its code, indexed in
[.context/state-machines/index.md](.context/state-machines/index.md). A change that moves,
adds or removes something they name, or changes a machine's transitions, updates them in the
same commit.

## Shared Checkout

Other agents and Jimmy work here at the same time. Leave changes you didn't make, even
ones that look wrong, and report them. Change branches only in a worktree
(`../meridian-cli.worktrees/<name>`, passed to spawns as `--task-dir`).

Each area's `AGENTS.md` holds the rules that guard it; read it before changing that
area. `meridian mars sync` rewrites `.claude/`, `.codex/`, `.opencode/` and
`.pi/`: change agents and skills at their source in `../prompts/<package>`
(`../prompts/AGENTS.md`).

## Docs

**User docs teach the task.** Each page under `docs/` (outside `docs/atlas/` and
`docs/releasing.md`) shows how to do what a reader came to do, with a working example, and says
why they would do it that way. A reference row listing a key is not enough on its own. A change
in behavior updates the doc that teaches it, in the same change. `-h` footers and warnings point
at a page and heading; `meridian.dev.lints` fails when a heading they name is renamed. The wheel
leaves out `docs/atlas/` and `docs/releasing.md` (`pyproject.toml`).

## Merging and Releasing

A fix restores intended behavior; changing what users are meant to see is a feature.
A change that doesn't affect what Meridian does when it runs (docs, comments,
`AGENTS.md`) goes straight to `main`. Everything else goes through a PR, which you
merge yourself once it meets the checks in [docs/releasing.md](docs/releasing.md). A change
that crosses a boundary others depend on (CLI commands, flags or output, a config or
profile format, files under `~/.meridian/`, the harness adapter seam, the Mars package
contract) needs Jimmy's approval before it starts. Adding a field to JSON output doesn't count,
since readers ignore fields they don't know; renaming or removing one, or changing what it
means, does. Before opening a PR or merging, read
[docs/releasing.md](docs/releasing.md).

Patch changes merge to `main` once the checks pass. A minor or major change collects on its
release branch; you decide when the release is complete, and Jimmy merges it.
