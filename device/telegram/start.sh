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
export XREAL_TG_MODE=${XREAL_TG_MODE:-full}
export XREAL_TG_TEXT=${XREAL_TG_TEXT:-1.25}
# Everything on the full panel is drawn 1.2x bigger: the layout is divided by it,
# so the text reads from further away instead of shrinking into the corners.
export XREAL_TG_ZOOM=${XREAL_TG_ZOOM:-1.2}
export XREAL_TG_FB=${XREAL_TG_FB:-/tmp/xreal-tg.fb}
export XREAL_TG_IN=${XREAL_TG_IN:-/tmp/xreal-tg.keys}
export XREAL_FB_CTL=${XREAL_FB_CTL:-/tmp/xreal-fb.ctl}
export XREAL_KB_ANSWER=${XREAL_KB_ANSWER:-/tmp/xreal-tg.kb}
# TEMPORARY: print every temple-button event into /tmp/xreal-fb.log.
export XREAL_FB_KEYLOG=${XREAL_FB_KEYLOG:-1}

mkdir -p "$OXIGRAM_HOME"

rm -f "$XREAL_FB_CTL" "$XREAL_KB_ANSWER" "$XREAL_TG_FB"

"$DIR/xreal-fb" > /tmp/xreal-fb.log 2>&1 &
fb=$!
# Whatever happens to the client, the helper must not keep the layer.
trap 'printf "quit\n" > "$XREAL_FB_CTL" 2>/dev/null; kill "$fb" 2>/dev/null' EXIT INT TERM HUP

"$DIR/oxigram-native" > /tmp/xreal-tg.log 2>&1
