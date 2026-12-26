#!/bin/bash
# DiskFetch: download disk images for MiSTer cores. Run it from the Scripts menu.
BIN="/media/fat/Scripts/.config/diskfetch/diskfetch"

# Without a clock chip MiSTer starts in 1970, and secure downloads fail until the time is right.
if (( 10#$(date +%Y) < 2025 )); then
    echo "Setting the clock..."
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        ntpq -c "rv 0" 2>&1 | grep -qiE "connection refused|sync_unspec" || break
        sleep 3
    done
    if (( 10#$(date +%Y) < 2025 )); then
        echo "Couldn't set the clock. Check the network connection and try again."
        exit 1
    fi
fi

if [ ! -f "$BIN" ]; then
    echo "$BIN is missing. Copy the whole Scripts folder from the DiskFetch zip to your SD card."
    exit 1
fi
# The console's text is half the size of MiSTer's menu on a 1080p screen. Double it, then put it back.
FONT="/tmp/diskfetch_font"
if [ $# -eq 0 ] && [ "$TERM" = "linux" ] && (( $(stty size 2>/dev/null | cut -d' ' -f1 || echo 0) >= 50 )); then
    if setfont -O "$FONT" 2>/dev/null && setfont -d "$FONT" 2>/dev/null; then
        trap 'setfont "$FONT" 2>/dev/null; rm -f "$FONT"' EXIT
    fi
fi
"$BIN" "$@"
