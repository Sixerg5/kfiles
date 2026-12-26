#!/usr/bin/env bash
# Builds a release binary and packs it into kfile-x86_64-alpha.AppImage.
# Usage: ./packaging/build-appimage.sh [--skip-build]
set -euo pipefail
cd "$(dirname "$0")/.."

[[ "${1:-}" == "--skip-build" ]] || cargo build --release
BIN="${CARGO_TARGET_DIR:-target}/release/kfile"
[[ -x "$BIN" ]] || { echo "binary not found: $BIN" >&2; exit 1; }

OUT=dist; APPDIR=$OUT/AppDir
rm -rf "$APPDIR"; mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications" \
  "$APPDIR/usr/share/icons/hicolor/scalable/apps"
install -m755 "$BIN" "$APPDIR/usr/bin/kfile"
install -m644 packaging/kfile.desktop "$APPDIR/usr/share/applications/kfile.desktop"
install -m644 packaging/kfile.svg "$APPDIR/usr/share/icons/hicolor/scalable/apps/kfile.svg"
cp packaging/kfile.desktop packaging/kfile.svg "$APPDIR/"
ln -sf usr/bin/kfile "$APPDIR/AppRun"
# appimagetool needs a PNG at the AppDir root to create .DirIcon.
if command -v rsvg-convert >/dev/null; then
  rsvg-convert -w 256 -h 256 packaging/kfile.svg -o "$APPDIR/kfile.png"
elif command -v magick >/dev/null; then
  magick -background none packaging/kfile.svg -resize 256x256 "$APPDIR/kfile.png"
fi

# GPUI talks to Vulkan, Wayland/X11, xkbcommon and fontconfig on the host, so those are
# deliberately NOT bundled: bundling GPU drivers/loaders breaks on other machines.
TOOL=$OUT/appimagetool
if [[ ! -x $TOOL ]]; then
  curl -L -o "$TOOL" \
    https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
  chmod +x "$TOOL"
fi
ARCH=x86_64 "$TOOL" --appimage-extract-and-run "$APPDIR" "$OUT/kfile-x86_64-alpha.AppImage"
echo "Built $OUT/kfile-x86_64-alpha.AppImage"
