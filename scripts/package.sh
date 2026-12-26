#!/bin/bash
# Makes dist/DiskDB_MiSTer.zip from an ARM build. Unzip it onto the root of the SD card.
set -euo pipefail
cd "$(dirname "$0")/.."
BIN="${1:-target/armv7-unknown-linux-gnueabihf/release/diskdb}"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
DB="${DISKDB_DATABASE:-../DiskDB_Database}/db.json"
mkdir -p "$STAGE/Scripts/.config/diskdb/databases" dist
# A first list, for starting without a network. DiskDB replaces it when it updates.
cp "$DB" "$STAGE/Scripts/.config/diskdb/databases/diskdb.json"
cp scripts/diskdb.sh "$STAGE/Scripts/diskdb.sh"
cp "$BIN" "$STAGE/Scripts/.config/diskdb/diskdb"
chmod +x "$STAGE/Scripts/diskdb.sh" "$STAGE/Scripts/.config/diskdb/diskdb"
rm -f dist/DiskDB_MiSTer.zip
(cd "$STAGE" && zip -qr - Scripts) > dist/DiskDB_MiSTer.zip
ls -l dist/DiskDB_MiSTer.zip
