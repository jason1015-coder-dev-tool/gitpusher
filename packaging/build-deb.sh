#!/usr/bin/env bash
# Build a .deb package for gitpusher.
# Usage: packaging/build-deb.sh [binary] [output-dir]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${1:-$ROOT/gitpusher}"
OUT="${2:-$ROOT/dist}"
VERSION="$(bash "$ROOT/packaging/version.sh")"
PKGVER="$(printf '%s' "$VERSION" | sed 's/[^A-Za-z0-9.+~]/./g')"

if [ ! -f "$BIN" ]; then
    echo "error: binary not found: $BIN" >&2
    exit 1
fi
if ! command -v dpkg-deb >/dev/null 2>&1; then
    echo "error: dpkg-deb is required" >&2
    exit 1
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
STAGE="$WORK/gitpusher_${PKGVER}_amd64"

mkdir -p "$STAGE/DEBIAN" "$STAGE/usr/bin"

install -m 755 "$BIN" "$STAGE/usr/bin/gitp"

SIZE="$(du -sk "$STAGE" | cut -f1)"
cat > "$STAGE/DEBIAN/control" <<EOF
Package: gitpusher
Version: $PKGVER
Section: utils
Priority: optional
Architecture: amd64
Installed-Size: $SIZE
Depends: libc6, libgcc-s1
Maintainer: gitpusher contributors <noreply@github.com>
Homepage: https://github.com/jason1015-coder-dev-tool/gitpusher
Description: Terminal UI for staging, committing and pushing git repositories
 gitpusher is a terminal (TUI) git pusher built with Press and ratatui.
 Launch it with the gitp command.
EOF

mkdir -p "$OUT"
deb="$OUT/gitpusher_${PKGVER}_amd64.deb"
dpkg-deb --build --root-owner-group "$STAGE" "$deb"
echo "Built: $deb"
