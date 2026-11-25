#!/usr/bin/env python3
"""Generate data/sbi.tsv: the LibCrypt SBI files of PlayStation discs.

Many PAL PlayStation discs have LibCrypt copy protection. The emulator reads
the protection's subchannel data from <disc>.sbi next to the disc's .cue.
The SBI files come from github.com/opsxcq/psx-cue-sbi-collection. Their
folders have emuparadise names with the serial in square brackets, such as
"Final Fantasy IX (E) (Disc 1) [SLES-02965]". The app installs Redump discs,
so libretro's Redump DAT maps each serial to the Redump names of its discs.

Columns: serial (letters and digits only), path (of the .sbi in the
repository), names (Redump names of the discs with that serial,
"|"-separated, empty when the DAT has none).

Usage: tools/gen-sbi.py [psx-cue-sbi-collection-master.zip]
       (without the zip, lists the repository through the GitHub API)
"""
import json
import pathlib
import re
import sys
import urllib.parse
import urllib.request
import zipfile

OUT = pathlib.Path(__file__).resolve().parent.parent / "data" / "sbi.tsv"
REPO = "opsxcq/psx-cue-sbi-collection"
DAT = ("https://raw.githubusercontent.com/libretro/libretro-database/master/metadat/redump/"
       + urllib.parse.quote("Sony - PlayStation.dat"))


def fetch(url: str) -> bytes:
    req = urllib.request.Request(url, headers={"User-Agent": "kiln"})
    return urllib.request.urlopen(req, timeout=120).read()


def sbi_paths(zip_path):
    """Paths of the .sbi files inside the repository."""
    if zip_path:
        with zipfile.ZipFile(zip_path) as z:
            names = z.namelist()
        # The archive's first folder is "<repo>-<branch>/".
        names = [n.split("/", 1)[1] for n in names if "/" in n]
    else:
        tree = json.loads(fetch(f"https://api.github.com/repos/{REPO}/git/trees/master?recursive=1"))
        if tree.get("truncated"):
            sys.exit("the GitHub tree listing is truncated: pass the repository's zip")
        names = [e["path"] for e in tree["tree"] if e["type"] == "blob"]
    return sorted(n for n in names if n.lower().endswith(".sbi"))


def serial_key(s: str) -> str:
    """"SLES-02965", "SLES_029.65" -> "SLES02965"."""
    return re.sub(r"[^A-Z0-9]", "", s.upper())


def dat_serials(text: str):
    """serial key -> Redump names of the discs with that serial."""
    out = {}
    for g in re.finditer(r'^game \(\n(.*?)^\)', text, re.S | re.M):
        body = g.group(1)
        name = re.search(r'^\s*name "(.*?)"\s*$', body, re.M)
        if not name:
            continue
        for serial in re.findall(r'\bserial "(.*?)"', body):
            for one in re.split(r"[,\s]+", serial):
                if one:
                    names = out.setdefault(serial_key(one), [])
                    if name.group(1) not in names:
                        names.append(name.group(1))
    return out


def main():
    zip_path = sys.argv[1] if len(sys.argv) > 1 else None
    paths = sbi_paths(zip_path)
    serials = dat_serials(fetch(DAT).decode("utf-8", "replace"))
    rows = {}
    unmatched = []
    for path in paths:
        m = re.search(r"\[([A-Z]{4}[-_ ]?\d{3}\.?\d{2})\]", pathlib.PurePosixPath(path).name)
        if not m:
            print(f"no serial in {path}", file=sys.stderr)
            continue
        key = serial_key(m.group(1))
        if key in rows:
            # One serial, several copies (CTR "EDC" and "No EDC"): the first.
            continue
        names = serials.get(key, [])
        if not names:
            unmatched.append(path)
        rows[key] = (path, names)
    with OUT.open("w", encoding="utf-8") as f:
        for key in sorted(rows):
            path, names = rows[key]
            f.write(f"{key}\t{path}\t{'|'.join(sorted(names))}\n")
    print(f"{len(rows)} serials, {len(rows) - len(unmatched)} with a Redump name; wrote {OUT}")
    for path in unmatched:
        print(f"  no Redump name: {path}")


if __name__ == "__main__":
    main()
