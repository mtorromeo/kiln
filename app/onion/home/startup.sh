#!/bin/sh
# Makes Kiln the main interface. enable.sh copies this file to
# .tmp_update/startup/kiln-home.sh, and runtime.sh runs it at every boot,
# before it starts MainUI for the first time.
#
# runtime.sh mounts .tmp_update/bin/MainUI-<model>-<clean|expert> on
# miyoo/app/MainUI and runs that. This script mounts Kiln's wrapper of the
# same name over both files, so runtime.sh runs Kiln in either mode. Onion's
# files stay as they are.
sysdir=/mnt/SDCARD/.tmp_update
home=/mnt/SDCARD/App/Kiln/home
target=/mnt/SDCARD/miyoo/app/MainUI

[ -f /mnt/SDCARD/App/Kiln/kiln ] || exit 0

# SELECT held at boot keeps MainUI until the next boot. 97 is its key code.
"$sysdir/bin/detectKey" 97 && exit 0

model=$(cat /tmp/deviceModel 2> /dev/null)
[ -n "$model" ] || exit 0

# The fourth field of mountinfo is the mounted file's path on the SD card,
# the fifth one is where it is mounted.
mounted_from() {
    awk -v t="$1" '$5 == t { print $4 }' /proc/self/mountinfo | tail -n 1
}

for mode in clean expert; do
    name="MainUI-$model-$mode"
    [ -f "$sysdir/bin/$name" ] && [ -f "$home/$name" ] || continue
    case "$(mounted_from "$sysdir/bin/$name")" in
        /App/Kiln/home/*) ;;
        *) mount -o bind "$home/$name" "$sysdir/bin/$name" ;;
    esac
done

# runtime.sh mounts MainUI again only when the mounted file's name differs
# from the one it expects. A mount of Onion's binary from before this script
# would remain in place, so the script unmounts it and runtime.sh mounts the
# wrapper the next time.
case "$(mounted_from "$target")" in
    "" | /App/Kiln/home/*) ;;
    *) umount "$target" 2> /dev/null || umount -l "$target" ;;
esac
exit 0
