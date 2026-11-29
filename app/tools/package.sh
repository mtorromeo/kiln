#!/usr/bin/env bash
# Makes the zip of a release. Its folders are those of the SD card, so the
# user installs Kiln by extracting the zip at the root of the card:
#   miyoo: App/Kiln/, on Onion OS and on the stock Miyoo firmware. Kiln is
#     then in the Apps menu, and Settings makes it the main interface.
#   rg35xxsp: Kiln/ and dmenu.bin, at the root of the card that the stock
#     firmware mounts on /mnt/mmc. The firmware's dmenu_ln runs that
#     dmenu.bin in place of the stock frontend, so Kiln is the frontend at
#     the next boot.
# Kiln's updater (src/net/update.rs) reads the same zip.
# onion/kiln-update.sh or rg35xxsp/kiln-update.sh, when there is one, goes
# to the root of the zip. The updater runs it before it puts the files in
# place, for a release that needs more than new files (src/net/update.rs). It
# stays at the root of the zip in every release, so that any updater finds
# it.
# With a folder as the last argument, the script copies the files into that
# folder in place of making a zip.
# Usage: tools/package.sh <miyoo|rg35xxsp> <binary> <out.zip|folder/>
set -euo pipefail
usage="usage: $0 <miyoo|rg35xxsp> <binary> <out.zip|folder/>"
device="${1:?$usage}"
bin="$(realpath "${2:?$usage}")"
out="${3:?$usage}"
here="$(cd "$(dirname "$0")/.." && pwd)"

case "$out" in
*/)
    stage="$(realpath -m "$out")"
    mkdir -p "$stage"
    zip=
    ;;
*)
    zip="$(realpath -m "$out")"
    stage="$(mktemp -d)"
    trap 'rm -rf "$stage"' EXIT
    ;;
esac

case "$device" in
miyoo)
    # The name has no spaces because Onion's runtime.sh splits
    # cmd_to_run.sh on spaces to find the app's full_resolution flag.
    app="$stage/App/Kiln"
    mkdir -p "$app/home"
    # Mozilla's CA bundle, as packaged by curl. Neither Miyoo firmware has a
    # CA store.
    if [ ! -s "$here/onion/cacert.pem" ]; then
        curl -sfL https://curl.se/ca/cacert.pem -o "$here/onion/cacert.pem"
    fi
    cp "$here"/onion/{config.json,icon.png,launch.sh,full_resolution,cacert.pem} "$app/"
    cp "$here"/onion/home/* "$app/home/"
    script="$here/onion/kiln-update.sh"
    ;;
rg35xxsp)
    app="$stage/Kiln"
    mkdir -p "$app"
    cp "$here"/rg35xxsp/dmenu.bin "$stage/"
    script="$here/rg35xxsp/kiln-update.sh"
    ;;
*)
    echo "$usage" >&2
    exit 1
    ;;
esac
[ ! -f "$script" ] || cp "$script" "$stage/kiln-update.sh"
cp "$here"/../LICENSE "$app/"
cp "$bin" "$app/kiln"
# Prints the version of a RetroArch core, which save sync reads
# (src/library/retroarch.rs, Core::identity).
make -s -C "$here"/coreinfo OUT="$(realpath -m "$app/kiln-coreinfo")"
mkdir -p "$app/fonts" "$app/meta"
# Kiln loads the fonts at run time (src/main.rs).
cp "$here"/../kiln-slintui/ui/fonts/{*.ttf,OFL.txt} "$app/fonts/"
# Release year, genre and developer of each game, from libretro-database
# (tools/gen-meta.py). The info panel reads them (src/meta/offline.rs).
cp "$here"/meta/*.tsv "$app/meta/"
find "$stage" -type f \( -name kiln -o -name kiln-coreinfo -o -name '*.sh' -o -name dmenu.bin -o -path '*/home/*' \) \
    -exec chmod 755 {} +

if [ -n "$zip" ]; then
    rm -f "$zip"
    (cd "$stage" && zip -q -9 -r -X "$zip" .)
    echo "$zip"
else
    echo "$stage"
fi
