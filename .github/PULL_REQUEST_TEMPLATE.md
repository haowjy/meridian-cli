<!-- Describe the PR's final state, not how it got there. A reader should learn,
     in this order: what changes for users, why, what it looks like in use,
     what it costs and risks, and how we know it works.

     Write for a reader who knows nothing about this area. Explain each term in
     a few words the first time it appears, and link what you refer to
     (issues, PRs, docs, code) instead of assuming the reader remembers it. Say
     each thing once, in the section that owns it.

     Every ## section is required, and the PR-body check fails when one is
     missing or unfilled. When a section doesn't apply, keep the heading and
     write "None." with the reason. Add ### subheadings freely, except inside
     Changelog, whose ### headings CI validates. -->

## Changelog

<!-- CI validates this section; the release job renders it into CHANGELOG.md
     under the new version heading and uses it as the GitHub Release body. Do
     not edit CHANGELOG.md in this PR. Use `### Upgrade notes`, `### Added`,
     `### Changed`, `### Deprecated`, `### Removed`, `### Fixed`, or
     `### Security` blocks with `- ` bullets (continuation lines are fine), one
     bullet per change a user or developer will notice, in the terms of whoever
     feels it. A refactor, test, docs or tooling change nobody can notice
     replaces the whole section with one line: `None. <reason>`.
     Write one line per upgrade note, ending in an absolute link to the guide
     section: `- ... See [what changed](https://github.com/haowjy/meridian-cli/blob/main/docs/upgrading.md#anchor).`
     The guide carries the detail; the changelog entry links to it. Absolute
     links resolve in both the PR body and the GitHub Release body. -->

### Fixed
- <what a user now sees that was broken before>

## Why

<!-- The problem or opportunity and who it hurts or helps, with before-state
     evidence when it exists: failing output, timings, a reproduction. Then
     what must be true after merge, and the longer-term direction when this PR
     is one step of it. Link the issues it fixes ("Fixes #N"). -->

## Examples

<!-- Walk through each behavior change as a user or a calling agent meets it,
     one ### block per change, in Changelog order. Each block gives:
     - Setup: main or this branch, the harness, and the scratch runtime
       (`MERIDIAN_HOME`, a temp project); never a real runtime.
     - Steps: the commands, as run.
     - Output: Before and After, trimmed to the lines that show the change, with
       placeholders for scratch paths and IDs. After only for a new capability.
     - Expect: one sentence naming the difference.
     A change with no command-line path (an internal fix, a race) still shows
     the command it runs through, or says so and gives the test command plus
     the edit that makes it fail. -->

### <behavior change>

1. Setup: ...
2. Steps:

```console
$ meridian <command>
```

3. Expect: main `<output>`. This branch `<output>`.

## Benchmarks

<!-- Every command or workflow whose speed this PR could change: startup, a
     spawn launch, `spawn wait`, session reads, `mars sync`. State the machine,
     workload, build commits and method (runs, warm or cold, statistic) once
     above the table, and give a range when runs vary. A count of file reads or
     subprocesses read from the code is not a timing; label it as such. A path
     that got slower doesn't block the merge, but say below the table why the
     cost is worth it, and the reviewer checks that reason. Write "None." with
     why performance is unaffected when nothing on such a path changed. -->

<machine · workload · method>

| Command | Before | After | Change |
|---|---:|---:|---:|
| `<command>` | <N> ms | <N> ms | <±N%> |

## Design decisions

<!-- The decisions that shaped the change, each aimed at an underlying problem
     rather than its symptom. For each: what was wrong, what this PR decides,
     and what it rules out. Give the reason, not who said it.
     Write "None." when the change involves no design choice. -->

1. **<decision>.** <the problem>. <what this PR decides>. Ruled out: <alternative and why>.

## Changes

<!-- Every part of the PR: each change a reviewer could ask "why is this here?"
     about, including fixes found along the way and anything added during
     review. A change missing from this table should not be in the diff.
     Fill every cell of a part's row ("-" when it has none).
     Line counts come from `git diff --numstat origin/main...HEAD` (or the
     PR's other base), excluding generated files (lockfiles, built Pi extension
     bundles); parts sharing a file are approximate, the total is exact. Below
     the table, explain how a part works only where the diff alone would not
     make it clear: which module now owns which decision, what seam is new,
     what was merged or deleted. -->

| # | Part | Why it's here | Key paths | Source | Tests | Docs |
|---|---|---|---|---|---|---|
| 1 | <part> | <reason> | `<path>` | +N / -N | +N / -N | +N / -N |
| | **Total (N files)** | | | **+N / -N** | **+N / -N** | **+N / -N** |

## Compatibility and risk

<!-- What changes for existing users, and where a reviewer's time pays off
     most. Write "None." with the reason for an item that doesn't apply.
     - Breaking or changed for users: CLI commands, flags and output, config
       keys, profile and hook formats, JSON fields renamed or removed. A
       deprecated one keeps working for one minor release.
     - State and upgrade: files under ~/.meridian/ and indexes, old shape to
       new, and how existing state upgrades.
     - Older builds on the same runtime: what a build without this change does
       with state this one writes, and the reverse.
     - Rollback: what reverting this PR leaves behind.
     - Where to look: the two or three riskiest files or behaviors. -->

- Breaking or changed for users:
- State and upgrade:
- Older builds on the same runtime:
- Rollback:
- Where to look:

## Verification

<!-- What you ran and what you saw, expected against observed.
     - Checked live: every behavior change run on the real system, on a
       scratch runtime. Passing unit tests don't show a change works.
     - Harnesses and models: name the harness and model each live run used.
       A change under src/meridian/lib/harness/, or to launch, resume or
       session reading, runs against each harness it touches for real
       (`--live` tests or a real spawn); a fake shows only the code under
       it. A change outside that can rely on the fakes.
     - Tests: each test added, changed or deleted, with the risk it protects
       or why deleting it is safe.
     - Not exercised: what you didn't run, and why.
     - Gates: the commands, in one line: `uv run pytest-llm` or the full
       suite, ruff, pyright, `meridian.dev.lints`, the atlas check, the Pi
       extension build and tests when it changed, and for Rust `cargo test`,
       clippy and `cargo xtask check`. Before you open the PR, run
       `cargo xtask check-pr-body <body.md>` (`--base <branch>` when the PR
       isn't into main); CI runs it on the PR.
     - When the diff changes code that a `specs/*.spec.json` describes, so that
       `cargo xtask spec-approve` recorded a new approval, add a line
       `Spec <name>: <why it still holds>`, where the name is the file's
       without `.spec.json`. -->

- Checked live:
- Harnesses and models:
- Tests:
- Not exercised:
- Gates:

## Deferred

<!-- Scope this PR leaves out, each with its tracking home: an issue for
     cross-cutting work, the nearest .context/TODO or .context/FUTURE for
     local work. Temporary code this PR ships names the trigger that removes
     it. Structural debt isn't deferred; AGENTS.md says to fix it in the same
     PR. Write "None." if nothing is. -->

- [ ] <deferred work>: <tracking home>

## References

<!-- The work item, design or plan this PR delivers (or "Direct maintenance."),
     related PRs and issues and how they relate, the AGENTS.md, .context/,
     docs/ or KB pages it updated (or why none needed it), what someone does
     right after merge, and every spawn whose work it carries.
     In the spawn table, give each spawn's Meridian ID (`p<digits>`), its agent
     profile, the model it actually ran on, and what it did, reviewed or
     verified, so a reader can tell which agents checked the change.
     `meridian spawn trace` lists the first three for the work item
     (`--checkout PATH` when it produced several PRs). Refresh the table after
     each review round. A PR into `main` needs at least one `p<digits>` row;
     when no spawn carried the work, replace the table with a line such as
     `Spawns: none — direct edit by owner.` -->

- Work item:
- Related:
- Docs updated:
- After merge:

| Spawn | Agent | Model | Role |
|---|---|---|---|
| <id> | <agent> | <model> | <what it did, and what it reviewed or verified> |

<!-- Release label: set one `release:*` label. The bump tracks breakage, not
     size (`docs/releasing.md`): `release:patch` / `release:stable` breaks
     nothing; `release:minor` / `release:major` break existing behaviour,
     config or state; `release:rc` cuts a prerelease; `release:skip` releases
     nothing. No label, or an unknown one, defaults to RC. A part PR into a
     release/vX.Y.0 branch takes no label. -->
