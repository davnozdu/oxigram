#!/bin/sh
# Wrapper so xreal_miniplay gets its ffmpeg60 libraries when launched from Telegram.
export LD_LIBRARY_PATH="/lib:/usr/lib:/usrdata/pilot/bin:${LD_LIBRARY_PATH:-}"
export LD_PRELOAD="/usrdata/opt/ffmpeg60/lib/libavutil.so.58:/usrdata/opt/ffmpeg60/lib/libswresample.so.4:/usrdata/opt/ffmpeg60/lib/libswscale.so.7:/usrdata/opt/ffmpeg60/lib/libavcodec.so.60:/usrdata/opt/ffmpeg60/lib/libavformat.so.60"
exec /usrdata/opt/packages/player/xreal_miniplay "$@"
