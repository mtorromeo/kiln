#!/bin/sh
# Regenerates the fallback fonts for the scripts that Onion's
# wqy-microhei.ttc lacks or draws badly, from Noto fonts (OFL, see OFL.txt):
#   NotoSansArabic-UI.ttf   Arabic, from NotoSansArabic-Regular.ttf
#   NotoSansBengali-UI.ttf  Bengali, from NotoSansBengali-Regular.ttf
#   NotoSansKR-Hangul.ttf   the 2350 Hangul syllables of KS X 1001 and the
#                           jamo, from the variable NotoSansKR[wght].ttf at
#                           weight 400. wqy-microhei's Hangul advances are
#                           256 of 2048 units, so its syllables overlap.
# Each font keeps only its own script, so it never replaces wqy-microhei's
# glyphs for Chinese and Japanese. Needs fontTools (pyftsubset).
# Usage: ./subset-scripts.sh <dir with the three source fonts>
# Sources: https://github.com/notofonts/notofonts.github.io (fonts/*/hinted/ttf)
# and https://github.com/google/fonts (ofl/notosanskr).
set -e
src="${1:?usage: $0 <dir with the source fonts>}"
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

pyftsubset "$src/NotoSansArabic-Regular.ttf" --output-file=NotoSansArabic-UI.ttf \
    --unicodes="U+0600-06FF,U+0750-077F,U+08A0-08FF,U+FB50-FDFF,U+FE70-FEFF,U+200C-200F,U+25CC" \
    --layout-features='*' --no-hinting
pyftsubset "$src/NotoSansBengali-Regular.ttf" --output-file=NotoSansBengali-UI.ttf \
    --unicodes="U+0980-09FF,U+0964-0965,U+200C-200D,U+25CC" \
    --layout-features='*' --no-hinting

python3 -m fontTools.varLib.instancer "$src/NotoSansKR[wght].ttf" wght=400 \
    --update-name-table -q -o "$tmp/kr.ttf"
python3 -c '
import sys
out = []
for a in range(0xB0, 0xC9):
    for b in range(0xA1, 0xFF):
        try:
            out.append(bytes([a, b]).decode("euc-kr"))
        except UnicodeDecodeError:
            pass
sys.stdout.write("".join(out))
' > "$tmp/ksx1001.txt"
pyftsubset "$tmp/kr.ttf" --output-file=NotoSansKR-Hangul.ttf \
    --text-file="$tmp/ksx1001.txt" --unicodes="U+1100-11FF,U+3130-318F" \
    --layout-features='*' --no-hinting
