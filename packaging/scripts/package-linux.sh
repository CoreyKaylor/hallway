#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 6 ]; then
  echo "usage: $0 <tag> <version> <target> <deb_arch> <bin_dir> <out_dir>" >&2
  exit 2
fi

TAG="$1"
VERSION="$2"
TARGET="$3"
DEB_ARCH="$4"
BIN_DIR="$5"
OUT_DIR="$6"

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

# 1. Tarball with binaries, desktop entry, icon, and license notices.
ARCHIVE_NAME="hallway-${TAG}-${TARGET}"
STAGE_DIR="${WORK_DIR}/${ARCHIVE_NAME}"
mkdir -p "$STAGE_DIR"

install -m 0755 "$BIN_DIR/hallway" "$STAGE_DIR/hallway"
install -m 0755 "$BIN_DIR/hallway-tui" "$STAGE_DIR/hallway-tui"
install -m 0755 "$BIN_DIR/hallway-cli" "$STAGE_DIR/hallway-cli"
install -m 0644 "$ROOT_DIR/packaging/linux/hallway.desktop" "$STAGE_DIR/hallway.desktop"
install -m 0644 "$ROOT_DIR/docs/assets/logo.svg" "$STAGE_DIR/hallway.svg"
install -m 0644 "$ROOT_DIR/README.md" "$STAGE_DIR/README.md"
install -m 0644 "$ROOT_DIR/LICENSE-MIT" "$STAGE_DIR/LICENSE-MIT"
install -m 0644 "$ROOT_DIR/LICENSE-APACHE" "$STAGE_DIR/LICENSE-APACHE"
install -m 0644 "$ROOT_DIR/NOTICE" "$STAGE_DIR/NOTICE"
install -m 0644 "$ROOT_DIR/ATTRIBUTION.md" "$STAGE_DIR/ATTRIBUTION.md"
install -m 0644 "$ROOT_DIR/THIRD_PARTY_LICENSES.txt" "$STAGE_DIR/THIRD_PARTY_LICENSES.txt"
install -m 0644 "$ROOT_DIR/PRIVACY.md" "$STAGE_DIR/PRIVACY.md"

tar -C "$WORK_DIR" -czf "${OUT_DIR}/${ARCHIVE_NAME}.tar.gz" "$ARCHIVE_NAME"

# 2. Debian package (.deb). Convert SemVer pre-release '-' to Debian '~' so pre-releases sort earlier.
DEB_VERSION="${VERSION//-/\~}"
DEB_DIR="${WORK_DIR}/deb"
mkdir -p \
  "$DEB_DIR/DEBIAN" \
  "$DEB_DIR/usr/bin" \
  "$DEB_DIR/usr/share/applications" \
  "$DEB_DIR/usr/share/icons/hicolor/scalable/apps" \
  "$DEB_DIR/usr/share/doc/hallway"

install -m 0755 "$BIN_DIR/hallway" "$DEB_DIR/usr/bin/hallway"
install -m 0755 "$BIN_DIR/hallway-tui" "$DEB_DIR/usr/bin/hallway-tui"
install -m 0755 "$BIN_DIR/hallway-cli" "$DEB_DIR/usr/bin/hallway-cli"
install -m 0644 "$ROOT_DIR/packaging/linux/hallway.desktop" "$DEB_DIR/usr/share/applications/hallway.desktop"
install -m 0644 "$ROOT_DIR/docs/assets/logo.svg" "$DEB_DIR/usr/share/icons/hicolor/scalable/apps/hallway.svg"
install -m 0644 "$ROOT_DIR/README.md" "$DEB_DIR/usr/share/doc/hallway/README.md"
install -m 0644 "$ROOT_DIR/LICENSE-MIT" "$DEB_DIR/usr/share/doc/hallway/LICENSE-MIT"
install -m 0644 "$ROOT_DIR/LICENSE-APACHE" "$DEB_DIR/usr/share/doc/hallway/LICENSE-APACHE"
install -m 0644 "$ROOT_DIR/NOTICE" "$DEB_DIR/usr/share/doc/hallway/NOTICE"
install -m 0644 "$ROOT_DIR/ATTRIBUTION.md" "$DEB_DIR/usr/share/doc/hallway/ATTRIBUTION.md"
install -m 0644 "$ROOT_DIR/THIRD_PARTY_LICENSES.txt" "$DEB_DIR/usr/share/doc/hallway/THIRD_PARTY_LICENSES.txt"
install -m 0644 "$ROOT_DIR/PRIVACY.md" "$DEB_DIR/usr/share/doc/hallway/PRIVACY.md"

INSTALLED_SIZE="$(du -sk "$DEB_DIR/usr" | awk '{print $1}')"

cat > "$DEB_DIR/DEBIAN/control" <<EOF
Package: hallway
Version: ${DEB_VERSION}
Section: net
Priority: optional
Architecture: ${DEB_ARCH}
Installed-Size: ${INSTALLED_SIZE}
Depends: libc6, libfontconfig1
Maintainer: Hallway Contributors <https://github.com/CoreyKaylor/hallway>
Homepage: https://github.com/CoreyKaylor/hallway
Description: Fast, keyboard-first Rust client for Microsoft Teams
 Hallway brings calm, structured order to Microsoft Teams through official
 Microsoft Graph APIs. Includes the native desktop app (hallway), terminal app
 (hallway-tui), and headless CLI / MCP server (hallway-cli).
EOF

dpkg-deb --build --root-owner-group "$DEB_DIR" "${OUT_DIR}/hallway_${DEB_VERSION}_${DEB_ARCH}.deb"
