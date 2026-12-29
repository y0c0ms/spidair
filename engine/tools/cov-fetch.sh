#!/usr/bin/env bash
# cov-fetch.sh <n>: puts the coverage profile of share n of this GitHub run in $COV_DIR/share-n (gate.sh's coverage step, share 1; ci.yml).
# The shares run at the same time, so the file may still be on its way: it is asked for every 10 s, until the job of that share has failed or 25
# minutes have passed (in a release run the job's name starts with the calling job's). Needs GH_TOKEN with actions: read.
set -euo pipefail
n=$1; dir="$COV_DIR/share-$n"; mkdir -p "$dir"; said="$COV_DIR/gh.err"
for _ in $(seq 150); do
  if gh run download "$GITHUB_RUN_ID" -R "$GITHUB_REPOSITORY" -n "cov-share-$n" -D "$dir" 2>"$said" && [ -s "$dir/share.profdata" ]; then exit 0; fi
  failed=$(gh api "repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/jobs?per_page=100" \
    --jq ".jobs[] | select((.name | contains(\"test (linux\")) and (.name | contains(\"share $n of\")) and .status == \"completed\" and .conclusion != \"success\") | .name" 2>>"$said" || true)
  if [ -n "$failed" ]; then echo "share $n failed: $failed" >&2; exit 1; fi
  sleep 10
done
echo "the profile of share $n did not come within 25 minutes; gh said last: $(tail -c 500 "$said")" >&2; exit 1
