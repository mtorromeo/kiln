#!/bin/sh
# Gives the main interface back to MainUI. With --session, Kiln is the main
# interface again at the next boot. Without it, Kiln stays off at boot too.
# It tells Onion OS from the stock Miyoo firmware the way Kiln does
# (src/os/miyoo/mod.rs).
sysdir=/mnt/SDCARD/.tmp_update

# runtime.sh mounts Onion's MainUI again before it next starts MainUI.
onion() {
    if [ "$1" != "--session" ]; then
        rm -f "$sysdir/startup/kiln-home.sh"
        sync
    fi

    # Every mount of a file from Kiln's home folder: the wrappers over
    # bin/MainUI-* and over miyoo/app/MainUI. The last mount goes first.
    awk '$4 ~ "^/App/Kiln/home/" { print $5 }' /proc/self/mountinfo | sed '1!G;h;$!d' |
        while read -r target; do
            umount "$target" 2> /dev/null || umount -l "$target"
        done
}

# The wrapper at <CUSTOMER_DIR>/app/MainUI starts MainUI while
# /tmp/kiln_crashed exists. Without --session the SD card's MainUI goes
# back in place. A folder that enable.sh created keeps the copies of keymon,
# audioserver and the libraries: without a MainUI in it, the loop runs the
# MainUI in flash.
stock() {
    # MainUI comes back next. Without this flag it shows its charging
    # screen while the cable is in.
    touch /tmp/no_charging_ui
    if [ "$1" = "--session" ]; then
        touch /tmp/kiln_crashed
        return
    fi
    dir=$(sed -n 's/^CUSTOMER_DIR=//p' /customer/main | head -n 1)
    dir=${dir%/}
    case "$dir" in
        /mnt/SDCARD/?*) ;;
        *) return ;;
    esac
    [ -f "$dir/app/kiln-home" ] || return
    if [ -f "$dir/app/MainUI.stock" ]; then
        mv -f "$dir/app/MainUI.stock" "$dir/app/MainUI"
    else
        rm -f "$dir/app/MainUI"
    fi
    rm -f "$dir/app/kiln-home"
    sync
}

if [ -f "$sysdir/onionVersion/version.txt" ]; then
    onion "$1"
elif [ -f /customer/main ]; then
    stock "$1"
fi
exit 0
