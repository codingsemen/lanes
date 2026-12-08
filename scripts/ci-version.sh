#!/usr/bin/env bash
# Prints LD_VERSION=... for CI, the only place a version is decided. A release (release-please,
# when its release PR is merged) gets its tag, everything else `<last tag>-ci.<run>+<hash>`.
set -euo pipefail
if [[ -n "${RELEASE_TAG:-}" ]]; then
  v="${RELEASE_TAG#v}"
else
  tag="$(git describe --tags --abbrev=0 --match "v*" 2>/dev/null || echo v0.0.0)"
  v="${tag#v}-ci.${GITHUB_RUN_NUMBER:-0}+$(git rev-parse --short HEAD)"
fi
echo "LD_VERSION=$v"
