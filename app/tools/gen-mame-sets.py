#!/usr/bin/env python3
"""Generate data/mame-<set>.tsv and the meta files of the MAME sets.

NAOMI, ATOMISWAVE and PGM2 download games from MAME's split romset, which
holds every driver. Each data file lists the sets of one system: the games,
and the parent and BIOS sets they need. Kiln keeps only those zips of the
torrent, and queues a game's dependencies with it, as for FBNeo.

- NAOMI and ATOMISWAVE run on Flycast, so they get the games that both
  MAME's drivers (sega/naomi.cpp, sega/dc_atomiswave.cpp) and Flycast's
  game table (naomi_roms.cpp) have. NAOMI has the NAOMI, NAOMI 2 and NAOMI
  GD-ROM games.
- PGM2 gets every runnable machine of igs/pgm2.cpp.

A GD-ROM game also needs its CHD. MAME's merged CHD set keeps the disks of a
parent and of all its clones in the parent's folder. Flycast looks in the
game's folder and then in the parent's, so the disk is installed at the same
path, <parent>/<disk>.chd.

Columns of data/mame-<set>.tsv: name, title, romof, flags ("bios" for sets
that do not run alone), disks (the CHD paths, separated by commas).
Columns of meta/<system>.tsv: as tools/gen-meta.py writes them, with the
year and the manufacturer as the publisher.

The romset version must be the one of the download source. The split
set of March 2026 is MAME 0.286: its zips are the 0.286 machines with ROMs
of their own, and one more (3do).

The console's cores are older than the upstream code. --strings SYSTEM=FILE
names a file with the output of strings(1) on the core of SYSTEM, and keeps
only the games whose name is in it: for NAOMI and ATOMISWAVE also each CHD's
name, for PGM2 also each ROM file's name. On the RG35XXSP the cores are
in /mnt/vendor/deep/retro/cores/:
  strings -n 3 flycast_libretro.so > flycast.txt
  strings -n 3 mame2022xtreme_libretro.so > mame2022.txt

Usage: tools/gen-mame-sets.py VERSION [--xml FILE] [--strings SYSTEM=FILE ...]
  VERSION is MAME's release without the dot, such as 0286. Without --xml,
  the script downloads mame<VERSION>lx.zip from MAME's GitHub releases.
  Example: tools/gen-mame-sets.py 0286 --strings NAOMI=flycast.txt
    --strings ATOMISWAVE=flycast.txt --strings PGM2=mame2022.txt
"""
import io
import pathlib
import re
import sys
import urllib.request
import xml.etree.ElementTree as ET
import zipfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
DATA = ROOT / "data"
META = ROOT / "meta"
FLYCAST = "https://raw.githubusercontent.com/flyinghead/flycast/master/core/hw/naomi/naomi_roms.cpp"
NAOMI_DRIVER = "sega/naomi.cpp"
ATOMISWAVE_DRIVER = "sega/dc_atomiswave.cpp"
PGM2_DRIVER = "igs/pgm2.cpp"
# The meta file of each system, named by ScreenScraper's system id as Kiln
# reads it: PGM2 is a part of arcade's (75).
META_FILES = {"NAOMI": "56.tsv", "ATOMISWAVE": "53.tsv", "PGM2": "75-pgm2.tsv"}
# Columns of meta/<system>.tsv after name and crc32.
META_COLUMNS = ["year", "month", "genre", "developer", "publisher", "players", "description"]


def fetch(url: str) -> bytes:
    req = urllib.request.Request(url, headers={"User-Agent": "kiln"})
    return urllib.request.urlopen(req, timeout=300).read()


def flycast_games(text: str):
    """Names of the games in Flycast's table: the first string of each
    top-level block of `Games[]`."""
    text = re.sub(r"//[^\n]*", "", text)
    body = text[text.index("const Game Games[]") :]
    body = body[body.index("{") + 1 :]
    names = set()
    depth = 0
    for m in re.finditer(r'[{}]|"[^"]*"', body):
        tok = m.group(0)
        if tok == "{":
            depth += 1
            first = depth == 1
            continue
        if tok == "}":
            depth -= 1
            if depth < 0:
                break
            continue
        if depth == 1 and first:
            names.add(tok.strip('"'))
            first = False
    return names


def machines(xml):
    """The machines of a listxml, as dicts. Devices are left out."""
    out = {}
    for _, el in ET.iterparse(xml):
        if el.tag != "machine":
            continue
        if el.get("isdevice") != "yes":
            disks = [
                (d.get("name"), d.get("merge"))
                for d in el.findall("disk")
                if d.get("status") != "nodump" and d.get("optional") != "yes"
            ]
            out[el.get("name")] = {
                "title": " ".join((el.findtext("description") or el.get("name")).split()),
                "year": (el.findtext("year") or "").strip(),
                "maker": " ".join((el.findtext("manufacturer") or "").split()),
                "source": el.get("sourcefile") or "",
                "cloneof": el.get("cloneof"),
                "romof": el.get("romof"),
                "bios": el.get("isbios") == "yes" or el.get("runnable") == "no",
                "disks": disks,
                "roms": [
                    r.get("name")
                    for r in el.findall("rom")
                    if r.get("merge") is None and r.get("status") != "nodump"
                ],
            }
        el.clear()
    return out


def chain(ms, name):
    """`name`, then the sets its zip needs, nearest first."""
    out = [name]
    cur = ms[name]["romof"]
    while cur and cur in ms and cur not in out:
        out.append(cur)
        cur = ms[cur]["romof"]
    return out


def disk_paths(ms, name):
    """The CHD paths of `name` in the merged set: <parent>/<disk>.chd. A
    merged set keeps the disks of every clone in the folder of the parent;
    a clone's disk that is the parent's has the parent's name (merge)."""
    paths = []
    parent = name
    while ms[parent]["cloneof"] in ms:
        parent = ms[parent]["cloneof"]
    for disk, merge in ms[name]["disks"]:
        paths.append(f"{parent}/{merge or disk}.chd")
    return paths


def write(system: str, key: str, ms, games):
    sets = set()
    for g in games:
        sets.update(chain(ms, g))
    rows = []
    for name in sorted(sets):
        m = ms[name]
        flags = "bios" if m["bios"] or name not in games else ""
        rows.append("\t".join([name, m["title"], m["romof"] or "", flags, ",".join(disk_paths(ms, name))]))
    (DATA / f"mame-{key}.tsv").write_text("\n".join(rows) + "\n", encoding="utf-8")
    meta = []
    for name in sorted(games):
        m = ms[name]
        year = m["year"] if m["year"].isdigit() else ""
        fields = {"year": year, "publisher": m["maker"]}
        if year or m["maker"]:
            meta.append("\t".join([name, ""] + [fields.get(c, "") for c in META_COLUMNS]))
    (META / META_FILES[system]).write_text("\n".join(meta) + "\n", encoding="utf-8")
    disks = sum(1 for g in games if ms[g]["disks"])
    print(f"{system}: {len(games)} games ({disks} with a CHD), {len(sets)} sets", file=sys.stderr)


def known(ms, system, games, strings):
    """The games of `games` that the core of `system` knows, by the
    strings(1) of the core: the set's name, and the CHD names (Flycast) or
    the ROM names (MAME 2022)."""
    if system not in strings:
        return games
    text = set(strings[system])
    keep = set()
    for g in games:
        names = [g]
        if system == "PGM2":
            names += ms[g]["roms"]
        else:
            names += [d for d, _ in ms[g]["disks"]]
        if all(n in text for n in names):
            keep.add(g)
    dropped = sorted(games - keep)
    if dropped:
        print(f"{system}: the core lacks {' '.join(dropped)}", file=sys.stderr)
    return keep


def main():
    args = sys.argv[1:]
    if not args or not args[0].isdigit():
        sys.exit(__doc__.split("Usage: ")[1])
    version = args[0]
    xml_path = None
    strings = {}
    rest = args[1:]
    while rest:
        if rest[0] == "--xml":
            xml_path = rest[1]
        elif rest[0] == "--strings":
            system, path = rest[1].split("=", 1)
            strings[system] = pathlib.Path(path).read_text(errors="replace").splitlines()
        else:
            sys.exit(f"unknown argument {rest[0]}")
        rest = rest[2:]
    if xml_path:
        xml = open(xml_path, "rb")
    else:
        url = f"https://github.com/mamedev/mame/releases/download/mame{version}/mame{version}lx.zip"
        z = zipfile.ZipFile(io.BytesIO(fetch(url)))
        xml = z.open(z.namelist()[0])
    ms = machines(xml)
    flycast = flycast_games(fetch(FLYCAST).decode("utf-8"))

    def runnable(name):
        return not ms[name]["bios"]

    def flycast_driver(driver):
        return {n for n, m in ms.items() if m["source"] == driver and n in flycast and runnable(n)}

    naomi = flycast_driver(NAOMI_DRIVER)
    aw = flycast_driver(ATOMISWAVE_DRIVER)
    pgm2 = {n for n, m in ms.items() if m["source"] == PGM2_DRIVER and runnable(n)}
    missing = sorted(flycast - naomi - aw - {n for n, m in ms.items() if m["source"] == "sega/segasp.cpp"})
    if missing:
        print(f"In Flycast, not offered: {' '.join(missing)}", file=sys.stderr)
    write("NAOMI", "naomi", ms, known(ms, "NAOMI", naomi, strings))
    write("ATOMISWAVE", "atomiswave", ms, known(ms, "ATOMISWAVE", aw, strings))
    write("PGM2", "pgm2", ms, known(ms, "PGM2", pgm2, strings))


if __name__ == "__main__":
    main()
