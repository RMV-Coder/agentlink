#!/bin/sh
# agentlink installer for macOS and Linux.
#
#   curl -fsSL https://github.com/RMV-Coder/agentlink/releases/latest/download/install.sh | sh
#
# Downloads the release archive for this machine, checks its SHA-256 and puts
# agentlink in ~/.local/bin. It does not register agentlink with Claude Code or
# Codex: run `agentlink install` afterwards for that.
#
# Options (environment variables):
#   AGENTLINK_VERSION      a tag such as v0.1.0 (default: the latest release)
#   AGENTLINK_INSTALL_DIR  where to put agentlink (default: ~/.local/bin)

set -eu

repo="RMV-Coder/agentlink"

fail() {
    echo "agentlink installer: $*" >&2
    exit 1
}

need() {
    command -v "$1" >/dev/null 2>&1 || fail "needs $1"
}

need curl
need tar
need uname

os=$(uname -s)
arch=$(uname -m)
case "$os/$arch" in
    Darwin/arm64 | Darwin/aarch64) target=aarch64-apple-darwin ;;
    Darwin/x86_64) target=x86_64-apple-darwin ;;
    Linux/x86_64 | Linux/amd64) target=x86_64-unknown-linux-gnu ;;
    *) fail "no build for $os/$arch; build from source with: cargo install --git https://github.com/$repo" ;;
esac

if [ -n "${AGENTLINK_VERSION:-}" ]; then
    version=$AGENTLINK_VERSION
else
    version=$(curl -fsSL -H "User-Agent: agentlink-installer" "https://api.github.com/repos/$repo/releases/latest" |
        sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)
    [ -n "$version" ] || fail "couldn't find the latest release"
fi

dir=${AGENTLINK_INSTALL_DIR:-"$HOME/.local/bin"}
name="agentlink-$version-$target"
base="https://github.com/$repo/releases/download/$version"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM

echo "Downloading agentlink $version ($target)..."
curl -fsSL -o "$tmp/$name.tar.gz" "$base/$name.tar.gz"
curl -fsSL -o "$tmp/$name.tar.gz.sha256" "$base/$name.tar.gz.sha256"

expected=$(awk '{print $1}' "$tmp/$name.tar.gz.sha256")
if command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum "$tmp/$name.tar.gz" | awk '{print $1}')
elif command -v shasum >/dev/null 2>&1; then
    actual=$(shasum -a 256 "$tmp/$name.tar.gz" | awk '{print $1}')
else
    fail "needs sha256sum or shasum to check the download"
fi
[ "$expected" = "$actual" ] || fail "checksum mismatch for $name.tar.gz (expected $expected, got $actual); nothing was installed"

tar xzf "$tmp/$name.tar.gz" -C "$tmp"
[ -f "$tmp/$name/agentlink" ] || fail "the archive has no agentlink binary"

mkdir -p "$dir"
# Copy then rename, so a running agentlink keeps its old file.
cp "$tmp/$name/agentlink" "$dir/agentlink.new"
chmod 755 "$dir/agentlink.new"
mv -f "$dir/agentlink.new" "$dir/agentlink"
echo "Installed $dir/agentlink"

case ":$PATH:" in
    *":$dir:"*) ;;
    *) echo "Add $dir to your PATH, for example: echo 'export PATH=\"$dir:\$PATH\"' >> ~/.profile" ;;
esac

first=$(command -v agentlink 2>/dev/null || true)
if [ -n "$first" ] && [ "$first" != "$dir/agentlink" ]; then
    echo "Note: another agentlink comes first on PATH: $first"
fi

echo
echo "Next: register agentlink with Claude Code and Codex:"
echo "  agentlink install"
echo "  agentlink doctor"
