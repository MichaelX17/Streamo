#!/bin/sh
# Packages dist/Streamo.app into a standard macOS drag-to-Applications .dmg
# plus its .sha256 checksum. Run on macOS after scripts/bundle.sh.
#
# Usage:
#   ./scripts/package-macos-dmg.sh [VERSION]
set -eu
cd "$(dirname "$0")/.."

VERSION="${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}"
APP="dist/Streamo.app"
DMG="dist/Streamo-$VERSION-macos-arm64.dmg"

if [ ! -d "$APP" ]; then
	echo "Error: $APP not found (run ./scripts/bundle.sh --no-install first)" >&2
	exit 1
fi

STAGE=$(mktemp -d "${TMPDIR:-/tmp}/streamo-dmg.XXXXXX")
trap 'rm -rf "$STAGE"' EXIT

cp -R "$APP" "$STAGE/Streamo.app"
ln -s /Applications "$STAGE/Applications"

rm -f "$DMG" "$DMG.sha256"
hdiutil create \
	-volname "Streamo $VERSION" \
	-srcfolder "$STAGE" \
	-ov \
	-format UDZO \
	"$DMG" >/dev/null

(cd dist && shasum -a 256 "$(basename "$DMG")" > "$(basename "$DMG").sha256")
echo "DMG: $DMG"
