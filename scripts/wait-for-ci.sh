#!/bin/sh
# Wait until ci.yml completes successfully for a commit, or exit nonzero.
#
# Usage: scripts/wait-for-ci.sh <commit-sha>
#
# Exits 0 when a completed CI run on the commit has conclusion success.
# Exits 1 on failure, cancellation, missing CI (after timeout), or timeout.
set -eu

sha=${1:-}
if [ -z "$sha" ]; then
    echo "usage: scripts/wait-for-ci.sh <commit-sha>" >&2
    exit 2
fi

command -v gh >/dev/null 2>&1 || {
    echo "gh not found" >&2
    exit 1
}

max_attempts=120
attempt=0

gh_run_list() {
    if [ -n "${GH_REPO:-}" ]; then
        gh run list --repo "$GH_REPO" "$@"
    else
        gh run list "$@"
    fi
}

while [ "$attempt" -lt "$max_attempts" ]; do
    gh_err=$(mktemp)
    if ! fields=$(
        gh_run_list --workflow=ci.yml --commit="$sha" --limit 1 \
            --json databaseId,status,conclusion \
            --jq '"\(.[0].databaseId // "") \(.[0].status // "") \(.[0].conclusion // "")"' 2>"$gh_err"
    ); then
        cat "$gh_err" >&2
        rm -f "$gh_err"
        exit 1
    fi
    rm -f "$gh_err"
  # shellcheck disable=SC2086
    set -- $fields
    run_id=${1:-}
    status=${2:-}
    conclusion=${3:-}

    if [ -n "$run_id" ] && [ "$status" = "completed" ]; then
        case "$conclusion" in
            success)
                echo "CI succeeded on $sha (run $run_id)"
                exit 0
                ;;
            *)
                echo "CI did not succeed on $sha: conclusion=${conclusion:-unknown} (run $run_id)" >&2
                exit 1
                ;;
        esac
    fi

    if [ -n "$run_id" ]; then
        echo "Waiting for CI on $sha (run $run_id, status=$status)..."
    else
        echo "Waiting for CI on $sha (no run registered yet)..."
    fi

    attempt=$((attempt + 1))
    sleep 10
done

echo "timed out waiting for successful CI on $sha" >&2
exit 1