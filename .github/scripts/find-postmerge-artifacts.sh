#!/usr/bin/env bash
set -euo pipefail

# Candidate retries reuse smoke-checked uploads from the current or original run.
# Other reuse requires a successful same-commit main build for the selected target.
case "${TARGET:?artifact target is required}" in
  aarch64-apple-darwin|x86_64-unknown-linux-musl) ;;
  *) echo 'Unsupported artifact target' >&2; exit 1 ;;
esac
case "${ARCHIVE_PREFIX:?candidate archive prefix is required}" in
  asm|sen) ;;
  *) echo 'Unsupported candidate archive prefix' >&2; exit 1 ;;
esac
repo_id=1311776648
sha="$(git rev-parse HEAD)"
artifact_name="${ARCHIVE_PREFIX}-dist-${TARGET}"

reuse_target_if_available() {
  local id=$1 artifacts available
  artifacts=$(gh api "repositories/$repo_id/actions/runs/$id/artifacts?per_page=100")
  available=$(jq -r --arg name "$artifact_name" '
    if (.artifacts | type) != "array" then error("Invalid artifacts response") else .artifacts end
    | map(select(.name == $name and .expired != true))
    | if length == 0 then false
      elif length == 1 and .[0].expired == false and (.[0].size_in_bytes | type == "number" and . > 0) then true
      else error("Invalid or duplicate target artifacts") end' <<<"$artifacts")
  if [[ "$available" == true ]]; then
    echo "Reusing target archives from run $id"
    echo 'reuse=true' >> "$GITHUB_OUTPUT"
    echo "run_id=$id" >> "$GITHUB_OUTPUT"
    exit 0
  fi
}

if [[ -n "${CANDIDATE_REF:-}" ]]; then
  [[ "$CANDIDATE_REF" =~ ^refs/heads/agent/release-([1-9][0-9]*)$ ]] || { echo 'Invalid candidate ref' >&2; exit 1; }
  candidate_run="${BASH_REMATCH[1]}"
  base=$(git rev-parse HEAD^)
  # Dispatch inputs are immutable on reruns, including which candidate is resumed.
  # Check this resume run before the original run to avoid rebuilding draft bytes.
  for id in "$GITHUB_RUN_ID" "$candidate_run"; do
    expected_base="$base"
    if [[ "$id" == "$GITHUB_RUN_ID" ]]; then expected_base="$GITHUB_SHA"; fi
    run=$(gh api "repositories/$repo_id/actions/runs/$id")
    jq -e --arg base "$expected_base" --argjson repo_id "$repo_id" '.head_sha == $base and .head_branch == "main" and .event == "workflow_dispatch" and .path == ".github/workflows/fork-rust-release.yml" and .repository.id == $repo_id and .head_repository.id == $repo_id' <<<"$run" >/dev/null
    reuse_target_if_available "$id"
    if [[ "$GITHUB_RUN_ID" == "$candidate_run" ]]; then break; fi
  done
  # GITHUB_TOKEN pushes do not start postmerge CI for the candidate branch.
  echo 'reuse=false' >> "$GITHUB_OUTPUT"
  exit 0
fi
if [[ "${GITHUB_REF:-}" == refs/tags/v* ]]; then
  run=$(gh api "repositories/$repo_id/actions/runs/$GITHUB_RUN_ID")
  jq -e --arg sha "$sha" --arg tag "${GITHUB_REF#refs/tags/}" --argjson repo_id "$repo_id" '.head_sha == $sha and .head_branch == $tag and (.event == "push" or .event == "workflow_dispatch") and .path == ".github/workflows/fork-rust-release.yml" and .repository.id == $repo_id and .head_repository.id == $repo_id' <<<"$run" >/dev/null
  reuse_target_if_available "$GITHUB_RUN_ID"
fi
absent_deadline=$((SECONDS + 300))
wait_seconds=11100
if [[ "$TARGET" == aarch64-apple-darwin ]]; then wait_seconds=9000; fi
deadline=$((SECONDS + wait_seconds))
while :; do
  runs=$(gh api -X GET "repositories/$repo_id/actions/workflows/postmerge-ci.yml/runs" -f head_sha="$sha" -f event=workflow_dispatch -f per_page=100)
  runs_for_commit=$(jq -c --arg sha "$sha" --argjson repo_id "$repo_id" '[.workflow_runs[] | select(.head_sha == $sha and .event == "workflow_dispatch" and .head_branch == "main" and .repository.id == $repo_id and .head_repository.id == $repo_id)] | sort_by(.created_at) | reverse' <<<"$runs")
  active=""
  while IFS= read -r run; do
    [[ -n "$run" ]] || continue
    id=$(jq -r .id <<<"$run")
    jobs=$(gh api "repositories/$repo_id/actions/runs/$id/jobs?per_page=100")
    target_jobs=$(jq -c --arg name "Release build $TARGET" '[.jobs[] | select(.name == $name)]' <<<"$jobs")
    if jq -e 'any(.[]; .status != "completed")' <<<"$target_jobs" >/dev/null ||
      [[ $(jq length <<<"$target_jobs") == 0 && $(jq -r .status <<<"$run") != completed ]]; then
      if [[ -z "$active" ]]; then active="$id"; fi
      continue
    fi
    jq -e 'any(.[]; .status == "completed" and .conclusion == "success")' <<<"$target_jobs" >/dev/null || continue
    reuse_target_if_available "$id"
  done < <(jq -c '.[]' <<<"$runs_for_commit")

  if [[ -z "$active" ]]; then
    if [[ $(jq length <<<"$runs_for_commit") -eq 0 && $SECONDS -lt $absent_deadline ]]; then
      echo "Waiting briefly for postmerge run at $sha to appear"
      sleep 30
      continue
    fi
    echo 'No usable postmerge archives; release will build.'
    echo 'reuse=false' >> "$GITHUB_OUTPUT"
    exit 0
  fi
  if (( SECONDS >= deadline )); then
    echo "Timed out waiting for postmerge run $active" >&2
    exit 1
  fi
  echo "Waiting for postmerge run $active"
  sleep 60
done
