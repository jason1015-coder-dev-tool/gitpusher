#!/usr/bin/env bash
# Build an .rpm package for gitpusher.
# Usage: packaging/build-rpm.sh [binary] [output-dir]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${1:-$ROOT/gitpusher}"
OUT="${2:-$ROOT/dist}"
VERSION="$(bash "$ROOT/packaging/version.sh")"
RPMVER="$(printf '%s' "$VERSION" | sed 's/[^A-Za-z0-9._+~]/./g')"

if [ ! -f "$BIN" ]; then
    echo "error: binary not found: $BIN" >&2
    exit 1
fi
if ! command -v rpmbuild >/dev/null 2>&1; then
    echo "error: rpmbuild is required" >&2
    exit 1
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK"/{BUILD,RPMS,SOURCES,SPECS,SRPMS}

cp "$BIN" "$WORK/SOURCES/gitp"

CHANGELOG_DATE="$(LC_ALL=C date "+%a %b %d %Y")"
cat > "$WORK/SPECS/gitpusher.spec" <<EOF
Name: gitpusher
Version: $RPMVER
Release: 1
Summary: Terminal UI for staging, committing and pushing git repositories
License: MIT
URL: https://github.com/jason1015-coder-dev-tool/gitpusher

%description
gitpusher is a terminal (TUI) git pusher built with Press and ratatui.
Launch it with the gitp command.

%install
install -Dm755 %{_sourcedir}/gitp %{buildroot}/usr/bin/gitp

%files
/usr/bin/gitp

%changelog
* $CHANGELOG_DATE gitpusher contributors <noreply@github.com> - $RPMVER-1
- Release $RPMVER
EOF

rpmbuild -bb --define "_topdir $WORK" --target x86_64 "$WORK/SPECS/gitpusher.spec"
mkdir -p "$OUT"
rpmfile="$(find "$WORK/RPMS" -name 'gitpusher-*.rpm' | head -n 1)"
if [ -z "$rpmfile" ]; then
    echo "error: rpmbuild did not produce an rpm" >&2
    exit 1
fi
cp "$rpmfile" "$OUT/"
echo "Built: $OUT/$(basename "$rpmfile")"
