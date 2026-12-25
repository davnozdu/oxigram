#!/bin/sh
# make.sh VERSION BIN_DIR OUT.tar.gz - package "telegram" for xreal-installer (paths from /usrdata).
# BIN_DIR holds oxigram-native and xreal-fb. The account (home/) is made on the glasses and is
# never part of a package.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd); s=$(mktemp -d); p=$s/root; d=$p/opt/packages/telegram
mkdir -p "$p/pkg" "$d/fonts"
echo telegram > "$p/pkg/ID"; echo "$1" > "$p/pkg/VERSION"; : > "$p/pkg/conffiles"
install -m 755 "$2/oxigram-native" "$2/xreal-fb" "$here/device/telegram/start.sh" "$here/device/telegram/play.sh" "$d/"
install -m 644 "$here/device/telegram/app.conf" "$here/LICENSE" "$d/"
install -m 644 "$here"/device/telegram/fonts/* "$d/fonts/"
( cd "$p" && tar czf "$3" --owner=0 --group=0 pkg opt ); rm -rf "$s"
