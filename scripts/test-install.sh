#!/bin/sh
# Regression tests for install.sh against the published v0.2.0 and v0.3.0 releases.
# Usage: sh scripts/test-install.sh [path/to/install.sh]
set -u

installer="$(cd "$(dirname "$0")/.." && pwd)/install.sh"
[ $# -ge 1 ] && installer="$1"
work="$(mktemp -d "${TMPDIR:-/tmp}/onedp-install-test.XXXXXX")"
trap 'chmod u+rwx "$work/home/.agents/skills/onedp" 2>/dev/null; rm -rf "$work"' EXIT
pass=0
fail=0

ok() { pass=$((pass + 1)); echo "ok   $1"; }
bad() { fail=$((fail + 1)); echo "FAIL $1"; }
check() { if [ "$1" = 0 ]; then ok "$2"; else bad "$2"; fi; }

mirror="$work/mirror"
mkdir -p "$mirror/api" "$mirror/dl/v0.2.0" "$mirror/dl/v0.3.0"
curl -fsSL https://api.github.com/repos/data-and-agents/onedp/releases -o "$mirror/api/releases.json" || { echo "cannot fetch release list"; exit 1; }
for v in v0.2.0 v0.3.0; do
    for a in "onedp-$v-x86_64-unknown-linux-musl.tar.gz" "onedp-skill-$v.tar.gz" SHA256SUMS; do
        curl -fsSL "https://github.com/data-and-agents/onedp/releases/download/$v/$a" -o "$mirror/dl/$v/$a" || { echo "cannot fetch $v/$a"; exit 1; }
    done
done

fresh_home() {
    rm -rf "${work:?}/home"
    mkdir -p "$work/home"
}

run() {
    HOME="$work/home" ONEDP_API_URL="file://$mirror/api/releases.json" ONEDP_DOWNLOAD_BASE="file://$mirror/dl" \
        sh "$installer" "$@" > "$work/out" 2> "$work/err"
}

bin="$work/home/.local/bin/onedp"
skill="$work/home/.agents/skills/onedp/SKILL.md"
cli030="$mirror/dl/v0.3.0/onedp-v0.3.0-x86_64-unknown-linux-musl.tar.gz"
skill030="$mirror/dl/v0.3.0/onedp-skill-v0.3.0.tar.gz"

case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) ;;
    *) echo "these tests expect x86-64 Linux"; exit 1 ;;
esac

# Newest release, including pre-releases.
fresh_home
run; rc=$?
[ $rc = 0 ] && [ "$("$bin" --version)" = "onedp 0.3.0" ] && grep -q "Installing onedp v0.3.0" "$work/out"; rc=$?
check "$rc" "installs newest release v0.3.0 (a pre-release)"

# Reinstall is idempotent.
run; rc=$?
[ $rc = 0 ] && [ "$("$bin" --version)" = "onedp 0.3.0" ]; rc=$?
check "$rc" "reinstall keeps v0.3.0"

# Pinned version.
run --version v0.2.0; rc=$?
[ $rc = 0 ] && [ "$("$bin" --version)" = "onedp 0.2.0" ]; rc=$?
check "$rc" "pinned --version v0.2.0"

run --version 0.3.0; rc=$?
[ $rc = 0 ] && [ "$("$bin" --version)" = "onedp 0.3.0" ]; rc=$?
check "$rc" "pinned --version 0.3.0 without the v"

run --version v9.9.9; rc=$?
[ $rc != 0 ] && [ "$("$bin" --version)" = "onedp 0.3.0" ]; rc=$?
check "$rc" "missing pinned version fails and keeps the installed CLI"

run --version '../x'; rc=$?
[ $rc != 0 ]; rc=$?
check "$rc" "invalid version is rejected"

# Bad CLI checksum leaves an existing CLI untouched.
cp "$bin" "$work/cli-before"
printf x >> "$cli030"
run; rc=$?
[ $rc != 0 ] && cmp -s "$bin" "$work/cli-before" && grep -q "checksum mismatch" "$work/err"; rc=$?
check "$rc" "bad CLI checksum fails and keeps the existing CLI"
curl -fsSL "https://github.com/data-and-agents/onedp/releases/download/v0.3.0/onedp-v0.3.0-x86_64-unknown-linux-musl.tar.gz" -o "$cli030"

# Truncated CLI archive.
head -c 1000000 "$cli030" > "$work/trunc" && cp "$work/trunc" "$cli030"
run; rc=$?
[ $rc != 0 ] && cmp -s "$bin" "$work/cli-before"; rc=$?
check "$rc" "truncated CLI archive fails and keeps the existing CLI"
curl -fsSL "https://github.com/data-and-agents/onedp/releases/download/v0.3.0/onedp-v0.3.0-x86_64-unknown-linux-musl.tar.gz" -o "$cli030"

# Regression: valid CLI archive, bad skill checksum, existing CLI from v0.2.0.
run --version v0.2.0
cp "$bin" "$work/cli-before"
printf x >> "$skill030"
run --skill; rc=$?
[ $rc != 0 ] && grep -q "checksum mismatch for onedp-skill-v0.3.0" "$work/err"; rc=$?
check "$rc" "bad skill checksum with --skill fails"
cmp -s "$bin" "$work/cli-before" && [ "$("$bin" --version)" = "onedp 0.2.0" ]; rc=$?
check "$rc" "bad skill checksum leaves the existing CLI bytes unchanged"
[ ! -e "$skill" ]; rc=$?
check "$rc" "bad skill checksum installs no skill"
grep -q "Nothing was installed" "$work/err"; rc=$?
check "$rc" "bad skill checksum reports that nothing was installed"

# Same failure on a fresh HOME installs nothing.
fresh_home
run --skill; rc=$?
[ $rc != 0 ] && [ ! -e "$bin" ] && [ ! -e "$skill" ]; rc=$?
check "$rc" "bad skill checksum on a fresh HOME installs neither CLI nor skill"
curl -fsSL "https://github.com/data-and-agents/onedp/releases/download/v0.3.0/onedp-skill-v0.3.0.tar.gz" -o "$skill030"

# Skill install, idempotent, and no overwrite of a differing skill.
run --skill; rc=$?
tar -xzOf "$skill030" onedp/SKILL.md | cmp -s - "$skill" && [ $rc = 0 ]; rc=$?
check "$rc" "--skill installs the skill from the same release"
run --skill; rc=$?
[ $rc = 0 ] && grep -q "already up to date" "$work/out"; rc=$?
check "$rc" "--skill again reports the skill is up to date"
echo "# local edit" >> "$skill"
cp "$skill" "$work/skill-edited"
run --skill; rc=$?
[ $rc = 0 ] && cmp -s "$skill" "$work/skill-edited" && grep -q "Left it unchanged" "$work/out"; rc=$?
check "$rc" "--skill leaves a differing existing skill unchanged"

# Unwritable skill directory with an existing older CLI.
fresh_home
run --version v0.2.0
cp "$bin" "$work/cli-before"
mkdir -p "$work/home/.agents/skills/onedp"
chmod 555 "$work/home/.agents/skills/onedp"
run --version v0.3.0 --skill; rc=$?
chmod 755 "$work/home/.agents/skills/onedp"
[ $rc != 0 ] && cmp -s "$bin" "$work/cli-before" && [ ! -e "$skill" ]; rc=$?
check "$rc" "unwritable skill directory fails and keeps the existing CLI bytes"
[ -z "$(find "$work/home" -name '.onedp.install.*' -o -name '.SKILL.md.install.*')" ] && grep -q "Nothing was installed" "$work/err"; rc=$?
check "$rc" "unwritable skill directory leaves no staging files and reports no install"

# No staging files left behind.
[ -z "$(find "$work/home" -name '.onedp.install.*' -o -name '.SKILL.md.install.*')" ]; rc=$?
check "$rc" "no staging files left behind"

# Unsupported platforms.
mkdir -p "$work/fakebin"
for p in "Linux aarch64" "Darwin x86_64" "FreeBSD amd64"; do
    os=${p% *}; arch=${p#* }
    printf '#!/bin/sh\ncase "$1" in -s) echo %s;; -m) echo %s;; esac\n' "$os" "$arch" > "$work/fakebin/uname"
    chmod +x "$work/fakebin/uname"
    HOME="$work/home" PATH="$work/fakebin:$PATH" sh "$installer" --dir "$work/unsup" > "$work/out" 2> "$work/err"; rc=$?
    [ $rc != 0 ] && [ ! -e "$work/unsup" ] && grep -q "unsupported platform" "$work/err"
    check $? "unsupported platform $p fails clearly"
done

echo "$pass passed, $fail failed"
[ "$fail" = 0 ]
