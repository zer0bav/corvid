#!/usr/bin/env bash
# Build an AppImage for the corvid desktop app.
#
# Prereqs: a release build of corvid-desktop, plus `linuxdeploy` on PATH
# (https://github.com/linuxdeploy/linuxdeploy). Run from the repo root:
#
#   ./packaging/build-appimage.sh
#
# Output: corvid-<version>-x86_64.AppImage in the repo root.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$here"

version="$(grep -m1 '^version' Cargo.toml | sed -E 's/.*"([^"]+)".*/\1/')"
bin="target/release/corvid-desktop"

if [[ ! -x "$bin" ]]; then
  echo "building release binaries (web UI + desktop)…"
  (cd web && npm ci && npm run build)
  cargo build --release --locked -p corvid-cli
  cargo build --release --locked -p corvid-desktop
fi

if ! command -v linuxdeploy >/dev/null 2>&1; then
  echo "error: linuxdeploy not found on PATH." >&2
  echo "get it from https://github.com/linuxdeploy/linuxdeploy/releases" >&2
  exit 1
fi

appdir="$(mktemp -d)/corvid.AppDir"
mkdir -p "$appdir"

# Stage both binaries so the AppImage can also run headless.
install -Dm755 "$bin" "$appdir/usr/bin/corvid-desktop"
install -Dm755 "target/release/corvid" "$appdir/usr/bin/corvid"

export VERSION="$version"
linuxdeploy \
  --appdir "$appdir" \
  --executable "$appdir/usr/bin/corvid-desktop" \
  --desktop-file packaging/corvid-desktop.desktop \
  --icon-file packaging/corvid.svg \
  --output appimage

echo "done: corvid-${version}-x86_64.AppImage"
