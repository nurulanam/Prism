#!/usr/bin/env bash
# Builds the Prism AppImage from a release build (run on a Linux machine
# with linuxdeploy; CI does this too). AppImage is the P0 channel in the
# spec's distribution plan, alongside the .deb.
set -euo pipefail

APP=prism-browser
VERSION=${1:-$(git -C "$(dirname "$0")/.." describe --tags --always 2>/dev/null || echo 0.1.0)}
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="$ROOT/target/release/prism-host"

[ -x "$BIN" ] || { echo "build first: cargo build --release"; exit 1; }

APPDIR="$ROOT/AppDir"
rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications" "$APPDIR/usr/share/icons/hicolor/256x256/apps"

cp "$BIN" "$APPDIR/usr/bin/prism"
cp "$ROOT/packaging/deb/prism.desktop" "$APPDIR/usr/share/applications/$APP.desktop"
if command -v convert >/dev/null 2>&1 && [ -f "$ROOT/brand/logo.svg" ]; then
  convert -background none "$ROOT/brand/logo.svg" -resize 256x256 "$APPDIR/usr/share/icons/hicolor/256x256/apps/$APP.png" || true
fi

APPIMAGE_EXTRACT_AND_RUN=1 linuxdeploy \
  --appdir "$APPDIR" \
  --output appimage \
  --deploy-deps-only "$APPDIR/usr/bin/prism"

mv "$ROOT"/Prism-*.AppImage "$ROOT/$APP-$VERSION-x86_64.AppImage" 2>/dev/null || true
echo "done: $ROOT/$APP-$VERSION-x86_64.AppImage"
