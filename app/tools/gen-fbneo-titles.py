#!/usr/bin/env python3
"""Generate data/fbneo-<set>.tsv from the FBNeo DATs (libretro/FBNeo, dats/).

FBNeo sets name their zips by shortname (mslug.zip); the app shows and
searches the DAT description instead. The set is split: a clone's zip
lacks the parent's ROMs and Neo Geo games need neogeo.zip, so "romof" (the set
whose zip must be present too) is kept. Columns: name, title, romof, flags.
The flags are separated by commas: "bios" for BIOS/device sets that aren't
playable, "vertical" for games whose screen is vertical (the VARCADE folder).

Usage: tools/gen-fbneo-titles.py   (downloads the DATs, rewrites data/)
"""
import pathlib
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET

BASE = "https://raw.githubusercontent.com/libretro/FBNeo/master/dats/"
SETS = {
    "arcade": "FinalBurn Neo (ClrMame Pro XML, Arcade only).dat",
    "spectrum": "FinalBurn Neo (ClrMame Pro XML, ZX Spectrum Games only).dat",
}
OUT = pathlib.Path(__file__).resolve().parent.parent / "data"


def clean(s: str) -> str:
    return " ".join(s.split()).replace("\t", " ")


for key, dat in SETS.items():
    req = urllib.request.Request(BASE + urllib.parse.quote(dat), headers={"User-Agent": "kiln"})
    root = ET.fromstring(urllib.request.urlopen(req, timeout=120).read())
    rows = []
    for g in root.iter("game"):
        bios = g.get("isbios") == "yes" or g.get("isdevice") == "yes" or g.get("runnable") == "no"
        video = g.find("video")
        flags = []
        if bios:
            flags.append("bios")
        if video is not None and video.get("orientation") == "vertical":
            flags.append("vertical")
        rows.append("\t".join([
            g.get("name"),
            clean(g.findtext("description") or g.get("name")),
            g.get("romof") or "",
            ",".join(flags),
        ]))
    rows.sort()
    (OUT / f"fbneo-{key}.tsv").write_text("\n".join(rows) + "\n", encoding="utf-8")
    print(f"{key}: {len(rows)} entries")
