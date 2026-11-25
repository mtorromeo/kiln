#!/usr/bin/env python3
"""Generate meta/<system>.tsv: release year, genre, developer and more per game.

The source is libretro-database (github.com/libretro/libretro-database). Its
metadat/<field>/<System>.dat files are clrmamepro DATs with one field per
game. Cartridge systems key each game by the ROM's CRC32 ("rom ( crc X )"),
disc systems by its name or serial. The No-Intro and Redump DATs of the same
database give the file name for each CRC and serial, which is the name
Kiln's downloads use.

The systems are the sets of META_IDS, each written as meta/<id>.tsv with
ScreenScraper's system id, which is how Kiln looks them up. Their libretro
names are the thumbnail folders of that id in src/systems/kiln.rs. DB_NAMES
gives the database's name where it differs
from the thumbnails folder. The systems in TOSEC download TOSEC sets: their
games come from metadat/tosec/, which also has the year, month and publisher
of each game, and are keyed by the ROM file's stem as in the TOSEC zips.
For the other systems, a TOSEC DAT of the same name adds the year and the
publisher of each game whose CRC32 is in it.

ARCADE and ZXS download FBNeo sets, whose zips are named by shortname.
Their rows come from FBNeo's own XML DATs (FBNEO), keyed by shortname, with
the year and the manufacturer as the publisher. The vertical games of
VARCADE are rows of ARCADE, which Kiln reads for every arcade folder.

A multi-disc game has one row, named without its "(Disc 1)" tag, because
Onion's layout installs it as <name>.m3u.

Columns: name (file stem), crc32, year, month, genre, developer, publisher,
players, description. Tabs, newlines and backslashes in values are written as
\\t, \\n and \\\\. Rows are sorted by name.

NAOMI, ATOMISWAVE and PGM2 get their rows from tools/gen-mame-sets.py, which
reads MAME's listxml, and HBMAME from tools/gen-hbmame-sets.py; this script
leaves their files alone.

DOS downloads the Total DOS Collection, whose file names carry the year, the
publisher and the genre, as in "Chess (1981)(M.C. Rakaska) [Strategy, Chess]".
libretro's DOS DAT lists executables, not those games, so the rows of DOS come
from the names in the collection's .torrent file, given with --torrent.

Usage: tools/gen-meta.py [--torrent FILE] [system ...]
(downloads the DATs, rewrites meta/; DOS needs --torrent)
"""
import pathlib
import re
import sys
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "meta"
KILN_RS = ROOT / "src" / "systems" / "kiln.rs"
BASE = "https://raw.githubusercontent.com/libretro/libretro-database/master/"

# Thumbnails folder to libretro-database name, where they differ.
DB_NAMES = {"Atari - 8-bit": "Atari - 8-bit Family"}
# Systems whose download source is a TOSEC set.
TOSEC = {"A800", "ATARIST", "CPC"}
# Systems whose meta/<system>.tsv tools/gen-mame-sets.py writes.
MAME_SETS = {"NAOMI", "ATOMISWAVE", "PGM2", "HBMAME"}
FBNEO_BASE = "https://raw.githubusercontent.com/libretro/FBNeo/master/dats/"
# The sets this script makes and the ScreenScraper id each is written as.
META_IDS = {
    "A800": 43, "AMIGA": 64, "ARCADE": 75, "ATARI": 26, "ATARIST": 42, "COLECO": 48,
    "CPC": 65, "DOS": 135, "DREAMCAST": 23, "FAIRCHILD": 80, "FC": 3, "FDS": 106,
    "FIFTYTWOHUNDRED": 40, "GB": 9, "GBA": 12, "GBC": 10, "GG": 21, "INTELLIVISION": 115,
    "LYNX": 28, "MD": 1, "MS": 2, "MSX": 113, "N64": 14, "NDS": 15, "NGP": 82,
    "ODYSSEY": 104, "PCE": 31, "PCECD": 114, "PSP": 61, "PSX": 57, "SATELLAVIEW": 107,
    "SEGASGONE": 109, "SEVENTYEIGHTHUNDRED": 41, "SFC": 4, "SGFX": 105, "SUFAMI": 108,
    "SUPERVISION": 207, "THIRTYTWOX": 19, "VB": 11, "VECTREX": 102, "WS": 45, "ZXS": 76,
}
FBNEO = {
    "ARCADE": "FinalBurn Neo (ClrMame Pro XML, Arcade only).dat",
    "ZXS": "FinalBurn Neo (ClrMame Pro XML, ZX Spectrum Games only).dat",
}
FOLDERS = ["releaseyear", "releasemonth", "genre", "developer", "publisher", "maxusers", "libretro-dats"]
DISC = re.compile(r" \(Disc (\d+)\)")
COLUMNS = ["year", "month", "genre", "developer", "publisher", "players", "description"]
# Field names inside the blocks, mapped to columns. Some DATs, the
# PlayStation ones among them, carry every field in each block.
KEYS = {
    "releaseyear": "year",
    "releasemonth": "month",
    "genre": "genre",
    "developer": "developer",
    "publisher": "publisher",
    "users": "players",
    "description": "description",
}


def thumbs_map():
    """Set name to libretro names: the thumbnail folders of its system id
    in src/systems/kiln.rs."""
    by_id = {}
    for m in re.finditer(r'\b(?:a|disc)\((\d+), "[^"]*", &\[([^\]]*)\]', KILN_RS.read_text()):
        by_id[int(m.group(1))] = re.findall(r'"([^"]+)"', m.group(2))
    return {name: by_id.get(i, []) for name, i in META_IDS.items()}


def fetch(path: str):
    url = BASE + urllib.parse.quote(path)
    req = urllib.request.Request(url, headers={"User-Agent": "kiln"})
    try:
        return urllib.request.urlopen(req, timeout=120).read().decode("utf-8", "replace")
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return None
        raise


def unescape(s: str) -> str:
    return s.replace('\\"', '"').replace("\\\\", "\\")


STRING = r'"((?:[^"\\]|\\.)*)"'


def blocks(text: str):
    """Each game block as a dict of its top-level fields plus `crcs`."""
    for g in re.finditer(r"^game \(\s*\n(.*?)^\)", text, re.S | re.M):
        body = g.group(1)
        fields = {}
        for m in re.finditer(r"^\s*([a-z_]+) " + STRING + r"\s*$", body, re.M):
            fields.setdefault(m.group(1), unescape(m.group(2)))
        roms = []
        for rom in re.finditer(r"^\s*rom \((.*)\)\s*$", body, re.M):
            r = rom.group(1)
            name = re.search(r'\bname ' + STRING, r)
            crc = re.search(r"\bcrc ([0-9A-Fa-f]{8})", r)
            serial = re.search(r'\bserial ' + STRING, r)
            roms.append((
                unescape(name.group(1)) if name else None,
                crc.group(1).upper() if crc else None,
                serial.group(1) if serial else None,
            ))
        yield fields, roms


class Catalogue:
    """The games of one system: file stem, CRC and fields."""

    def __init__(self):
        self.games = {}  # stem -> dict
        self.by_crc = {}  # crc -> stem
        self.by_serial = {}  # serial -> stem
        self.by_name = {}  # game name -> stem

    def add_dat(self, text: str, disc: bool):
        for fields, roms in blocks(text):
            game = fields.get("name")
            if not game or not roms:
                continue
            # Cartridges: the ROM file's stem, as in the sets' zips. Discs:
            # the game name, which is the .cue/.m3u/.chd stem.
            if disc:
                stem = game
            else:
                rname = roms[0][0]
                stem = pathlib.PurePath(rname).stem if rname else game
            entry = self.games.setdefault(stem, {"crc": ""})
            if not disc and roms[0][1]:
                entry["crc"] = roms[0][1]
            self.by_name.setdefault(game, stem)
            for _, crc, serial in roms:
                if crc and not disc:
                    self.by_crc.setdefault(crc, stem)
            serial = fields.get("serial") or next((s for _, _, s in roms if s), None)
            if serial:
                for s in serial.split(","):
                    self.by_serial.setdefault(s.strip(), stem)

    def find(self, fields, roms, crc_only=False):
        for _, crc, _ in roms:
            if crc and crc in self.by_crc:
                return self.by_crc[crc]
        if crc_only:
            return None
        name = fields.get("name") or fields.get("comment")
        if name and name in self.by_name:
            return self.by_name[name]
        if name and name in self.games:
            return name
        serial = fields.get("serial") or next((s for _, _, s in roms if s), None)
        if serial:
            for s in serial.split(","):
                if s.strip() in self.by_serial:
                    return self.by_serial[s.strip()]
        return None

    def add_meta(self, text: str, crc_only=False):
        found = missed = 0
        for fields, roms in blocks(text):
            stem = self.find(fields, roms, crc_only)
            if stem is None:
                missed += 1
                continue
            found += 1
            entry = self.games[stem]
            for key, col in KEYS.items():
                v = fields.get(key)
                if v and col not in entry:
                    entry[col] = v
        return found, missed


def cell(v: str) -> str:
    return v.replace("\\", "\\\\").replace("\t", "\\t").replace("\r", "").replace("\n", "\\n").strip()


def build(system: str, names):
    cat = Catalogue()
    meta_files = []
    # TOSEC's fields come last, so they fill only the fields that the other
    # DATs leave empty.
    tosec_files = []
    for name in names:
        name = DB_NAMES.get(name, name)
        extra = None
        if system in TOSEC:
            dat = fetch(f"metadat/tosec/{name}.dat")
            disc = False
            if dat:
                meta_files.append(("tosec", dat))
        else:
            dat = fetch(f"metadat/no-intro/{name}.dat")
            disc = dat is None
            if disc:
                dat = fetch(f"metadat/redump/{name}.dat")
            else:
                extra = fetch(f"metadat/tosec/{name}.dat")
        if dat is None:
            print(f"{system}: no DAT for {name}", file=sys.stderr)
            continue
        cat.add_dat(dat, disc)
        for folder in FOLDERS:
            text = fetch(f"metadat/{folder}/{name}.dat")
            if text:
                meta_files.append((folder, text))
        if extra:
            tosec_files.append(("tosec-crc", extra))
    meta_files += tosec_files
    found = missed = 0
    # An extra TOSEC DAT matches by CRC32 only: libretro renames its games
    # in the No-Intro style, so a name can belong to another dump.
    for folder, text in meta_files:
        f, m = cat.add_meta(text, crc_only=folder == "tosec-crc")
        found += f
        missed += m
    rows = {}
    for stem, entry in cat.games.items():
        if not any(entry.get(c) for c in COLUMNS):
            continue
        # A multi-disc game is installed as <Base>.m3u (Onion's layout), so
        # disc 1 gives the row for the name without "(Disc 1)".
        disc = DISC.search(stem)
        if disc:
            if disc.group(1) != "1":
                continue
            stem = DISC.sub("", stem, count=1)
            if stem in cat.games:
                continue
        rows[stem] = [stem, entry.get("crc", "")] + [cell(entry.get(c, "")) for c in COLUMNS]
    rows = list(rows.values())
    rows.sort(key=lambda r: r[0])
    print(f"{system}: {len(rows)} games with data ({found} matched, {missed} not)", file=sys.stderr)
    return rows


def build_fbneo(system: str):
    """Rows of an FBNeo set, keyed by shortname. BIOS and device sets have
    no row."""
    url = FBNEO_BASE + urllib.parse.quote(FBNEO[system])
    req = urllib.request.Request(url, headers={"User-Agent": "kiln"})
    root = ET.fromstring(urllib.request.urlopen(req, timeout=120).read())
    rows = []
    for g in root.iter("game"):
        if g.get("isbios") == "yes" or g.get("isdevice") == "yes" or g.get("runnable") == "no":
            continue
        year = (g.findtext("year") or "").strip()
        maker = (g.findtext("manufacturer") or "").strip()
        # FBNeo writes an unknown year as 19?? or 198?.
        if not year.isdigit():
            year = ""
        if not (year or maker):
            continue
        entry = {"year": year, "publisher": maker}
        rows.append([g.get("name"), ""] + [cell(entry.get(c, "")) for c in COLUMNS])
    rows.sort(key=lambda r: r[0])
    print(f"{system}: {len(rows)} games with data", file=sys.stderr)
    return rows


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


# "Title [tags] (1991)(Publisher) [Genre, Subgenre]"
TDC_NAME = re.compile(r"\((\d{4}|\d{2,3}x+)\)\(([^)]*)\)(?:.*\[([^\]]*)\])?\s*$")


def build_tdc(torrent: pathlib.Path):
    """Rows of the Total DOS Collection's games, from its file names."""
    info = bdecode(torrent.read_bytes())[0][b"info"]
    rows = []
    for f in info.get(b"files", []):
        parts = [p.decode("utf-8", "replace") for p in f[b"path"]]
        if parts[:3] != ["Total DOS Collection", "Games", "Files"] or not parts[-1].endswith(".zip"):
            continue
        stem = parts[-1][: -len(".zip")]
        m = TDC_NAME.search(stem)
        if not m:
            continue
        year = m.group(1) if m.group(1).isdigit() else ""
        entry = {"year": year, "publisher": m.group(2), "genre": m.group(3) or ""}
        rows.append([stem, ""] + [cell(entry.get(c, "")) for c in COLUMNS])
    rows.sort(key=lambda r: r[0])
    print(f"DOS: {len(rows)} games with data", file=sys.stderr)
    return rows


def main():
    OUT.mkdir(exist_ok=True)
    systems = thumbs_map()
    args = sys.argv[1:]
    torrent = None
    if args[:1] == ["--torrent"]:
        torrent = pathlib.Path(args[1])
        args = args[2:]
    wanted = args or sorted(systems)
    for system in wanted:
        if system in MAME_SETS:
            print(f"{system}: skipped, tools/gen-mame-sets.py or gen-hbmame-sets.py makes it", file=sys.stderr)
            continue
        if system == "DOS":
            if torrent is None:
                print("DOS: skipped, it needs --torrent", file=sys.stderr)
                continue
            rows = build_tdc(torrent)
        elif system in FBNEO:
            rows = build_fbneo(system)
        else:
            rows = build(system, systems[system])
        path = OUT / f"{META_IDS[system]}.tsv"
        if not rows:
            path.unlink(missing_ok=True)
            continue
        with open(path, "w", encoding="utf-8", newline="\n") as f:
            for r in rows:
                f.write("\t".join(r) + "\n")


if __name__ == "__main__":
    main()
