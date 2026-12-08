#!/bin/sh
# Stubbed checks for scripts/wait-for-ci.sh. No network. No real gh API.
set -eu

root=$(cd -- "$(dirname "$0")/.." && pwd)
script="$root/scripts/wait-for-ci.sh"
failed=0

pass() {
    printf 'ok - %s\n' "$1"
}

fail() {
    printf 'not ok - %s\n' "$1" >&2
    failed=$((failed + 1))
}

assert_eq() {
    if [ "$2" = "$3" ]; then
        pass "$1"
    else
        fail "$1 (expected '$2', got '$3')"
    fi
}

assert_contains() {
    case "$3" in
        *"$2"*) pass "$1" ;;
        *) fail "$1 (missing '$2')" ;;
    esac
}

make_bin() {
    dir=$1
    mkdir -p "$dir"
    cat >"$dir/gh-success" <<'EOF'
#!/bin/sh
# Emulate gh run list ... --jq output (fields string, not JSON).
printf '%s\n' '42 completed success'
EOF
    cat >"$dir/gh-fail" <<'EOF'
#!/bin/sh
echo 'gh: HTTP 403: Resource not accessible' >&2
exit 1
EOF
    cat >"$dir/gh-ci-fail" <<'EOF'
#!/bin/sh
printf '%s\n' '7 completed failure'
EOF
    chmod +x "$dir/gh-success" "$dir/gh-fail" "$dir/gh-ci-fail"
    ln -sf gh-success "$dir/gh"
}

tmpdir=$(mktemp -d)
trap 'rm -rf "$tmpdir"' EXIT
bin_dir="$tmpdir/bin"
make_bin "$bin_dir"

# --- usage without commit exits 2 ---
status=0
out=$(env PATH="/usr/bin:/bin" "$script" 2>&1) || status=$?
assert_eq "usage exit 2" "2" "$status"
assert_contains "usage message" "usage:" "$out"

# --- gh API failure exits 1 and prints stderr ---
fail_bin="$tmpdir/failbin"
mkdir -p "$fail_bin"
cp "$bin_dir/gh-fail" "$fail_bin/gh"
chmod +x "$fail_bin/gh"
status=0
out=$(env PATH="$fail_bin:$PATH" "$script" deadbeef 2>&1) || status=$?
assert_eq "gh failure exit 1" "1" "$status"
assert_contains "gh failure stderr" "HTTP 403" "$out"

# --- completed failure exits 1 ---
ci_fail_bin="$tmpdir/cifailbin"
mkdir -p "$ci_fail_bin"
cp "$bin_dir/gh-ci-fail" "$ci_fail_bin/gh"
chmod +x "$ci_fail_bin/gh"
status=0
out=$(env PATH="$ci_fail_bin:$PATH" "$script" badc0de 2>&1) || status=$?
assert_eq "ci failure exit 1" "1" "$status"
assert_contains "ci failure message" "did not succeed" "$out"

# --- completed success exits 0 ---
status=0
out=$(env PATH="$bin_dir:$PATH" "$script" cafebabe 2>&1) || status=$?
assert_eq "ci success exit 0" "0" "$status"
assert_contains "success message" "CI succeeded" "$out"

if [ "$failed" -ne 0 ]; then
    echo "$failed check(s) failed" >&2
    exit 1
fi
echo "all checks passed"