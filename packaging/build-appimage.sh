#!/usr/bin/env bash
# Builds a release binary and packs it into kfiles-x86_64-alpha.AppImage.
# Usage: ./packaging/build-appimage.sh [--skip-build]
set -euo pipefail
cd "$(dirname "$0")/.."

[[ "${1:-}" == "--skip-build" ]] || cargo build --release
BIN="${CARGO_TARGET_DIR:-target}/release/kfiles"
[[ -x "$BIN" ]] || { echo "binary not found: $BIN" >&2; exit 1; }

OUT=dist; APPDIR=$OUT/AppDir
rm -rf "$APPDIR"; mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications" \
  "$APPDIR/usr/share/icons/hicolor/scalable/apps" \
  "$APPDIR/usr/share/icons/hicolor/256x256/apps"
install -m755 "$BIN" "$APPDIR/usr/bin/kfiles"
install -m644 packaging/kfiles.desktop "$APPDIR/usr/share/applications/kfiles.desktop"
install -m644 packaging/kfiles.svg "$APPDIR/usr/share/icons/hicolor/scalable/apps/kfiles.svg"
install -m644 packaging/kfiles.png "$APPDIR/usr/share/icons/hicolor/256x256/apps/kfiles.png"
cp packaging/kfiles.desktop packaging/kfiles.svg packaging/kfiles.png "$APPDIR/"
ln -sf usr/bin/kfiles "$APPDIR/AppRun"

# GPUI talks to Vulkan, Wayland/X11, xkbcommon and fontconfig on the host, so those are
# deliberately NOT bundled: bundling GPU drivers/loaders breaks on other machines.
TOOL=$OUT/appimagetool
if [[ ! -x $TOOL ]]; then
  curl -L -o "$TOOL" \
    https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
  chmod +x "$TOOL"
fi
ARCH=x86_64 "$TOOL" --appimage-extract-and-run "$APPDIR" "$OUT/kfiles-x86_64-alpha.AppImage"
echo "Built $OUT/kfiles-x86_64-alpha.AppImage"
