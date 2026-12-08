#!/bin/sh
# Runs the Telegram client with its display helper.
#
# The client (oxigram-native) only writes RGB565 frames into /tmp/xreal-tg.fb;
# xreal-fb owns the OSD video layer and blits them onto the panel.
#
# Why this script detaches and exits at once: the launcher waits for the process
# it starts (launch_app -> waitpid), and only a free launcher serves keyboard
# requests from /usrdata/opt/var/kb.req. So the two processes are left running in
# the background and the launcher gets its loop back — that is what makes the
# shell's on-screen keyboard work inside the client.
set -u

DIR=/usrdata/opt/packages/telegram
export OXIGRAM_HOME=${OXIGRAM_HOME:-$DIR/home}
export XREAL_TG_MODE=${XREAL_TG_MODE:-column}
export XREAL_TG_TEXT=${XREAL_TG_TEXT:-1.25}
export XREAL_TG_FB=${XREAL_TG_FB:-/tmp/xreal-tg.fb}
export XREAL_TG_IN=${XREAL_TG_IN:-/tmp/xreal-tg.keys}
export XREAL_FB_CTL=${XREAL_FB_CTL:-/tmp/xreal-fb.ctl}
export XREAL_KB_REQ=${XREAL_KB_REQ:-/usrdata/opt/var/kb.req}
export XREAL_KB_ANSWER=${XREAL_KB_ANSWER:-/tmp/xreal-tg.kb}

mkdir -p "$OXIGRAM_HOME"

# Already running? Then a menu click must not start a second copy.
if [ -f /tmp/xreal-tg.pid ] && kill -0 "$(cat /tmp/xreal-tg.pid)" 2>/dev/null; then
    exit 0
fi

(
    rm -f "$XREAL_FB_CTL" "$XREAL_KB_ANSWER"
    "$DIR/xreal-fb" > /tmp/xreal-fb.log 2>&1 &
    fb=$!
    "$DIR/oxigram-native" > /tmp/xreal-tg.log 2>&1
    # Whatever happened to the client, the helper must not keep the layers.
    printf 'quit\n' > "$XREAL_FB_CTL" 2>/dev/null
    kill "$fb" 2>/dev/null
    rm -f /tmp/xreal-tg.pid
) &

echo $! > /tmp/xreal-tg.pid
sleep 1
exit 0
