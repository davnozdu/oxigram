#!/bin/sh
# Runs the Telegram client with its display helper.
#
# The client (oxigram-native) only writes RGB565 frames into /tmp/xreal-tg.fb;
# xreal-fb owns the OSD video layer and blits them onto the panel, and it also
# carries the shared keyboard.
#
# This script does NOT detach. The launcher releases the display layer only while
# it waits for the program it started (launch_app -> waitpid); without that
# release the helper cannot enable the OSD layer at all ("enable vo0 channel
# failed"). Nothing needs the launcher awake any more: the keyboard is compiled
# into the helper, so it no longer goes through /usrdata/opt/var/kb.req.
set -u

DIR=/usrdata/opt/packages/telegram
export OXIGRAM_HOME=${OXIGRAM_HOME:-$DIR/home}
# Glasses-adapted centered safe area (1600x960 physical, single pane, remote nav).
export XREAL_TG_MODE=${XREAL_TG_MODE:-glasses}
export XREAL_TG_TEXT=${XREAL_TG_TEXT:-1.15}
export XREAL_TG_ZOOM=${XREAL_TG_ZOOM:-1.0}
export XREAL_TG_FB=${XREAL_TG_FB:-/tmp/xreal-tg.fb}
export XREAL_TG_IN=${XREAL_TG_IN:-/tmp/xreal-tg.keys}
export XREAL_FB_CTL=${XREAL_FB_CTL:-/tmp/xreal-fb.ctl}
export XREAL_KB_ANSWER=${XREAL_KB_ANSWER:-/tmp/xreal-tg.kb}
export XREAL_PLAYER_BIN=${XREAL_PLAYER_BIN:-$DIR/play.sh}
export XREAL_FB_KEYLOG=${XREAL_FB_KEYLOG:-0}
# Emoji and symbols: only a small Latin/Cyrillic font is inside the binary.
export SLINT_FONT_PATH=${SLINT_FONT_PATH:-$DIR/fonts}
# The interface follows the system language, and the glasses have none set.
export LANG=${XREAL_TG_LANG:-ru_RU.UTF-8}
# No zoneinfo on the glasses: a POSIX rule. Another zone goes into
# /usrdata/opt/var/timezone (one line, for example MSK-3).
TZ=CET-1CEST,M3.5.0,M10.5.0/3
[ -s /usrdata/opt/var/timezone ] && read -r TZ < /usrdata/opt/var/timezone
export TZ

mkdir -p "$OXIGRAM_HOME"

# Ensure the Bluetooth/phone remote bridge is running (UDP 8769 -> 127.0.0.1:8770).
if [ -x /usrdata/opt/bin/xreal_rc_glass ] && ! ps | grep -q "[/]usrdata/opt/bin/xreal_rc_glass"; then
    /usrdata/opt/bin/xreal_rc_glass >/dev/null 2>&1 &
fi

# Telegram MTProto stalls if launched before the glasses clock is synced (+41d jump).
if [ ! -f /tmp/time.synced ] && [ -x /usrdata/opt/bin/xreal_timesync ]; then
    # Without internet it answers only after a long while, and the screen is dark
    # meanwhile: give it four seconds, timesync.sh keeps trying anyway.
    /usrdata/opt/bin/xreal_timesync >/dev/null 2>&1 &
    sync=$!
    for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16; do
        kill -0 "$sync" 2>/dev/null || break
        usleep 250000
    done
    kill "$sync" 2>/dev/null
fi

rm -f "$XREAL_FB_CTL" "$XREAL_KB_ANSWER" "$XREAL_TG_FB"

"$DIR/xreal-fb" > /tmp/xreal-fb.log 2>&1 &
fb=$!
"$DIR/oxigram-native" > /tmp/xreal-tg.log 2>&1 &
tg=$!
# Neither half is any use alone: a client without the helper would hang behind a
# dark screen, and the helper must never keep the layer after the client.
stop_both() {
    kill "$tg" "$fb" 2>/dev/null
    # The launcher shows nothing until this script ends: two seconds at most.
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        kill -0 "$tg" 2>/dev/null || kill -0 "$fb" 2>/dev/null || break
        usleep 200000
    done
    kill -9 "$tg" "$fb" 2>/dev/null
    rm -f /tmp/xreal_kbd.active
    wait
}
trap stop_both EXIT
trap 'exit 0' INT TERM HUP
while kill -0 "$tg" 2>/dev/null && kill -0 "$fb" 2>/dev/null; do
    usleep 300000
done
