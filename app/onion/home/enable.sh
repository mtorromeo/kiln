#!/bin/sh
# Makes Kiln the main interface, now and at every boot. Kiln runs this from
# Settings, and an install over SSH runs it too. It tells Onion OS from the
# stock Miyoo firmware the way Kiln does (src/os/miyoo/mod.rs).
sysdir=/mnt/SDCARD/.tmp_update
home=/mnt/SDCARD/App/Kiln/home

onion() {
    mkdir -p "$sysdir/startup" || exit 1
    cp -f "$home/startup.sh" "$sysdir/startup/kiln-home.sh.new" &&
        mv -f "$sysdir/startup/kiln-home.sh.new" "$sysdir/startup/kiln-home.sh" || exit 1
    sync
    sh "$sysdir/startup/kiln-home.sh"
}

# The stock boot loop runs <CUSTOMER_DIR>/app/MainUI before the MainUI in
# flash, and starts keymon and audioserver from the same folder with its
# lib/. The folder is miyoo354 on the Mini Plus and miyoo285 on the Flip.
stock() {
    dir=$(sed -n 's/^CUSTOMER_DIR=//p' /customer/main | head -n 1)
    dir=${dir%/}
    case "$dir" in
        /mnt/SDCARD/?*) ;;
        *) echo "no CUSTOMER_DIR in /customer/main" >&2; exit 1 ;;
    esac
    mkdir -p "$dir/app" "$dir/lib" || exit 1
    # A MainUI that is not Kiln's wrapper is kept for the fallback.
    if [ -f "$dir/app/MainUI" ] && [ ! -f "$dir/app/kiln-home" ]; then
        mv -f "$dir/app/MainUI" "$dir/app/MainUI.stock" || exit 1
    fi
    # A folder that Kiln created gets the programs and libraries in flash.
    # vfat has no symlinks, so the libraries are copied as files.
    for p in keymon audioserver; do
        [ -f "$dir/app/$p" ] || cp "/customer/app/$p" "$dir/app/$p" || exit 1
    done
    [ -f "$dir/lib/libpadsp.so" ] || cp -rL /customer/lib/. "$dir/lib/" || exit 1
    cp -f "$home/MainUI-stock" "$dir/app/MainUI.new" &&
        mv -f "$dir/app/MainUI.new" "$dir/app/MainUI" &&
        chmod +x "$dir/app/MainUI" || exit 1
    touch "$dir/app/kiln-home"
    rm -f /tmp/kiln_crashed
    sync
}

if [ -f "$sysdir/onionVersion/version.txt" ]; then
    onion
elif [ ! -e "$sysdir" ] && [ -f /customer/main ]; then
    stock
else
    echo "neither Onion nor the stock Miyoo firmware" >&2
    exit 1
fi
