# Workflow Release Model

## Normal CI

`meridian-ci.yml` runs on pull requests, pushes to `main`, manual dispatch and a
nightly schedule.

- PRs get a non-blocking release-label warning.
- `pr-body.yml` validates the PR body's `## Changelog` section on open, edit,
  synchronize, reopen, ready-for-review and label changes, and fails the PR when it is missing
  or malformed. Drafts are skipped (the integration PR opens as a draft). Each run
  reads the PR's current body and labels from the API, so the workflow has no
  concurrency group: runs that fire together all finish instead of one showing as
  cancelled. The
  same step compares `CHANGELOG.md` with the base branch's copy, so a PR that
  adds content under `## [Unreleased]` or a release heading (`## [X]`) fails
  before merge; `CHANGELOG.md` belongs to the release job.
- `pr-body.yml`'s `template` job runs `cargo xtask check-pr-body` on the PR body: every
  section of the PR template filled in, the Changes and References tables complete, the spawns
  named on a PR to `main`, and a reason for each Quint model approved again. A draft's problems
  are printed without failing the job.
- `pr-body.yml`'s `release-branch` job, which runs on drafts too, fails a PR to `main`
  labeled `release:minor` or `release:major` unless it comes from a `release/*` branch:
  those labels cut a release on merge, so only a release branch's PR carries them.
- Routine CI and the local pre-push hook run the same `scripts/preflight.sh fast`
  gate over default pytest paths, lint and typecheck; its 60-second budget is a
  warning target and never fails or stops the gate.
- PRs, manual dispatches and nightly schedules also run
  `scripts/preflight.sh full`, which builds extensions, runs every Python test
  and builds packages; releases use it too. The compatibility job remains
  dispatch/nightly only.
- `rust.yml` lints and tests `crates/meridian-engine`, `crates/meridian` and `xtask`
  on Linux, macOS and Windows. Its `checks` job runs `cargo xtask`: the crates' boundaries,
  the links and names in their guides, and the Quint models in `specs/` against the code
  they describe. It runs for pull requests that touch any of them. Its `[GATE <os>]` log lines record what each
  system did.
- Both gates clear inherited pytest selection filters. Focused developer test
  commands remain available separately.

## Auto-Release

`release-on-merge.yml` runs on every push to `main` (including merged PR commits),
and creates a release commit/tag for the triggering merge unless that PR is
labeled `release:skip`.

- `release:patch` or `release:stable` creates the next stable patch release.
- `release:minor` / `release:major` creates the next stable minor/major release.
- `release:rc` creates the next RC release (`vX.Y.Z-rc.N`).
- `release:skip` skips the release commit for this merge; its notes are still
  collected by the next release, automatic or manual.
- Across the collected range, major outranks minor, then patch/stable, then RC.
  Missing, unknown, RC and skip labels do not lower another PR's stable bump.
  Without a stable label, the range defaults to the next patch RC.
- Missing `release:*` label defaults to RC release.
- Direct pushes to `main` skip release because there is no PR label to inspect.
- `release:skip` in the pushed head commit message also skips release.
- The trigger and notes walk use the same lookup: list closed PRs targeting
  `main` in most recently updated order, then match merged PRs by
  `merge_commit_sha`. The list can match the merge before GitHub's
  commit-to-PR index catches up. The lookup stops once PR updates predate the
  oldest commit in the lookup.
- The workflow fails on API errors, conflicting matches, or a merge commit
  whose subject starts with `Merge pull request #N` but has no matching PR.
- The trigger's labels control skip and RC-to-stable promotion in the duplicate
  guard. The release bump and kind come from every PR in the collected range,
  including PRs whose queued runs were cancelled.
- Duplicate guard is release-kind aware: RC skips when this trigger already has RC or stable tag; stable skips only when a stable tag exists (so RC can still be promoted to stable).
- Release commits include `Release-Trigger: <trigger-sha>` in the commit body for exact trigger tracking.

When release is enabled, the workflow:

1. Collects the `## Changelog` section of every merged PR since the last release
   commit (including `release:skip` merges), with their labels, before preflight.
   Only the resulting tip of a rebase merge matches its PR, so its notes
   appear once. Direct pushes add no notes. Above 200 commits the walk fails
   instead of dropping entries. A range that large is cut with
   `scripts/manually-release.sh <version> --no-collect --notes-file PATH`, which
   does not walk.
2. Runs `scripts/preflight.sh full`.
3. Resolves the highest release label across that collection and computes the
   next version from git tags. Bumps `src/meridian/__init__.py` (`X.Y.Z` stable,
   `X.Y.ZrcN` for RC) and
   renders the collected sections into `CHANGELOG.md` under
   `## [X.Y.Z] - YYYY-MM-DD` (or the RC heading).
4. Commits `release: vX.Y.Z` or `release: vX.Y.Z-rc.N`.
   If the push loses a race to a newer merge, rebuilds on current `main`, collecting
   notes and labels for the expanded range, rerunning preflight and recomputing
   the version before rendering. A minor/major label added by the race raises the
   bump before tagging. There is no second render of mutable PR bodies to compare
   against the commit. It stops if a newer release landed or history was
   rewritten, so a re-run can resolve the release
   guard and version again. After three failed branch pushes, re-run the job or
   let the next release-enabled merge's run release the range.
5. Creates and pushes `vX.Y.Z` or `vX.Y.Z-rc.N`.
6. Dispatches `release.yml` with the tag. Pushes made with the workflow token start
   no workflow, so the dispatch (not the tag push) starts the publish; no
   `RELEASE_TOKEN` secret is involved.

`release-on-merge.yml` only creates release commits/tags. `release.yml` is the
only publish workflow identity, for both auto-release tags and manual backfill
tags. PyPI trusted publishing should be configured for `.github/workflows/release.yml`.

Reruns are idempotent by trigger marker:
- If the release tag already exists for the trigger, rerun does not recreate it.
- If the release commit exists but the expected tag is missing (partial success), rerun recreates/pushes the tag and dispatches `release.yml` for it.

## Manual Backfill

`release.yml` also runs on manual `v*` tag pushes, and on `workflow_dispatch` with a `tag` input.
Runs for one tag are serialized by a concurrency group, and PyPI uploads use `skip-existing`,
so a dispatch plus a tag push for the same tag publishes once.

Manual tags must point at a valid release commit (stable or RC):

- `src/meridian/__init__.py` matches the PyPI version form (`X.Y.Z` stable, `X.Y.ZrcN` for `X.Y.Z-rc.N` tags).
- `CHANGELOG.md` has the semver-tag release section (`## [X.Y.Z] - ...` or `## [X.Y.Z-rc.N] - ...`).
- Commit subject is `release: v<tag-version>`.
- The tagged commit is reachable from the default branch.

Use `scripts/manually-release.sh` for stable manual/backfill release commits. It
runs the same notes walk as the release workflow by default, so merged PRs
(including `release:skip` ones) are not lost. `--notes-file PATH` is optional
and adds a PR-body-style notes file with the `## Changelog` heading, the `### ...`
blocks, or one `None. <reason>` line; `-` reads stdin. `--no-collect` releases
from `--notes-file` alone, so the file must then carry every merged PR's section
since the last release, `release:skip` merges included. It dry-runs the render,
proves the version bump landed, runs the shared preflight, renders the notes,
creates the release commit, and tags the result.

`scripts/manually-release.sh` does **not** create RC release commits. Manual RC
backfill requires a pre-existing valid RC release commit and an RC tag push
(`vX.Y.Z-rc.N`) that satisfies `release.yml` provenance checks.
