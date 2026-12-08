#!/bin/sh
# Release cosmic-printers: bump versions, open a release PR, merge it after
# checks pass, then tag the merge commit.
#
# Usage:
#   scripts/release.sh [--dry-run] [--yes] [--skip-check] <major|minor|patch|X.Y.Z|vX.Y.Z>
#
# Branch protection on main requires a pull request. The script pushes
# release/X.Y.Z, waits for the PR checks, squash-merges, then pushes vX.Y.Z.
#
# Three values must match after the bump (see scripts/check-version.sh):
#   - git tag vX.Y.Z
#   - Cargo.toml version
#   - arch/PKGBUILD pkgver
#
# The tag push triggers .github/workflows/release-arch.yml, which publishes the
# GitHub Release and the Arch package. Do not push a v* tag only to test that.
set -eu

dry_run=0
assume_yes=0
skip_check=0
bump=

usage() {
    echo "usage: scripts/release.sh [--dry-run] [--yes] [--skip-check] <major|minor|patch|X.Y.Z|vX.Y.Z>" >&2
}

die() {
    echo "$*" >&2
    exit 1
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --dry-run) dry_run=1 ;;
        --yes|-y) assume_yes=1 ;;
        --skip-check) skip_check=1 ;;
        -h|--help)
            usage
            exit 0
            ;;
        -*)
            usage
            die "unknown option: $1"
            ;;
        *)
            if [ -n "$bump" ]; then
                usage
                die "unexpected argument: $1"
            fi
            bump=$1
            ;;
    esac
    shift
done

if [ -z "$bump" ]; then
    usage
    exit 2
fi

root=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
cd "$root"

if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    die "not inside a git repository"
fi

command -v cargo >/dev/null 2>&1 || die "cargo not found"
command -v just >/dev/null 2>&1 || die "just not found"
command -v gh >/dev/null 2>&1 || die "gh not found"

cargo_toml=Cargo.toml
pkgbuild=arch/PKGBUILD

current=$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$cargo_toml" | head -n 1)
[ -n "$current" ] || die "could not read version from $cargo_toml"

case "$current" in
    *.*.*) ;;
    *) die "current version is not X.Y.Z: $current" ;;
esac

IFS=. read -r cur_major cur_minor cur_patch <<EOF
$current
EOF

case "$bump" in
    major)
        next_major=$((cur_major + 1))
        next="${next_major}.0.0"
        ;;
    minor)
        next_minor=$((cur_minor + 1))
        next="${cur_major}.${next_minor}.0"
        ;;
    patch)
        next_patch=$((cur_patch + 1))
        next="${cur_major}.${cur_minor}.${next_patch}"
        ;;
    v[0-9]*.[0-9]*.[0-9]*|[0-9]*.[0-9]*.[0-9]*)
        next=${bump#v}
        case "$next" in
            [0-9]*.[0-9]*.[0-9]*)
                # Reject extra segments like 1.2.3.4
                case "$next" in
                    *.*.*.*) die "version must be X.Y.Z: $bump" ;;
                esac
                ;;
            *) die "version must be X.Y.Z: $bump" ;;
        esac
        ;;
    *)
        die "expected major, minor, patch, or X.Y.Z; got: $bump"
        ;;
esac

if [ "$next" = "$current" ]; then
    die "version is already $current"
fi

tag="v${next}"
branch="release/${next}"
pr_title="chore(release): ${next}"

echo "Release plan:"
echo "  current: $current"
echo "  next:    $next ($tag)"
echo "  branch:  $branch"
echo "  pr:      $pr_title (squash merge after CI)"
echo "  bump:    $cargo_toml, $pkgbuild (pkgrel=1), Cargo.lock"
echo "  tag:     $tag on the merged main commit"
if [ "$skip_check" -eq 1 ]; then
    echo "  check:   skipped locally; PR checks still run"
else
    echo "  check:   just check && just test, then PR checks"
fi

if [ "$dry_run" -eq 1 ]; then
    echo "dry run only; no changes made"
    exit 0
fi

gh auth status >/dev/null 2>&1 || die "gh is not authenticated"

current_branch=$(git branch --show-current)
[ "$current_branch" = "main" ] || die "must be on main (on $current_branch)"

if [ -n "$(git status --porcelain)" ]; then
    die "working tree is not clean"
fi

git fetch origin main --tags

if [ "$(git rev-parse HEAD)" != "$(git rev-parse origin/main)" ]; then
    die "main is not synced with origin/main; pull or push first"
fi

if git rev-parse "$tag" >/dev/null 2>&1; then
    die "local tag already exists: $tag"
fi

if git ls-remote --exit-code --tags origin "refs/tags/$tag" >/dev/null 2>&1; then
    die "remote tag already exists: $tag"
fi

if git show-ref --verify --quiet "refs/heads/$branch"; then
    die "local branch already exists: $branch"
fi

if git ls-remote --exit-code --heads origin "refs/heads/$branch" >/dev/null 2>&1; then
    die "remote branch already exists: $branch"
fi

existing_pr=$(gh pr list --head "$branch" --state open --json number --jq '.[0].number // empty')
[ -z "$existing_pr" ] || die "open pull request already exists: #$existing_pr"

if [ "$assume_yes" -ne 1 ]; then
    printf "Proceed? [y/N] "
    read -r answer
    case "$answer" in
        y|Y|yes|YES) ;;
        *) die "aborted" ;;
    esac
fi

git switch -c "$branch"

# Replace only the package version line (first ^version = in the crate manifest).
awk -v ver="$next" '
    BEGIN { done = 0 }
    !done && /^version = "/ {
        print "version = \"" ver "\""
        done = 1
        next
    }
    { print }
' "$cargo_toml" >"$cargo_toml.tmp"
mv "$cargo_toml.tmp" "$cargo_toml"

awk -v ver="$next" '
    /^pkgver=/ { print "pkgver=" ver; next }
    /^pkgrel=/ { print "pkgrel=1"; next }
    { print }
' "$pkgbuild" >"$pkgbuild.tmp"
mv "$pkgbuild.tmp" "$pkgbuild"

cargo update -p cosmic-printers --precise "$next"

scripts/check-version.sh "$tag"

if [ "$skip_check" -eq 0 ]; then
    just check
    just test
fi

git add "$cargo_toml" "$pkgbuild" Cargo.lock
git commit -m "chore(release): ${next}"

scripts/check-version.sh "$tag"

git push -u origin "$branch"

pr_body=$(cat <<EOF
Bump Cargo.toml, Cargo.lock, and arch/PKGBUILD to ${next}.

Merging this PR lets \`scripts/release.sh\` tag the merge commit and publish the Arch package.
EOF
)

pr_output=$(gh pr create \
    --base main \
    --head "$branch" \
    --title "$pr_title" \
    --body "$pr_body") || die "could not create pull request for $branch"
pr_url=$(printf '%s\n' "$pr_output" | tail -n 1)
pr=${pr_url##*/}
case "$pr" in
    ''|*[!0-9]*) die "could not read pull request number from: $pr_url" ;;
esac
echo "Opened pull request #$pr: $pr_url"

# Wait for the CI workflow itself, not just the first check in the rollup.
# Otherwise a fast external check could finish before CI registers.
echo "Waiting for CI..."
i=0
ci_run=
while [ "$i" -lt 60 ]; do
    ci_run=$(gh run list --workflow=ci.yml --branch "$branch" --event pull_request --limit 1 --json databaseId --jq '.[0].databaseId // empty')
    if [ -n "$ci_run" ]; then
        break
    fi
    i=$((i + 1))
    sleep 2
done
[ -n "$ci_run" ] || die "no CI run found for $branch"
if ! gh run watch "$ci_run" --exit-status; then
    die "CI failed for $branch; fix the branch and merge or close pull request #$pr before retrying"
fi

# The checks API can lag behind the workflow run. Wait for at least one check
# before asking gh to watch the full rollup.
i=0
check_count=0
while [ "$i" -lt 60 ]; do
    check_count=$(gh pr view "$pr" --json statusCheckRollup --jq '.statusCheckRollup | length' 2>/dev/null || echo 0)
    [ "$check_count" -gt 0 ] && break
    i=$((i + 1))
    sleep 2
done
[ "$check_count" -gt 0 ] || die "no checks reported for pull request #$pr"

if ! gh pr checks "$pr" --watch --fail-fast; then
    die "pull request #$pr checks failed; fix the branch and merge or close the PR before retrying"
fi

gh pr merge "$pr" --squash || die "could not merge pull request #$pr"

git fetch origin main
git switch main
git pull --ff-only origin main

scripts/check-version.sh "$tag"

merge_sha=$(git rev-parse HEAD)

# Delete the release branch before waiting on CI so a failed wait does not
# leave refs/heads/release/* on the remote under set -e.
if git show-ref --verify --quiet "refs/heads/$branch"; then
    git branch -D "$branch"
fi
if git ls-remote --exit-code --heads origin "refs/heads/$branch" >/dev/null 2>&1; then
    git push origin --delete "$branch"
fi

echo "Waiting for CI on main ($merge_sha) before tagging..."
scripts/wait-for-ci.sh "$merge_sha"

git tag -a "$tag" -m "$tag"
git push origin "$tag"

echo "Waiting for Release Arch package workflow..."
# Tag push can take a moment to appear in the Actions API.
i=0
run_id=
while [ "$i" -lt 30 ]; do
    run_id=$(gh run list --workflow=release-arch.yml --branch "$tag" --limit 1 --json databaseId --jq '.[0].databaseId // empty')
    if [ -n "$run_id" ]; then
        break
    fi
    i=$((i + 1))
    sleep 2
done

[ -n "$run_id" ] || die "no release-arch run found for $tag"

gh run watch "$run_id" --exit-status
gh release view "$tag"

echo "Released $tag"
echo "  https://github.com/drmaas/cosmic-printers/releases/tag/$tag"
