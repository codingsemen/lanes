#!/usr/bin/env bash
# Prints LD_VERSION=... for CI, the only place a version is decided:
# tag builds get the tag, everything else `<last tag>-ci.<run>+<hash>`.
set -euo pipefail
if [[ "${GITHUB_REF:-}" == refs/tags/v* ]]; then
  v="${GITHUB_REF_NAME#v}"
else
  tag="$(git describe --tags --abbrev=0 --match "v*" 2>/dev/null || echo v0.0.0)"
  v="${tag#v}-ci.${GITHUB_RUN_NUMBER:-0}+$(git rev-parse --short HEAD)"
fi
echo "LD_VERSION=$v"
