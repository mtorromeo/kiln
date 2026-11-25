#!/usr/bin/env python3
"""Generate data/hbmame.tsv and meta/75-hbmame.tsv for the HBMAME folder.

The RG35XXSP's HBMAME folder runs NebulARM Legacy
(nebularm_legacy_libretro.so), a 2020 emulator from the FB Alpha line, not
HBMAME. The HBMAME set is merged: one zip per parent game holds the
original game and every HBMAME hack of it, and a hack has no zip of its own.
NebulARM starts a zip by its name, so it runs the original game in it. The
folder gets the merged zips whose name is a set that NebulARM knows, by the
strings(1) of the core.

A Neo Geo game needs neogeo.zip, which the torrent has in its BIOS folder.
Neo Geo games are the sets whose romof is neogeo in data/fbneo-arcade.tsv,
which uses the same shortnames.

Titles, years and developers come from libretro's HBMAME DAT (dat/HBMAME.dat).

Columns of data/hbmame.tsv: as data/mame-<set>.tsv (tools/gen-mame-sets.py):
name, title, romof, flags, disks. Columns of meta/75-hbmame.tsv: as
tools/gen-meta.py writes them.

Usage: tools/gen-hbmame-sets.py TORRENT STRINGS
  TORRENT is the .torrent file of the HBMAME set. STRINGS is the output of
  strings -n 3 on the RG35XXSP's core
  /mnt/vendor/deep/retro/cores/nebularm_legacy_libretro.so.
"""
import pathlib
import re
import sys
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
DATA = ROOT / "data"
META = ROOT / "meta"
DAT = "https://raw.githubusercontent.com/libretro/libretro-database/master/dat/HBMAME.dat"
MERGED = "HBMAME/ROMs (merged)/"
META_COLUMNS = ["year", "month", "genre", "developer", "publisher", "players", "description"]


def bdecode(b: bytes, i: int = 0):
    """One bencoded value of `b` at `i`, and the index after it."""
    c = b[i : i + 1]
    if c == b"i":
        j = b.index(b"e", i)
        return int(b[i + 1 : j]), j + 1
    if c in (b"l", b"d"):
        i += 1
        items = []
        while b[i : i + 1] != b"e":
            v, i = bdecode(b, i)
            items.append(v)
        if c == b"l":
            return items, i + 1
        return dict(zip(items[::2], items[1::2])), i + 1
    j = b.index(b":", i)
    n = int(b[i:j])
    return b[j + 1 : j + 1 + n], j + 1 + n


def merged_zips(torrent: pathlib.Path):
    """Stems of the zips in the torrent's merged folder."""
    info = bdecode(torrent.read_bytes())[0][b"info"]
    out = set()
    for f in info[b"files"]:
        path = "/".join(p.decode("utf-8", "replace") for p in f[b"path"])
        if path.startswith(MERGED) and path.endswith(".zip") and "/" not in path[len(MERGED) :]:
            out.add(path[len(MERGED) : -len(".zip")])
    return out


def dat_games(text: str):
    """Zip stem to (title, year, developer), from a clrmamepro DAT."""
    out = {}
    for g in re.finditer(r"^game \(\s*\n(.*?)^\)", text, re.S | re.M):
        body = g.group(1)
        rom = re.search(r'rom \( name "?([^" ]+)\.zip', body)
        if not rom:
            continue

        def field(key):
            m = re.search(rf'^\s*{key} "?([^"\n]*)"?\s*$', body, re.M)
            return m.group(1).strip() if m else ""

        out.setdefault(rom.group(1), (field("name"), field("releaseyear"), field("developer")))
    return out


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__.split("Usage: ")[1])
    zips = merged_zips(pathlib.Path(sys.argv[1]))
    core = set(pathlib.Path(sys.argv[2]).read_text(errors="replace").splitlines())
    req = urllib.request.Request(DAT, headers={"User-Agent": "kiln"})
    dat = dat_games(urllib.request.urlopen(req, timeout=120).read().decode("utf-8", "replace"))
    fbneo = {}
    for line in (DATA / "fbneo-arcade.tsv").read_text(encoding="utf-8").splitlines():
        f = line.split("\t")
        fbneo[f[0]] = f[2] if len(f) > 2 else ""
    games = sorted(z for z in zips if z in core and z != "neogeo")
    rows = []
    meta = []
    for name in games:
        title, year, dev = dat.get(name, (name, "", ""))
        romof = "neogeo" if fbneo.get(name) == "neogeo" else ""
        rows.append("\t".join([name, title or name, romof, "", ""]))
        fields = {"year": year if year.isdigit() else "", "developer": dev}
        if fields["year"] or dev:
            meta.append("\t".join([name, ""] + [fields.get(c, "") for c in META_COLUMNS]))
    rows.append("\t".join(["neogeo", "Neo-Geo BIOS", "", "bios", ""]))
    rows.sort()
    (DATA / "hbmame.tsv").write_text("\n".join(rows) + "\n", encoding="utf-8")
    (META / "75-hbmame.tsv").write_text("\n".join(meta) + "\n", encoding="utf-8")
    neo = sum(1 for r in rows if r.split("\t")[2] == "neogeo")
    print(f"HBMAME: {len(games)} games, {neo} of them Neo Geo games", file=sys.stderr)


if __name__ == "__main__":
    main()
