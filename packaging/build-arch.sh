#!/usr/bin/env bash
# Build an Arch Linux package for gitpusher with makepkg.
# Usage: packaging/build-arch.sh [binary] [output-dir]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${1:-$ROOT/gitpusher}"
OUT="${2:-${OUT:-$ROOT/dist}}"
VERSION="$(bash "$ROOT/packaging/version.sh")"
PKGVER="$(printf '%s' "$VERSION" | sed 's/[^A-Za-z0-9._]/./g')"

if [ ! -f "$BIN" ]; then
    echo "error: binary not found: $BIN" >&2
    exit 1
fi
if ! command -v makepkg >/dev/null 2>&1; then
    echo "error: makepkg is required (run on Arch Linux or in archlinux:base-devel)" >&2
    exit 1
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

cp "$BIN" "$WORK/gitp"
SUM_BIN="$(sha256sum "$WORK/gitp" | cut -d ' ' -f1)"

cat > "$WORK/PKGBUILD" <<EOF
pkgname=gitpusher
pkgver=$PKGVER
pkgrel=1
pkgdesc='Terminal UI for staging, committing and pushing git repositories (launch with gitp)'
arch=('x86_64')
url='https://github.com/jason1015-coder-dev-tool/gitpusher'
license=('MIT')
depends=('glibc' 'gcc-libs')
source=('gitp')
sha256sums=('$SUM_BIN')

package() {
  install -Dm755 "\$srcdir/gitp" "\$pkgdir/usr/bin/gitp"
}
EOF

mkdir -p "$OUT"
( cd "$WORK" && makepkg --noconfirm --nodeps )
pkgfile="$(find "$WORK" -maxdepth 1 -name 'gitpusher-*.pkg.tar.*' | head -n 1)"
if [ -z "$pkgfile" ]; then
    echo "error: makepkg did not produce a package" >&2
    exit 1
fi
cp "$pkgfile" "$OUT/"
echo "Built: $OUT/$(basename "$pkgfile")"
