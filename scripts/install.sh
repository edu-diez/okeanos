#!/bin/sh
# Install okeanos from a GitHub release (Linux and macOS).
#
#   curl -fsSL https://raw.githubusercontent.com/edu-diez/okeanos/main/scripts/install.sh | sh
#
# Environment:
#   OKEANOS_VERSION      release tag to install, e.g. v0.33.0 (default: latest)
#   OKEANOS_INSTALL_DIR  destination directory (default: $HOME/.local/bin)

set -eu

REPO="edu-diez/okeanos"
INSTALL_DIR="${OKEANOS_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${OKEANOS_VERSION:-latest}"

say() { printf '%s\n' "$*"; }
fail() { printf 'error: %s\n' "$*" >&2; exit 1; }

need() { command -v "$1" >/dev/null 2>&1 || fail "'$1' is required but not installed"; }

need uname
need tar
need mktemp

if command -v curl >/dev/null 2>&1; then
  download() { curl -fsSL "$1" -o "$2"; }
elif command -v wget >/dev/null 2>&1; then
  download() { wget -q "$1" -O "$2"; }
else
  fail "'curl' or 'wget' is required"
fi

if command -v sha256sum >/dev/null 2>&1; then
  sha256() { sha256sum "$1" | cut -d ' ' -f 1; }
elif command -v shasum >/dev/null 2>&1; then
  sha256() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
else
  fail "'sha256sum' or 'shasum' is required to verify the download"
fi

os=$(uname -s)
arch=$(uname -m)
case "$os/$arch" in
  Linux/x86_64 | Linux/amd64) target="x86_64-unknown-linux-musl" ;;
  Linux/aarch64 | Linux/arm64) target="aarch64-unknown-linux-musl" ;;
  Darwin/arm64 | Darwin/aarch64) target="aarch64-apple-darwin" ;;
  Darwin/x86_64) target="x86_64-apple-darwin" ;;
  *) fail "no prebuilt binary for $os/$arch; build from source (see README)" ;;
esac

if [ "$VERSION" = "latest" ]; then
  base="https://github.com/$REPO/releases/latest/download"
else
  base="https://github.com/$REPO/releases/download/$VERSION"
fi

name="okeanos-$target"
archive="$name.tar.gz"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM

say "Downloading $archive ($VERSION)..."
download "$base/$archive" "$tmp/$archive" || fail "could not download $base/$archive"
download "$base/SHA256SUMS.txt" "$tmp/SHA256SUMS.txt" || fail "could not download SHA256SUMS.txt"

expected=$(awk -v f="$archive" '$2 == f { print $1 }' "$tmp/SHA256SUMS.txt")
[ -n "$expected" ] || fail "$archive not listed in SHA256SUMS.txt"
actual=$(sha256 "$tmp/$archive")
[ "$expected" = "$actual" ] || fail "checksum mismatch for $archive (expected $expected, got $actual)"

tar -xzf "$tmp/$archive" -C "$tmp"
mkdir -p "$INSTALL_DIR"
cp "$tmp/$name/okeanos" "$INSTALL_DIR/okeanos.new"
chmod +x "$INSTALL_DIR/okeanos.new"
mv -f "$INSTALL_DIR/okeanos.new" "$INSTALL_DIR/okeanos"

say "Installed okeanos to $INSTALL_DIR/okeanos"
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *) say "Note: $INSTALL_DIR is not on your PATH. Add this to your shell profile:"
     say "  export PATH=\"$INSTALL_DIR:\$PATH\"" ;;
esac
"$INSTALL_DIR/okeanos" --version || true
