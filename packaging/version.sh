#!/usr/bin/env bash
# Print the package version from $VERSION, a git tag, or a fallback.
set -euo pipefail

if [ -n "${VERSION:-}" ]; then
    printf '%s\n' "${VERSION#v}"
    exit 0
fi

if command -v git >/dev/null 2>&1; then
    TAG="$(git describe --tags --exact-match --abbrev=0 2>/dev/null || true)"
    if [ -n "$TAG" ]; then
        printf '%s\n' "${TAG#v}"
        exit 0
    fi
fi

printf '0.0.0\n'
