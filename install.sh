#!/bin/sh
# Install the onedp CLI from GitHub release binaries. No Rust or Cargo needed.
#
# Options (flags work with "sh -s --", or use the environment variable):
#   --version VERSION     ONEDP_VERSION       Install this release, e.g. v0.3.0 (default: newest release)
#   --dir DIR             ONEDP_INSTALL_DIR   Install directory (default: $HOME/.local/bin)
#   --skill               ONEDP_INSTALL_SKILL=1
#                                             Also install the agent skill for the same release
#                                             to $HOME/.agents/skills/onedp (ONEDP_SKILL_DIR changes it)
#   --help
#
# Pre-releases count as releases, because every onedp release so far is a pre-release.

set -eu

repo="data-and-agents/onedp"
api_url="${ONEDP_API_URL:-https://api.github.com/repos/$repo/releases}"
download_base="${ONEDP_DOWNLOAD_BASE:-https://github.com/$repo/releases/download}"

version="${ONEDP_VERSION:-}"
install_dir="${ONEDP_INSTALL_DIR:-$HOME/.local/bin}"
skill_dir="${ONEDP_SKILL_DIR:-$HOME/.agents/skills/onedp}"
with_skill=0
[ "${ONEDP_INSTALL_SKILL:-0}" = "1" ] && with_skill=1

say() { printf '%s\n' "$*"; }
die() { printf 'onedp install: %s\n' "$*" >&2; exit 1; }

usage() {
    say "Usage: install.sh [--version VERSION] [--dir DIR] [--skill]"
    say "  --version VERSION  install this release, e.g. v0.3.0 (default: newest release)"
    say "  --dir DIR          install directory (default: \$HOME/.local/bin)"
    say "  --skill            also install the agent skill for the same release"
}

while [ $# -gt 0 ]; do
    case "$1" in
        --version) [ $# -ge 2 ] || die "--version needs a value"; version="$2"; shift 2 ;;
        --version=*) version="${1#--version=}"; shift ;;
        --dir) [ $# -ge 2 ] || die "--dir needs a value"; install_dir="$2"; shift 2 ;;
        --dir=*) install_dir="${1#--dir=}"; shift ;;
        --skill) with_skill=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown option: $1 (see --help)" ;;
    esac
done

need() { command -v "$1" >/dev/null 2>&1 || die "required command not found: $1"; }
need curl
need tar
need mktemp

if command -v sha256sum >/dev/null 2>&1; then
    sha256() { sha256sum "$1" | cut -d ' ' -f 1; }
elif command -v shasum >/dev/null 2>&1; then
    sha256() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
else
    die "need sha256sum or shasum to verify downloads"
fi

fetch() {
    # Download $1 to $2 through a temporary name, so $2 is never left partial.
    curl -fsSL --retry 3 -o "$2.part" "$1" || die "download failed: $1"
    mv -f "$2.part" "$2"
}

os="$(uname -s)"
arch="$(uname -m)"
unsupported="Prebuilt binaries exist for Apple Silicon macOS and x86-64 Linux. Install from source with: cargo install onedp --locked"
case "$os" in
    Darwin)
        case "$arch" in
            arm64|aarch64) target="aarch64-apple-darwin" ;;
            *) die "unsupported platform: macOS $arch. $unsupported" ;;
        esac ;;
    Linux)
        case "$arch" in
            x86_64|amd64) target="x86_64-unknown-linux-musl" ;;
            *) die "unsupported platform: Linux $arch. $unsupported" ;;
        esac ;;
    *) die "unsupported platform: $os $arch. $unsupported" ;;
esac

tmp="$(mktemp -d "${TMPDIR:-/tmp}/onedp-install.XXXXXX")"
staged=""
skill_staged=""
cleanup() {
    rm -rf "$tmp"
    if [ -n "$staged" ]; then rm -f "$staged"; fi
    if [ -n "$skill_staged" ]; then rm -f "$skill_staged"; fi
    return 0
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

version_re='^v[0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*$'

if [ -n "$version" ]; then
    case "$version" in v*) tag="$version" ;; *) tag="v$version" ;; esac
    printf '%s\n' "$tag" | grep -Eq "$version_re" || die "invalid version: $version"
else
    fetch "$api_url?per_page=100" "$tmp/releases.json"
    # GitHub lists releases newest first and hides drafts from anonymous callers.
    tag="$(tr ',' '\n' < "$tmp/releases.json" | sed -n 's/^[[:space:]]*"tag_name":[[:space:]]*"\([^"]*\)".*/\1/p' | grep -E "$version_re" | head -n 1 || true)"
    [ -n "$tag" ] || die "could not find a release at $api_url"
fi

archive="onedp-$tag-$target.tar.gz"
skill_archive="onedp-skill-$tag.tar.gz"
base="$download_base/$tag"

say "Installing onedp $tag ($target)"
fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS"

verify() {
    expected="$(awk -v n="$2" '$2 == n || $2 == "*" n { print $1 }' "$tmp/SHA256SUMS")"
    [ -n "$expected" ] || die "SHA256SUMS for $tag has no entry for $2"
    actual="$(sha256 "$1")"
    if [ "$expected" != "$actual" ]; then
        die "checksum mismatch for $2 (expected $expected, got $actual). Nothing was installed."
    fi
    say "Verified SHA256 of $2"
}

# Fetch and validate every requested artifact before replacing anything.
fetch "$base/$archive" "$tmp/$archive"
verify "$tmp/$archive" "$archive"

mkdir "$tmp/unpack"
tar -xzf "$tmp/$archive" -C "$tmp/unpack" onedp || die "could not extract onedp from $archive. Nothing was installed."
if [ ! -f "$tmp/unpack/onedp" ] || [ -L "$tmp/unpack/onedp" ]; then
    die "archive $archive has no onedp binary. Nothing was installed."
fi
chmod 755 "$tmp/unpack/onedp"
binary_version="$("$tmp/unpack/onedp" --version 2>/dev/null)" || die "$archive does not contain a working onedp binary for this platform. Nothing was installed."
[ "$binary_version" = "onedp ${tag#v}" ] || die "$archive reports '$binary_version', expected 'onedp ${tag#v}'. Nothing was installed."

if [ "$with_skill" = 1 ]; then
    fetch "$base/$skill_archive" "$tmp/$skill_archive"
    verify "$tmp/$skill_archive" "$skill_archive"
    mkdir "$tmp/skill"
    tar -xzf "$tmp/$skill_archive" -C "$tmp/skill" onedp/SKILL.md || die "could not extract SKILL.md from $skill_archive. Nothing was installed."
    new_skill="$tmp/skill/onedp/SKILL.md"
    if [ ! -f "$new_skill" ] || [ -L "$new_skill" ] || [ ! -s "$new_skill" ]; then
        die "$skill_archive has no SKILL.md. Nothing was installed."
    fi
fi

# Both artifacts are verified. Stage every file next to its destination, then replace.
if [ "$with_skill" = 1 ]; then
    dest_skill="$skill_dir/SKILL.md"
    if [ ! -e "$dest_skill" ]; then
        mkdir -p "$skill_dir" || die "cannot create $skill_dir. Nothing was installed."
        skill_staged="$skill_dir/.SKILL.md.install.$$"
        cp "$new_skill" "$skill_staged" || die "cannot write to $skill_dir. Nothing was installed."
    fi
fi
mkdir -p "$install_dir" || die "cannot create $install_dir. Nothing was installed."
[ ! -d "$install_dir/onedp" ] || die "$install_dir/onedp is a directory. Nothing was installed."
staged="$install_dir/.onedp.install.$$"
cp "$tmp/unpack/onedp" "$staged" || die "cannot write to $install_dir. Nothing was installed."
chmod 755 "$staged"
mv -f "$staged" "$install_dir/onedp" || die "cannot replace $install_dir/onedp"
staged=""
say "Installed $binary_version to $install_dir/onedp"

case ":$PATH:" in
    *":$install_dir:"*) ;;
    *) say "Add $install_dir to PATH, for example: export PATH=\"$install_dir:\$PATH\"" ;;
esac

if [ "$with_skill" = 1 ]; then
    if [ -z "$skill_staged" ]; then
        if cmp -s "$new_skill" "$dest_skill"; then
            say "Agent skill already up to date at $dest_skill"
        else
            say "Agent skill at $dest_skill differs from $tag. Left it unchanged; compare it with $base/$skill_archive before replacing it."
        fi
    else
        mv -f "$skill_staged" "$dest_skill" || die "cannot write to $dest_skill. onedp was installed, the skill was not."
        skill_staged=""
        say "Installed agent skill to $dest_skill"
    fi
fi
