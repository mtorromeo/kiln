#!/bin/sh
# Runs Kiln as an app of MainUI's Apps menu, on Onion OS and on the stock
# Miyoo firmware.
cd "$(dirname "$0")" || exit 1
dir=$PWD
# Neither firmware has a CA store: the downloads read the bundle shipped
# with the app.
export SSL_CERT_FILE="$PWD/cacert.pem"

# On Onion, Kiln hands a game to runtime.sh and exits. The stock boot loop
# deletes /tmp/cmd_to_run.sh once this script exits, so there Kiln leaves
# the game's command in /tmp/kiln_next.sh, and this script runs it and then
# Kiln again (src/os/miyoo/stock.rs).
next=/tmp/kiln_next.sh
rm -f "$next"
./kiln 2> kiln.log
while [ -f "$next" ]; do
    mv -f "$next" /tmp/kiln_run.sh
    sh /tmp/kiln_run.sh
    rm -f /tmp/kiln_run.sh
    cd "$dir" || exit 1
    ./kiln 2>> kiln.log
done

# The stock MainUI shows its charging screen at start while the cable is in,
# unless this flag exists. Onion's runtime.sh creates it at every boot. On
# the stock firmware Kiln creates it before MainUI comes back.
touch /tmp/no_charging_ui
