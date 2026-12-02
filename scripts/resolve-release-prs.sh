#!/usr/bin/env bash
# Write [{number, body, labels}] for PRs merged into main, in input commit order.
set -euo pipefail

if (( $# == 0 )); then
  echo '[]'
  exit 0
fi

commits="$(git show --no-walk=unsorted -s --format='%H%x09%ct%x09%P%x09%s' "$@" -- |
  awk -F '\t' '{
    pr = ""
    if ($3 ~ / / && match($4, /^Merge pull request #[0-9]+( |$)/)) {
      split(substr($4, 1, RLENGTH), subject, " ")
      pr = subject[4]
    }
    print $1 "\t" $2 "\t" pr
  }')"
oldest_commit="$(awk 'NR == 1 || $2 < oldest { oldest = $2 } END { print oldest }' <<<"${commits}")"

# Print the matching PRs on one page; return 1 once later pages are all older.
list_page() {
  local batch
  batch="$(gh api -H 'Accept: application/vnd.github+json' \
    "repos/{owner}/{repo}/pulls?state=closed&base=main&sort=updated&direction=desc&per_page=100&page=$1" |
    jq -ce --arg commits "${commits}" --argjson oldest "${oldest_commit}" '
      ($commits | split("\n") | map(split("\t")[0])) as $shas
      | {
          done: (length < 100 or (.[-1].updated_at | fromdateiso8601) < $oldest),
          candidates: [
            .[] | select(.merged_at != null and (.merge_commit_sha as $sha | $shas | index($sha) != null))
            | {merge_commit_sha, number, body: (.body // ""), labels: [.labels[]?.name]}
          ]
        }
    ')" || exit
  jq -c '.candidates[]' <<<"${batch}"
  [[ "$(jq -r '.done' <<<"${batch}")" != true ]]
}

# The PR record is updated at merge time; GitHub's commit-to-PR index can lag.
# Paging is by offset over updated_at, so a PR updated mid-walk moves to page 1
# and can slip past the pages already read: read page 1 again at the end.
list_candidates() {
  local page=1
  while list_page "${page}"; do
    page=$((page + 1))
  done
  if (( page > 1 )); then
    list_page 1 || true
  fi
}

candidates="$(list_candidates)"
jq -s --arg commits "${commits}" '
  (unique_by(.number) | group_by(.merge_commit_sha)
    | map({key: .[0].merge_commit_sha, value: .}) | from_entries) as $by_sha
  | [ $commits | split("\n")[] | split("\t") | .[0] as $sha
      | ($by_sha[$sha] // []) as $matches
      | if ($matches | length) > 1 then
          error("Multiple merged PRs match \($sha): \($matches | map(.number) | join(", ")). Refusing to guess.")
        elif ($matches | length) == 1 then
          $matches[0] | del(.merge_commit_sha)
        elif .[2] != "" then
          error("No merged PR targeting main matches \($sha) (PR \(.[2])). Re-run the release job or backfill manually.")
        else
          empty
        end
    ]
' <<<"${candidates}"
