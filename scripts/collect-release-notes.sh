#!/usr/bin/env bash
# Collect the merged PR bodies a release must render, as one JSON array.
set -euo pipefail

usage() {
  cat <<'USAGE'
Usage: scripts/collect-release-notes.sh OUT.json [--trigger-sha SHA] [--head REF]

Write [{"number": N, "body": "...", "labels": ["release:patch"]}] for every merged
PR targeting main on the first-parent commits at REF (default HEAD) since the last "release: v" commit,
oldest first. Use --head HEAD^ to check a release commit's input range.

Only the commit that updated main matches a rebase-merged PR. The trigger
commit's PR is appended when the walk does not already carry it, which is
what a stable promotion after an RC needs. Ordinary direct pushes do not
add notes. More than 200 commits fails instead of dropping notes: an
intermediate auto-release re-enters the same range, so the escape is a manual
release that carries its notes itself:

  scripts/manually-release.sh patch --no-collect --notes-file PATH

Needs an authenticated `gh` (GH_TOKEN in CI). Both the release workflow and
scripts/manually-release.sh call this, so the walk exists once.
USAGE
}

CAP=200

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

output=""
trigger_sha=""
head="HEAD"
while [[ $# -gt 0 ]]; do
  case "$1" in
    --head)
      [[ $# -ge 2 ]] || die "--head requires a commit reference"
      head="$2"
      shift 2
      ;;
    --trigger-sha)
      [[ $# -ge 2 ]] || die "--trigger-sha requires a commit SHA"
      trigger_sha="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    -*)
      die "unknown argument: $1"
      ;;
    *)
      [[ -z "${output}" ]] || die "unexpected argument: $1"
      output="$1"
      shift
      ;;
  esac
done
[[ -n "${output}" ]] || { usage >&2; exit 1; }

if ! head="$(git rev-parse --verify --quiet "${head}^{commit}")"; then
  die "cannot read --head; run this script inside a repository with that commit"
fi
# Match the subject, not the whole message: a merged PR body can contain a line
# that starts with "release: v", and `git log --grep` would anchor on it.
last_release=""
while IFS=$'\t' read -r commit_hash commit_subject; do
  if [[ "${commit_subject}" == "release: v"* ]]; then
    last_release="${commit_hash}"
    break
  fi
done < <(git log --first-parent --format=$'%H\t%s' "${head}")
if [[ -n "${last_release}" ]]; then
  walk_range="${last_release}..${head}"
else
  walk_range="${head}"
fi

# Oldest first, so the renderer's order is the merge order.
walk_commits=()
while IFS=$'\t' read -r commit_hash commit_subject; do
  [[ -n "${commit_hash}" ]] || continue
  if [[ "${commit_subject}" == "release: v"* ]]; then
    printf 'skipped %s: release commit, excluded\n' "${commit_hash}"
    continue
  fi
  walk_commits+=("${commit_hash}")
done < <(git log --first-parent --reverse --format=$'%H\t%s' "${walk_range}")

if (( ${#walk_commits[@]} > CAP )); then
  die "${#walk_commits[@]} commits since the last release (${last_release:-repository start}) exceed the ${CAP}-commit cap; the walk fails rather than drop notes. Cut the range with a manual release that carries the notes itself: scripts/manually-release.sh patch --no-collect --notes-file PATH"
fi

if [[ -n "${trigger_sha}" ]]; then
  if ! git cat-file -e "${trigger_sha}^{commit}" 2>/dev/null; then
    die "--trigger-sha ${trigger_sha} is not a commit in this repository"
  fi
  # resolve-release-prs.sh reads commits through `git show`, which drops a
  # repeated SHA, so a trigger already in the walk is collected once.
  walk_commits+=("${trigger_sha}")
fi

work="$(mktemp "${output}.XXXXXX")"
trap 'rm -f "${work}"' EXIT
"$(dirname -- "$0")/resolve-release-prs.sh" "${walk_commits[@]}" >"${work}"

jq -r '.[] | "collected PR #\(.number)"' "${work}"
collected="$(jq 'length' "${work}")"
if (( collected == 0 )); then
  die "no merged PRs between ${last_release:-the repository start} and ${head}${trigger_sha:+, nor for trigger ${trigger_sha}}; nothing to render"
fi

mv "${work}" "${output}"
printf 'collected %s PR(s) into %s\n' "${collected}" "${output}"
