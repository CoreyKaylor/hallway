#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 5 ]; then
  echo "usage: $0 <tag> <version> <target> <bin_dir> <out_dir>" >&2
  exit 2
fi

TAG="$1"
VERSION="$2"
TARGET="$3"
BIN_DIR="$4"
OUT_DIR="$5"

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
mkdir -p "$OUT_DIR"

for bin in hallway hallway-tui hallway-cli; do
  if [ ! -x "$BIN_DIR/$bin" ]; then
    echo "missing executable: $BIN_DIR/$bin" >&2
    exit 1
  fi
done

WORK_DIR="$(mktemp -d)"
trap 'rm -rf "$WORK_DIR"' EXIT

# 1. Generate Hallway.icns from the vector logo.
ICONSET_DIR="${WORK_DIR}/Hallway.iconset"
mkdir -p "$ICONSET_DIR"
SVG_SRC="${ROOT_DIR}/docs/assets/logo.svg"

render_icon() {
  local size="$1"
  local name="$2"
  rsvg-convert -w "$size" -h "$size" "$SVG_SRC" -o "${ICONSET_DIR}/${name}"
}

render_icon 16 icon_16x16.png
render_icon 32 icon_16x16@2x.png
render_icon 32 icon_32x32.png
render_icon 64 icon_32x32@2x.png
render_icon 128 icon_128x128.png
render_icon 256 icon_128x128@2x.png
render_icon 256 icon_256x256.png
render_icon 512 icon_256x256@2x.png
render_icon 512 icon_512x512.png
render_icon 1024 icon_512x512@2x.png

iconutil -c icns "$ICONSET_DIR" -o "${WORK_DIR}/Hallway.icns"

# 2. Assemble unsigned Hallway.app bundle (ad-hoc signed for Apple Silicon compatibility).
BUNDLE_VERSION="${VERSION%%-*}"
APP_DIR="${WORK_DIR}/dmg/Hallway.app"
mkdir -p "${APP_DIR}/Contents/MacOS" "${APP_DIR}/Contents/Resources"

install -m 0755 "$BIN_DIR/hallway" "${APP_DIR}/Contents/MacOS/hallway"
install -m 0644 "${WORK_DIR}/Hallway.icns" "${APP_DIR}/Contents/Resources/Hallway.icns"
mkdir -p "${APP_DIR}/Contents/Resources/licenses"
install -m 0644 "$ROOT_DIR/LICENSE-MIT" "${APP_DIR}/Contents/Resources/licenses/LICENSE-MIT"
install -m 0644 "$ROOT_DIR/LICENSE-APACHE" "${APP_DIR}/Contents/Resources/licenses/LICENSE-APACHE"
install -m 0644 "$ROOT_DIR/NOTICE" "${APP_DIR}/Contents/Resources/licenses/NOTICE"
install -m 0644 "$ROOT_DIR/ATTRIBUTION.md" "${APP_DIR}/Contents/Resources/licenses/ATTRIBUTION.md"
install -m 0644 "$ROOT_DIR/THIRD_PARTY_LICENSES.txt" "${APP_DIR}/Contents/Resources/licenses/THIRD_PARTY_LICENSES.txt"
install -m 0644 "$ROOT_DIR/PRIVACY.md" "${APP_DIR}/Contents/Resources/licenses/PRIVACY.md"

sed \
  -e "s/@VERSION@/${VERSION}/g" \
  -e "s/@BUNDLE_VERSION@/${BUNDLE_VERSION}/g" \
  "${ROOT_DIR}/packaging/macos/Info.plist.in" > "${APP_DIR}/Contents/Info.plist"

codesign --force --deep --sign - "${APP_DIR}"

ln -s /Applications "${WORK_DIR}/dmg/Applications"

DMG_NAME="hallway-${TAG}-${TARGET}.dmg"
hdiutil create \
  -volname "Hallway" \
  -srcfolder "${WORK_DIR}/dmg" \
  -ov \
  -format UDZO \
  "${OUT_DIR}/${DMG_NAME}"

# 3. Tarball with desktop, TUI, and CLI binaries plus license notices.
ARCHIVE_NAME="hallway-${TAG}-${TARGET}"
STAGE_DIR="${WORK_DIR}/${ARCHIVE_NAME}"
mkdir -p "$STAGE_DIR"

install -m 0755 "$BIN_DIR/hallway" "$STAGE_DIR/hallway"
install -m 0755 "$BIN_DIR/hallway-tui" "$STAGE_DIR/hallway-tui"
install -m 0755 "$BIN_DIR/hallway-cli" "$STAGE_DIR/hallway-cli"
install -m 0644 "$ROOT_DIR/README.md" "$STAGE_DIR/README.md"
install -m 0644 "$ROOT_DIR/LICENSE-MIT" "$STAGE_DIR/LICENSE-MIT"
install -m 0644 "$ROOT_DIR/LICENSE-APACHE" "$STAGE_DIR/LICENSE-APACHE"
install -m 0644 "$ROOT_DIR/NOTICE" "$STAGE_DIR/NOTICE"
install -m 0644 "$ROOT_DIR/ATTRIBUTION.md" "$STAGE_DIR/ATTRIBUTION.md"
install -m 0644 "$ROOT_DIR/THIRD_PARTY_LICENSES.txt" "$STAGE_DIR/THIRD_PARTY_LICENSES.txt"
install -m 0644 "$ROOT_DIR/PRIVACY.md" "$STAGE_DIR/PRIVACY.md"

tar -C "$WORK_DIR" -czf "${OUT_DIR}/${ARCHIVE_NAME}.tar.gz" "$ARCHIVE_NAME"
