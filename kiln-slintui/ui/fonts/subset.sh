#!/bin/sh
# Regenerates NotoSans-UI.ttf, Kiln's main font, from a full Noto Sans
# Regular: Latin with the Vietnamese letters, Greek, Cyrillic and a few
# symbols. Kiln loads it at run time from App/Kiln/fonts/; the other scripts
# come from the fonts of subset-scripts.sh and from Onion's wqy-microhei.ttc.
# Usage: ./subset.sh [/usr/share/fonts/noto/NotoSans-Regular.ttf]
set -e
src="${1:-/usr/share/fonts/noto/NotoSans-Regular.ttf}"
cd "$(dirname "$0")"
pyftsubset "$src" --output-file=NotoSans-UI.ttf \
    --unicodes="U+0020-007E,U+00A0-017F,U+01A0-01B0,U+0300-036F,U+0370-03FF,U+0400-052F,U+1E00-1EFF,U+2010-2027,U+2030-203A,U+20AC,U+2190-2193,U+2212,U+2022" \
    --layout-features='*' --no-hinting
