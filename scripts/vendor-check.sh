#!/usr/bin/env bash
# Vendor integrity check: upstream RattleKit @ pinned SHA + framework/patches
# must reproduce framework/ exactly. This is the "patch-series only" rule
# from the spec, applied at the framework level: no untracked local edits.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SHA="8445ec0a0080503f7c87be750d6b0635c45a603f"
UPSTREAM="https://github.com/RONNCC/rattler.git"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

git clone --quiet "$UPSTREAM" "$WORK/upstream"
git -C "$WORK/upstream" checkout --quiet "$SHA"

cd "$WORK/upstream"
for patch in "$ROOT"/framework/patches/*.patch; do
  patch -p1 --forward < "$patch"
done

fail=0
for entry in crates Cargo.toml; do
  if ! diff -r "$WORK/upstream/$entry" "$ROOT/framework/$entry" > /dev/null 2>&1; then
    echo "MISMATCH: framework/$entry differs from upstream+patches"
    diff -rq "$WORK/upstream/$entry" "$ROOT/framework/$entry" | head -20
    fail=1
  fi
done

if [ "$fail" = 0 ]; then
  echo "vendor-check OK: upstream@$SHA + patches == framework/"
else
  echo "vendor-check FAILED"
  exit 1
fi
