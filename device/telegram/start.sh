#!/bin/sh
# Runs the Telegram client with its display helper.
#
# The client (oxigram-native) only writes RGB565 frames into /tmp/xreal-tg.fb;
# xreal-fb owns the OSD video layer and blits them onto the panel. Both must run
# together, and the helper must go away when the client does — otherwise it holds
# the display layer and the launcher has nothing to draw on.
set -u

DIR=/usrdata/opt/packages/telegram
export OXIGRAM_HOME=${OXIGRAM_HOME:-$DIR/home}
export XREAL_TG_MODE=${XREAL_TG_MODE:-column}
export XREAL_TG_TEXT=${XREAL_TG_TEXT:-1.25}
export XREAL_TG_FB=${XREAL_TG_FB:-/tmp/xreal-tg.fb}
export XREAL_TG_IN=${XREAL_TG_IN:-/tmp/xreal-tg.keys}

mkdir -p "$OXIGRAM_HOME"

"$DIR/xreal-fb" > /tmp/xreal-fb.log 2>&1 &
FB=$!

# Whatever happens to the client, the helper dies with this script.
trap 'kill $FB 2>/dev/null' EXIT INT TERM HUP

"$DIR/oxigram-native" > /tmp/xreal-tg.log 2>&1
RC=$?
kill $FB 2>/dev/null
exit $RC
