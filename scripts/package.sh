#!/bin/bash
# Makes dist/DiskFetch_MiSTer.zip from an ARM build. Unzip it onto the root of the SD card.
set -euo pipefail
cd "$(dirname "$0")/.."
BIN="${1:-target/armv7-unknown-linux-gnueabihf/release/diskfetch}"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
DB="${DISKDB_FOLDER:-../DiskDB_MiSTer}/db.json"
mkdir -p "$STAGE/Scripts/.config/diskfetch/databases" dist
# A first list, for starting without a network. DiskFetch replaces it when it updates.
cp "$DB" "$STAGE/Scripts/.config/diskfetch/databases/diskdb.json"
cp scripts/diskfetch.sh "$STAGE/Scripts/diskfetch.sh"
cp "$BIN" "$STAGE/Scripts/.config/diskfetch/diskfetch"
cp LICENSE "$STAGE/Scripts/.config/diskfetch/LICENSE"
chmod +x "$STAGE/Scripts/diskfetch.sh" "$STAGE/Scripts/.config/diskfetch/diskfetch"
rm -f dist/DiskFetch_MiSTer.zip
(cd "$STAGE" && zip -qr - Scripts) > dist/DiskFetch_MiSTer.zip
ls -l dist/DiskFetch_MiSTer.zip
