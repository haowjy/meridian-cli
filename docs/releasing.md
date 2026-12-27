# Releasing

meridian-cli releases are automatic from normal PR merges to `main`. The highest
`release:*` label across the unreleased PRs picks the bump and kind;
without a stable label, the release defaults to a prerelease (RC).

## What you do

1. Create/select your code directory (for example `git worktree add ../meridian-cli.worktrees/my-feature -b my-feature`), then start the work item with `meridian work start "my-feature" --task-dir ../meridian-cli.worktrees/my-feature` (or run `meridian work task-dir ../meridian-cli.worktrees/my-feature` after `work start`)
2. Open a PR using the PR template, with every section filled in. Check the body with
   `cargo xtask check-pr-body pr-body.md` before you open the PR (`--base <branch>` when it
   isn't into `main`); with no file it checks the branch's open PR. CI runs the same check.
3. Write the changelog entry in the PR body's `## Changelog` section (the
   template's first section). The section needs the `## Changelog` heading plus
   the `### ...` blocks; a bare block list is not a notes file.
   `check-pr-body` checks it too, with `scripts/changelog-notes.py`. CI
   validates it whenever the body or branch changes and dry-runs the release
   renderer; the release job renders it. Do not edit `CHANGELOG.md` — no PR does.
4. Set one release label. The bump tracks breakage, not size: a change that
   does not break existing behaviour is a patch, however much it adds.
   - `release:rc` for the default safe prerelease path
   - `release:patch` or `release:stable` for a stable patch release (the
     normal label for features and fixes that break nothing)
   - `release:minor` / `release:major` for a release that breaks existing
     behaviour, config, or on-disk state
   - `release:skip` for no release commit from this merge; its `## Changelog`
     notes are collected by the next release, automatic or manual
5. Before merging: CI is green, the regressions the change could cause are exercised
   on the real system (`/testing`), and the PR body is reread against the final diff,
   with evidence from the commit being merged. A big fix or refactor also has an
   independent review. The agent merges once these checks pass. The pre-push hook runs the
   fast gate, so push after the last review fix.
6. Merge the PR to `main`

A merged PR with no `release:*` label defaults to a prerelease (RC). Direct pushes
to `main` skip auto-release because there is no associated PR to inspect.

Put `release:skip` in the pushed head commit message to skip auto-release even
when a release label is present.

### Minor and major releases collect on a release branch

A merge to `main` labeled `release:minor` or `release:major` releases that bump, so a minor or
major change is assembled on `release/v<X>.<Y>.0` (`release/v<X>.0.0` for a major) and reaches
`main` in one merge with one set of upgrade notes. Every minor or major change made before it
ships joins that branch; patches still merge to `main` on their own.

1. Create the branch from `main` if it doesn't exist. Once the first part merges, open its PR to
   `main` with the release label and the combined changelog and upgrade notes. Open it ready for
   review: CI skips changelog checks on drafts. Its body follows the PR template like any PR: one
   Changes row per part PR and per fix made on the release branch, Examples and Design decisions
   for the release as a whole (point to the part PRs for detail), and the whole-release review
   and live checks under Verification.
2. Point each part's PR at the release branch, with no release label, and merge it yourself
   once CI passes and you have read its diff. A part gets no review of its own: the release
   is reviewed once, as a whole, so findings that span parts surface together and are fixed
   once. Copy its `## Changelog` into the release PR's: the release job reads only `main`'s
   first-parent history, so a part never renders on its own.
3. Once no part PR is open against the branch, give the whole release, against `main`, one
   review round: the review, fixes to its blocking findings, and one re-review of those fixes.
   Then run each part's live checks on the fixed branch. The release is complete when no
   blocking finding is open and the full gate passes. Tell Jimmy; he
   merges the release PR, and CI releases once.

A part another release depends on gets its own release; decide that when planning the work.

### Changes to on-disk state

A release that changes on-disk state (state or session file fields, index schema,
archive format, a one-time import or repair) must ship upgrade guidance. New state
that older builds ignore is still a patch; `release:minor` is for state changes an
older build cannot read:

- a `### Upgrade notes` block in the PR body's `## Changelog` section: what users must
  do or will notice, one line each, ending in an absolute link to the guide (the same
  text becomes a GitHub Release body, where relative links do not resolve);
- a section in [upgrading.md](upgrading.md) for that version: what changed and why,
  steps before and after installing, one-time imports and repairs and their output,
  data the harness or Meridian no longer keeps, and whether rollback works. Probe
  the rollback against a real previous release on a copy before writing it.

## Compatibility and versioning

Use these rules when changing a stored format, config key, hook name, CLI flag, or
JSON output field.

- **Deprecation window.** A removed or renamed config key, hook name, or CLI flag
  keeps working for one minor release and warns with its replacement; a JSON output
  field keeps working for one minor release and is announced under `### Deprecated`
  with its replacement. Either becomes an error, or is dropped, in the following
  minor release. Track the removal in the owning directory's `.context/TODO`.
- **State.** A new build reads anything an older build wrote: migrate on read and
  persist the migrated form on the next write. An older build that finds newer
  data refuses it loudly with a remedy (for example, quarantine a row or refuse
  a file); it never substitutes defaults. Idle state is the exception: its files
  are short-lived and expected to be absent, and refusing one after a mid-session
  upgrade would block idle handling, so an unknown idle format warns and behaves
  as absent. Rollback is supported only where that version's
  [upgrade note](upgrading.md) says it is.
- **When to version.** Version a format only when a different build can read it:
  another machine through a synced repository, a process that outlives an
  upgrade, or a separately installed component such as Mars or a harness
  extension. Store an integer in the data and check it against the reader's
  supported set. Semver is for software people install (`meridian`, `mars`, and
  package `requires-*`). Delete a version nothing reads.
- **Rebuildable indexes.** Put both the projection version and any independently
  versioned input format in the file name, then rebuild on a mismatch. Do not
  migrate a disposable projection in place.
- **Adding a version.** Stage versioning for an unversioned format: readers learn
  the field one release before writers emit it.
- **Dependent fields.** Readers keep unknown fields through rewrites, so a new
  field whose meaning depends on another field requires bumping `v`: an older
  build that changes the field it depends on would keep a stale value.
- **Labels.** Keep the release-label rules above. A deprecation that still accepts
  the old input is not itself a breaking change.

## What CI does

On every pull request, the `template` job in `.github/workflows/pr-body.yml` checks the body
against the PR template with `cargo xtask check-pr-body` whenever the body or branch changes. It
fails when a section is missing or unfilled, a Changes row is incomplete, a PR into `main` names no
spawns (or `Spawns: none — <reason>`), or a Quint model approved again has no
`Spec <name>: <why it still holds>` line. On a draft it prints the problems and passes.

On ready-for-review pull requests, the `changelog-section` job validates the
`## Changelog` section whenever the body or branch changes and fails when it is
missing or malformed. Drafts are skipped. The same step compares the branch's
`CHANGELOG.md` with the base branch's and `main`'s copies and fails when the PR adds content
under `## [Unreleased]` or a release heading (`## [X]`, including a second
`## [Unreleased]`) that neither carries; a typo fix inside a released section passes, and so
do the release headings a merge of `main` into a release branch brings. `CHANGELOG.md`
belongs to the release job, so no PR needs to touch it.

On push to `main`, `.github/workflows/release-on-merge.yml`:

- Matches the pushed commit to a merged PR targeting `main` by its
  `merge_commit_sha`. The PR's label decides whether to start a release and
  whether an existing RC may be promoted to stable. A merge commit titled
  `Merge pull request #N ...` with no matching PR fails the job; check the
  named PR and re-run the job rather than assuming it was released.
- Skips direct pushes and PRs labeled `release:skip`. A merged PR with no
  `release:*` label defaults to RC. A `release:skip` merge's notes are
  collected by the next release, automatic or manual.
- Uses the same lookup to collect the `## Changelog` section of every
  merged PR since the last release commit, including `release:skip` merges.
  Only the resulting tip of a rebase merge matches its PR, so its notes
  appear once. The walk fails above 200 commits rather than dropping entries.
- Reads labels from that same collection: `release:major` outranks `release:minor`,
  then `release:patch` / `release:stable`, then RC. Missing, unknown, RC and skip
  labels do not lower a stable bump elsewhere in the range. With no stable label,
  computes the next patch RC. Computes the version from git tags on the first
  build and every rebuild, so a cancelled queued run cannot lose its PR's bump
- Writes the version to every location in `meridian.dev.versions.LOCATIONS`
  (`src/meridian/__init__.py`, the `meridian-sync` pin in `pyproject.toml`, and the
  crate's `Cargo.toml` and `Cargo.lock`, where a release candidate is spelled `-rc.N`);
  the `meridian.dev.lints` run in preflight fails when they disagree
- Renders those sections together into `CHANGELOG.md` as `## [X.Y.Z] - YYYY-MM-DD` or `## [X.Y.Z-rc.N] - YYYY-MM-DD`
- Creates commit `release: vX.Y.Z` or `release: vX.Y.Z-rc.N`
- If `main` advances before the push, rebuilds the release on the new tip:
  re-collects notes and labels, reruns preflight, recomputes the version, renders
  the new range and commits again. A newly included minor/major PR raises the
  version before tagging. Each commit is built from its own range's collection;
  no independent re-render check compares mutable PR bodies before pushing, so
  a harmless body edit during the release window does not fail publication.
  It never rebases notes collected for an older range onto newer code. A newer
  release or rewritten history stops the run instead; re-run to resolve the
  release guard and version against that history. After three failed pushes,
  re-run the job, or the next release-enabled merge's run releases the range.
- Creates and pushes tag `vX.Y.Z` or `vX.Y.Z-rc.N`
- Dispatches `.github/workflows/release.yml` with the tag (`gh workflow run release.yml --ref main -f tag=vX.Y.Z`) for PyPI publish. The workflow's own token pushes the commit and tag, and GitHub starts no workflow from such a push, so there is no personal access token or `RELEASE_TOKEN` secret to expire

If a `## Changelog` section is missing or malformed, the release fails before
committing: the error names the PR, so edit that merged PR body and re-run the
failed job. If the failure is content under `## [Unreleased]` (an old branch's
entry), move that text into the merged PR body, remove it from `CHANGELOG.md`
with a direct push to `main` (direct pushes release nothing), then re-run the
failed job. Re-running the failed job stays idempotent through the
`Release-Trigger` guard and the script's duplicate-version check.

A re-run that finds the commit and tag already there dispatches nothing. If the tag
was pushed but `release.yml` never started (the dispatch step failed), start it by hand:

```bash
gh workflow run release.yml --ref main -f tag=vX.Y.Z
```

A range above the 200-commit cap fails in the collect step. An intermediate
auto-release re-enters the same range, so cut it with a manual release that
carries the notes itself instead:

```bash
scripts/manually-release.sh patch --no-collect --notes-file notes.md --push
```

`release.yml` builds the `meridian-sync` wheels (Linux x86_64 and arm64, macOS arm64 and
x86_64; each carries the `meridian-sync` and `meridian-mcp` programs) and sdist, validates meridian-cli's wheel and sdist with `--find-links` at the
`meridian-sync` wheel (the exact pin is not on PyPI yet), and publishes `meridian-sync` before
meridian-cli. `release.yml` is the only PyPI trusted publishing workflow identity. It runs on
`workflow_dispatch` with a `tag` input (what `release-on-merge.yml` uses) and on a
`v*` tag push (a manual or backfill tag), with the same provenance checks, including
that the tag's commit is reachable from `main`. Runs for one tag share a concurrency
group, so a dispatch and a tag push for the same tag run one after the other; the
second finds the files on PyPI and skips them. It also
creates the GitHub Release for the tag, using the released `## [X.Y.Z]` section
as the release body. Re-running the failed job skips artifacts PyPI already has
(`skip-existing`) and edits the existing release.

Both PyPI projects, `meridian-cli` and `meridian-sync`, need a trusted publisher with the same
four values: owner `haowjy`, repository `meridian-cli`, workflow `release.yml`, environment
`pypi`. The publish job mints one token per upload and PyPI scopes it to the projects of the
most specific matching publisher, so a project whose publisher says environment "(Any)" while
the other says `pypi` gets a token for the other project only and fails with `403 Invalid API
Token: OIDC scoped token is not valid for project`. A missing or mismatched publisher fails the
publish job after the tag and release commit are already on `main`; fix the publisher and
re-run the failed job.

A manual backfill tag on a commit from before `crates/meridian-sync` existed fails at
`sync-wheels`, so that path only works for commits that carry the crate.

A release candidate pins `meridian-sync` to a pre-release, so installing one needs uv 0.12 or
newer (older uv rejects the transitive pre-release unless `--prerelease=allow` is passed).
CI uses one uv version in every workflow for this reason.

The release workflow ignores its own `release: v...` commit so the auto-commit
does not recursively release again.

## Post-merge cleanup

```bash
scripts/prune-worktrees.sh --dry-run    # preview
scripts/prune-worktrees.sh --yes        # execute
```

## Backfill / direct-to-main

When commits land on `main` without a PR (direct push), auto-release is skipped —
there is no PR label to read. Use the manual release helper:

```bash
scripts/manually-release.sh patch --notes-file notes.md --push   # bump, commit, tag, and push
scripts/manually-release.sh patch --notes-file notes.md          # same but skip the push
```

Like the release workflow, the script collects the `## Changelog` sections of
merged PRs since the last `release: v` commit, so a `release:skip` merge or a
failed release run does not lose its notes. `--notes-file` is optional and adds
its contents after the collected ones; it must contain the `## Changelog`
heading plus the blocks (or one `None. <reason>` line), the same shape a PR body
carries. `--notes-file -` reads standard input.

Pass `--no-collect` to release from `--notes-file` alone, for a direct-push-only
range or an offline machine. Nothing is collected then, so the notes file must
carry every merged PR's section since the last release, including `release:skip`
merges. Collection needs an authenticated `gh`; when it fails the script stops
and names `--no-collect` rather than releasing without those notes.

The dry run comes first: it refuses a stale `## [Unreleased]` or a duplicate
version before anything is written. The script then bumps `__version__` and
proves the bump landed (a reformatted version line stops it with a clean tree),
runs the full gate, renders the notes into `CHANGELOG.md` under
`## [X.Y.Z] - YYYY-MM-DD`, commits `release: vX.Y.Z`, creates the annotated tag,
and optionally pushes.

`scripts/manually-release.sh tag-current` recreates the tag when a release
commit exists without one.

**`push.followTags=true` gotcha:** the repo has `push.followTags=true`, so a plain
`git push origin HEAD:main` also attempts to push any local `v*` tag, which the
pre-push hook blocks. If the script's internal push fails for this reason, push
the branch and tag separately:

```bash
git push --no-follow-tags origin HEAD:main   # push the release commit
git push --no-verify origin vX.Y.Z           # push the tag (bypasses local v* guard)
```

## Boundaries

- Do not edit the version in any `meridian.dev.versions.LOCATIONS` file — CI owns version bumps
- Do not edit `CHANGELOG.md` in a PR — the release job renders it from the merged PR body
- Do not create or push `v*` tags manually — CI owns tags. Do not add a personal token to the release workflows to make a push start `release.yml`; dispatch it
- The pre-push hook blocks direct `v*` tag pushes
