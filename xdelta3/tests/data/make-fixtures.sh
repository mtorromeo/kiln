#!/bin/sh
# Makes the test fixtures: a source, a target, and the xdelta3 patches
# from one to the other with each secondary compressor.
#
# Needs xdelta3 3.1.0 built with LZMA, DJW and FGK, as its configure
# script does with liblzma installed: ./configure --with-liblzma && make
# Usage: tests/data/make-fixtures.sh /path/to/xdelta3
set -eu
xd=${1:?usage: make-fixtures.sh /path/to/xdelta3}
cd "$(dirname "$0")"

# Text-like data, so the Huffman coders get skewed frequencies; the target
# changes words, adds new text and moves blocks, so every section has
# enough bytes for several DJW groups.
python3 - <<'PY'
import random
rnd = random.Random(20261109)
words = [w.encode() for w in (
    "the of and to in is was for on that with as by at from his her an "
    "patch disc track sector window header source target delta copy run add "
    "Kiln Onion Miyoo xdelta huffman group selector prefix 0123456789"
).split()]
def text(n):
    out = bytearray()
    while len(out) < n:
        out += rnd.choice(words) + rnd.choice([b" ", b" ", b", ", b".\n"])
    return bytes(out[:n])
source = text(96 * 1024)
target = bytearray(source)
for _ in range(400):
    at = rnd.randrange(len(target) - 64)
    target[at:at + rnd.randrange(1, 32)] = text(rnd.randrange(1, 48))
for _ in range(6):
    at = rnd.randrange(len(target))
    target[at:at] = bytes(rnd.randrange(256) for _ in range(rnd.randrange(500, 3000)))
a, b = rnd.randrange(len(target) // 2), rnd.randrange(len(target) // 2, len(target) - 4096)
target[a:a + 4096], target[b:b + 4096] = target[b:b + 4096], target[a:a + 4096]
open("source.bin", "wb").write(source)
open("target.bin", "wb").write(bytes(target))
PY

for s in none lzma djw fgk; do
    "$xd" -e -f -S "$s" -W 32768 -s source.bin target.bin "$s.xdelta"
done
