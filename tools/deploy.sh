#!/bin/sh
# Pushes the device build to the glasses and re-registers the menu item.
#
#   tools/deploy.sh            # binaries from dist/ and target/
#   tools/deploy.sh --only-fb  # just the display helper
#
# The default ed25519 identity is refused by the glasses' dropbear: the RSA key
# and the old host-key algorithms are load-bearing (see the xreal skill).
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

KEY=${XREAL_KEY:-$HOME/.ssh/xreal_onepro_rsa}
HOST=${XREAL_HOST:-root@169.254.1.1}
DEST=/usrdata/opt/packages/telegram
CLIENT=target/aarch64-unknown-linux-musl/release/oxigram-native
# A download from CI lands in dist/ too; prefer the build tree, fall back to it.
if [ ! -f "$CLIENT" ] && [ -f dist/oxigram-native ]; then
    CLIENT=dist/oxigram-native
fi
FB=dist/xreal-fb

ssh_glasses() {
    ssh -i "$KEY" -o HostKeyAlgorithms=+ssh-rsa -o PubkeyAcceptedAlgorithms=+ssh-rsa \
        -o IdentitiesOnly=yes -o StrictHostKeyChecking=no "$HOST" "$@"
}

if [ ! -f "$FB" ]; then
    echo "missing $FB — run helper/build.py first" >&2
    exit 1
fi
if [ "${1:-}" != "--only-fb" ] && [ ! -f "$CLIENT" ]; then
    echo "missing $CLIENT — the device workflow's artifact goes there" >&2
    exit 1
fi

ssh_glasses "mkdir -p $DEST/home"

tar -C dist -cf - xreal-fb | ssh_glasses "tar -C $DEST -xf -"
if [ "${1:-}" != "--only-fb" ]; then
    tar -C "$(dirname "$CLIENT")" -cf - "$(basename "$CLIENT")" | ssh_glasses "tar -C $DEST -xf -"
fi
tar -C device/telegram -cf - . | ssh_glasses "tar -C $DEST -xf -"

ssh_glasses "chmod +x $DEST/start.sh $DEST/xreal-fb $DEST/oxigram-native 2>/dev/null; /usrdata/opt/lib/scan_apps.sh; ls -l $DEST"
