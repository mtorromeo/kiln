#!/usr/bin/env python3
"""Generate data/zones.tsv: the time zones of the stock Miyoo firmware.

The stock Miyoo firmware has no zoneinfo files, and its root filesystem is
read-only. musl also takes a POSIX TZ string such as "CET-1CEST,M3.5.0,
M10.5.0/3", which needs no file. Each TZif file of version 2 or later ends
with that string for the zone's current rules, so this script reads it from
the zoneinfo of the computer that runs it.

Columns: zone (from zone.tab, "Region/City"), TZ string.

Usage: tools/gen-zones.py [zoneinfo folder, default /usr/share/zoneinfo]
"""
import pathlib
import sys

OUT = pathlib.Path(__file__).resolve().parent.parent / "data" / "zones.tsv"


def footer(path):
    data = path.read_bytes()
    if not data.startswith(b"TZif") or data[4:5] < b"2":
        return None
    # The footer is the text between the last two newlines.
    end = data.rstrip(b"\n").rfind(b"\n")
    tz = data[end + 1:].strip().decode("ascii")
    return tz or None


def main():
    root = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else "/usr/share/zoneinfo")
    zones = set()
    for line in (root / "zone.tab").read_text().splitlines():
        if line.startswith("#") or not line.strip():
            continue
        zone = line.split("\t")[2]
        if "/" in zone:
            zones.add(zone)
    rows = []
    for zone in sorted(zones):
        tz = footer(root / zone)
        if tz is None:
            print(f"{zone}: no TZ string", file=sys.stderr)
            continue
        rows.append(f"{zone}\t{tz}\n")
    OUT.write_text("".join(rows))
    print(f"{OUT}: {len(rows)} zones")


if __name__ == "__main__":
    main()
