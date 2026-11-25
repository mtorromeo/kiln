#!/usr/bin/env python3
"""Generate the .kiln-patches.tsv files of a tree of download sources: ROM hacks and translations from romhacking.net.

The source is RHDN's own export (torrent "Internet Archive -
romhacking_net", file romhacking.sql.zip). The dump is frozen (2024-08-01),
so this runs once. Fetch the SQL with any BitTorrent client, selecting only
that file, or with the network test fetches_the_sql_and_disc_samples, which
writes $TMPDIR/rangefetch-net/romhacking.sql.zip.

Each hack/translation names its base ROM in free text (`rominfo`), mostly as
CRC32/SHA-1 hashes, sometimes with a No-Intro name. Hashes are resolved to
No-Intro names through libretro-database's DATs, which is how the app finds
the game in the No-Intro sets. PlayStation games are Redump discs: the DAT
lists each disc's data track (hashes, size) and serial, and the text names
the disc by those, by MD5 or by its serial. Mega CD, PC Engine CD and Neo
Geo CD games are Redump discs too.

The patches are entries of rhdn_20240801.zip (12.5 GB, same torrent). Its
central directory (--cd, 11 MB) gives each entry's position, so the app reads
just the pieces holding one patch. Get it with the network test:
  cargo test --target x86_64-unknown-linux-gnu fetches_a_patch_from_the_rhdn_dump -- --ignored
which writes $TMPDIR/rangefetch-net/rhdn-cd.bin.

Each ROM folder of the tree gets the patches of its system, in
<out>/<console>/Roms/<folder>/.kiln-patches.tsv, for both consoles. The
folder's .kiln.toml must have a
[[patches]] table with catalogue = ".kiln-patches.tsv"; this script does not
write it.

Columns: src, kind (h hack / t translation), id, title, version, info (hack category or translation status), lang, base (No-Intro
name), crc32 (of the base ROM, file or headerless), ext (the patch's file
extension), then entry_crc (CRC-32 of the patch's entry in rhdn_20240801.zip,
the key the app finds it by in the zip's central directory). The catalogue
keeps no path, offset or size: the zip's directory gives those. Disc systems
add a last column, the discs of the game: "<disc name>|<data track file>|<crc32>|<size>",
";"-separated. For a multi-disc game, base is the name without "(Disc N)", as its .m3u.

Usage: tools/gen-patches.py romhacking.sql[.zip] --cd rhdn-cd.bin <sources dir>
       (downloads the DATs, rewrites the .kiln-patches.tsv files)
"""
import argparse
import struct
import collections
import html
import pathlib
import re
import sys
import unicodedata
import urllib.parse
import urllib.request
import zipfile

# Onion system id -> ROM folder, per console, for every system this script
# can emit. None: the console has no such system, and its patches are left out.
FOLDERS = {
    "miyoo": {
        "FC": "FC", "PCE": "PCE", "FDS": "FDS", "GB": "GB", "GBC": "GBC", "SFC": "SFC",
        "GBA": "GBA", "MD": "MD", "GG": "GG", "NGP": "NGP", "MSX": "MSX", "WS": "WS", "MS": "MS",
        "NDS": "NDS", "THIRTYTWOX": "THIRTYTWOX", "VB": "VB", "SEGASGONE": "SEGASGONE",
        "ATARI": "ATARI", "POKE": "POKE", "FIFTYTWOHUNDRED": "FIFTYTWOHUNDRED",
        "SEVENTYEIGHTHUNDRED": "SEVENTYEIGHTHUNDRED", "SGFX": "SGFX", "LYNX": "LYNX",
        "COLECO": "COLECO", "PCECD": "PCECD", "NEOCD": "NEOCD", "PSX": "PS", "SEGACD": "SEGACD",
    },
    "rg35xxsp": {
        "FC": "FC", "PCE": "PCE", "FDS": "FDS", "GB": "GB", "GBC": "GBC", "SFC": "SFC",
        "GBA": "GBA", "MD": "MD", "GG": "GG", "NGP": "NGP", "MSX": "MSX", "WS": "WS", "MS": "SMS",
        "NDS": "NDS", "THIRTYTWOX": "SEGA32X", "VB": "VB", "SEGASGONE": None,
        "ATARI": "A2600", "POKE": "POKE", "FIFTYTWOHUNDRED": "A5200",
        "SEVENTYEIGHTHUNDRED": "A7800", "SGFX": None, "LYNX": "LYNX",
        "COLECO": None, "PCECD": "PCECD", "NEOCD": "NEOCD", "PSX": "PS", "SEGACD": "MDCD",
    },
}
DAT_BASE = "https://raw.githubusercontent.com/libretro/libretro-database/master/metadat/"

# RHDN console id -> (Onion system ids, libretro No-Intro DATs). RHDN's "Game
# Boy" covers GB and GBC: the matching DAT decides.
CONSOLES = {
    1: (["FC"], ["Nintendo - Nintendo Entertainment System"]),
    4: (["PCE"], ["NEC - PC Engine - TurboGrafx 16"]),
    7: (["FDS"], ["Nintendo - Family Computer Disk System"]),
    8: (["GB", "GBC"], ["Nintendo - Game Boy", "Nintendo - Game Boy Color"]),
    9: (["SFC"], ["Nintendo - Super Nintendo Entertainment System"]),
    10: (["GBA"], ["Nintendo - Game Boy Advance"]),
    11: (["MD"], ["Sega - Mega Drive - Genesis"]),
    12: (["GG"], ["Sega - Game Gear"]),
    16: (["NGP", "NGP"], ["SNK - Neo Geo Pocket Color", "SNK - Neo Geo Pocket"]),
    19: (["MSX", "MSX"], ["Microsoft - MSX", "Microsoft - MSX2"]),
    21: (["WS", "WS"], ["Bandai - WonderSwan", "Bandai - WonderSwan Color"]),
    22: (["MS"], ["Sega - Master System - Mark III"]),
    23: (["NDS"], ["Nintendo - Nintendo DS"]),
    31: (["THIRTYTWOX"], ["Sega - 32X"]),
    32: (["VB"], ["Nintendo - Virtual Boy"]),
    34: (["SEGASGONE"], ["Sega - SG-1000"]),
    37: (["ATARI"], ["Atari - 2600"]),
    41: (["POKE"], ["Nintendo - Pokemon Mini"]),
    42: (["FIFTYTWOHUNDRED"], ["Atari - 5200"]),
    43: (["SEVENTYEIGHTHUNDRED"], ["Atari - 7800"]),
    45: (["SGFX"], ["NEC - PC Engine SuperGrafx"]),
    52: (["LYNX"], ["Atari - Lynx"]),
    53: (["COLECO"], ["Coleco - ColecoVision"]),
}
# RHDN console id -> (Onion system id, libretro Redump DAT).
DISC_CONSOLES = {
    5: ("PCECD", "NEC - PC Engine CD - TurboGrafx-CD"),
    15: ("NEOCD", "SNK - Neo Geo CD"),
    17: ("PSX", "Sony - PlayStation"),
    29: ("SEGACD", "Sega - Mega-CD - Sega CD"),
}


def sql_rows(text: str, table: str):
    """Rows of `table` from a MySQL dump, as dicts."""
    m = re.search(r"CREATE TABLE `%s` \((.*?)\n\)" % re.escape(table), text, re.S)
    cols = re.findall(r"^\s*`([^`]+)`", m.group(1), re.M)
    esc = {"n": "\n", "r": "\r", "t": "\t", "0": "\0"}
    for m in re.finditer(r"INSERT INTO `%s` [^V]*VALUES\s*" % re.escape(table), text):
        i = m.end()
        while True:
            while text[i] in " \n\r\t":
                i += 1
            assert text[i] == "(", text[i:i + 40]
            i += 1
            row = []
            while True:
                while text[i] in " \n\r\t":
                    i += 1
                if text[i] == "'":
                    i += 1
                    s = []
                    while True:
                        ch = text[i]
                        if ch == "\\":
                            s.append(esc.get(text[i + 1], text[i + 1]))
                            i += 2
                        elif ch == "'":
                            if text[i + 1] == "'":
                                s.append("'")
                                i += 2
                            else:
                                i += 1
                                break
                        else:
                            s.append(ch)
                            i += 1
                    row.append("".join(s))
                else:
                    j = i
                    while text[i] not in ",)":
                        i += 1
                    v = text[j:i].strip()
                    row.append(None if v == "NULL" else v)
                while text[i] in " \n\r\t":
                    i += 1
                if text[i] == ",":
                    i += 1
                    continue
                i += 1
                break
            yield dict(zip(cols, row))
            while text[i] in " \n\r\t":
                i += 1
            if text[i] == ";":
                break
            assert text[i] == ","
            i += 1


def read_sql(path: pathlib.Path) -> str:
    if path.suffix == ".zip":
        with zipfile.ZipFile(path) as z:
            name = next(n for n in z.namelist() if n.endswith(".sql"))
            return z.read(name).decode("utf-8", "replace")
    return path.read_text("utf-8", "replace")


def fetch_dat(name: str, kind: str = "no-intro") -> str:
    url = DAT_BASE + kind + "/" + urllib.parse.quote(name + ".dat")
    req = urllib.request.Request(url, headers={"User-Agent": "kiln"})
    return urllib.request.urlopen(req, timeout=120).read().decode("utf-8", "replace")


class Dat:
    """Hash and name lookups over one or more clrmamepro DATs."""

    def __init__(self):
        self.by_crc = {}
        self.by_sha1 = {}
        self.names = {}  # lowercase name -> (name, crc, system index)

    def add(self, text: str, which: int):
        for g in re.finditer(r'^game \(\n(.*?)^\)', text, re.S | re.M):
            body = g.group(1)
            for rom in re.finditer(r'rom \((.*?)\)\s*$', body, re.M):
                r = rom.group(1)
                # The ROM file's name, as in the sets' zips: the game name
                # in libretro's DATs drops tags like "(Aftermarket)".
                name = re.search(r'\bname "(.*?)" size', r)
                if not name:
                    continue
                name = pathlib.PurePath(name.group(1)).stem
                crc = re.search(r"\bcrc ([0-9A-Fa-f]{8})", r)
                sha1 = re.search(r"\bsha1 ([0-9A-Fa-f]{40})", r)
                crc = crc.group(1).upper() if crc else ""
                if crc:
                    self.by_crc.setdefault(crc, (name, crc, which))
                if sha1:
                    self.by_sha1.setdefault(sha1.group(1).upper(), (name, crc, which))
                self.names.setdefault(name.lower(), (name, crc, which))


NAME_LINE = re.compile(r"^(?:(?:Database match|Name|File(?: name)?|ROM):\s*)?(.+?)(?:\.[A-Za-z0-9]{2,4})?(?:\s*-\s*NO-?INTRO)?\s*$", re.I)


# GoodTools region codes -> No-Intro regions.
GOOD_REGIONS = {
    "U": "USA", "J": "Japan", "E": "Europe", "W": "World", "JU": "Japan, USA", "UJ": "Japan, USA",
    "UE": "USA, Europe", "EU": "USA, Europe", "JUE": "World", "UEJ": "World", "F": "France",
    "G": "Germany", "S": "Spain", "I": "Italy", "K": "Korea", "A": "Australia", "B": "Brazil",
    "C": "China", "H": "Netherlands", "SW": "Sweden", "EB": "Europe", "4": "USA, Brazil",
}


def goodtools_names(line: str):
    """No-Intro names a GoodTools-style name ("Game (U) (PRG1) [!].nes") may have."""
    line = re.sub(r"\.[A-Za-z0-9]{2,4}\b.*$", "", line)  # extension and anything after
    line = re.sub(r"\s*\[[^\]]*\]", "", line)  # [!], [h1], [U]...
    m = re.match(r"^(.*?)\s*\(([A-Z0-9]{1,3})\)(.*)$", line)
    if not m:
        return []
    title, region, rest = m.group(1).strip(), GOOD_REGIONS.get(m.group(2)), m.group(3)
    if not region:
        return []
    rev = re.search(r"\((?:PRG|REV|V1\.)\s*([0-9A-Z])\)", rest, re.I)
    base = f"{title} ({region})"
    out = []
    if rev and rev.group(1) not in "0A":
        out.append(f"{base} (Rev {rev.group(1)})")
    out.append(base)
    return out


def resolve(rominfo: str, dat: Dat):
    """(No-Intro name, CRC32, DAT index) of the base ROM, or None."""
    rominfo = html.unescape(rominfo)
    sha1s = [s.upper() for s in re.findall(r"\b[0-9A-Fa-f]{40}\b", rominfo)]
    # Some CRCs lost their leading zeros ("CRC32: D6BD840").
    crcs = [c.upper().zfill(8) for c in re.findall(r"CRC-?32[^:\n]*:\s*`?(?:0x)?([0-9A-Fa-f]{5,8})\b", rominfo, re.I)]
    for s in sha1s:
        if s in dat.by_sha1:
            return dat.by_sha1[s]
    for c in crcs:
        if c in dat.by_crc:
            return dat.by_crc[c]
    # A No-Intro name in the text ("Database match: X", "X.gba - NOINTRO").
    for line in rominfo.splitlines():
        m = NAME_LINE.match(line.strip())
        if m and m.group(1).lower() in dat.names:
            name, crc, which = dat.names[m.group(1).lower()]
            return name, crcs[0] if crcs else crc, which
    for line in rominfo.splitlines():
        line = re.sub(r"^(?:[-*]\s*|(?:Name|File|ROM|Version):\s*)", "", line.strip())
        for cand in goodtools_names(line):
            if cand.lower() in dat.names:
                name, crc, which = dat.names[cand.lower()]
                return name, crcs[0] if crcs else crc, which
    return None


def multi_disc_base(name: str):
    """"Game (USA) (Disc 2)" -> "Game (USA)", as library::multi_disc_base."""
    m = re.search(r" \(Disc [^)]*\)", name)
    return name[:m.start()] + name[m.end():] if m else None


class DiscDat:
    """A Redump DAT as libretro has it: one data track per game (disc)."""

    def __init__(self, text: str):
        self.discs = {}  # game name -> (track file, crc, size)
        self.by_hash = {}  # crc/md5/sha1 -> game names
        self.by_serial = {}
        self.by_name = {}  # lowercase game or track stem -> game name
        self.by_base = collections.defaultdict(list)  # m3u base -> disc names
        self.by_title = collections.defaultdict(list)  # title without tags -> games
        for g in re.finditer(r'^game \(\n(.*?)^\)', text, re.S | re.M):
            body = g.group(1)
            name = re.search(r'^\s*name "(.*?)"\s*$', body, re.M)
            rom = re.search(r'rom \( name "(.*?)" size (\d+) crc ([0-9A-Fa-f]{8})(.*?)\)\s*$', body, re.M)
            if not name or not rom:
                continue
            name = name.group(1)
            if name not in self.discs:
                self.discs[name] = (rom.group(1), rom.group(3).upper(), int(rom.group(2)))
                self.by_base[multi_disc_base(name) or name].append(name)
            hashes = [rom.group(3)] + re.findall(r"\b(?:md5|sha1) ([0-9A-Fa-f]+)", rom.group(4))
            for h in hashes:
                self.by_hash.setdefault(h.upper(), []).append(name)
            for serial in re.findall(r'\bserial "(.*?)"', body):
                for one in re.split(r"[,\s]+", serial):
                    self.by_serial.setdefault(serial_key(one), []).append(name)
            self.by_name.setdefault(name.lower(), name)
            self.by_name.setdefault(pathlib.PurePath(rom.group(1)).stem.lower(), name)
            title = title_key(name.split(" (")[0])
            if name not in self.by_title[title]:
                self.by_title[title].append(name)

    def resolve(self, rominfo: str):
        """(base, discs) of the game the text names, or None. A text naming
        several games (regions) resolves to the first."""
        rominfo = html.unescape(rominfo)
        games = []
        # Hashes, labelled or bare ("US BIN CD1 : C75E45FF").
        for h in re.findall(r"\b[0-9A-Fa-f]{40}\b|\b[0-9A-Fa-f]{32}\b|\b[0-9A-Fa-f]{8}\b", rominfo):
            games += self.by_hash.get(h.upper(), [])
        if not games:
            for line in rominfo.splitlines():
                line = re.sub(r"^(?:redump name|file name|name|database match):\s*", "",
                              line.strip(), flags=re.I)
                m = NAME_LINE.match(line)
                cand = m.group(1).lower() if m else ""
                if cand in self.by_name:
                    games.append(self.by_name[cand])
                    continue
                for good in goodtools_names(line):
                    if good.lower() in self.by_name:
                        games.append(self.by_name[good.lower()])
                        break
                else:
                    # A title alone names the game when only one has it.
                    same = self.by_title.get(title_key(line.rstrip(":")), [])
                    if len(same) == 1:
                        games += same
        if not games:
            serials = re.findall(r"\b[A-Z]{4}[-_ ]?\d{3}\.?\d{2}\b|\b[A-Z]{2,5}[- ]?\d{4,5}\b",
                                 rominfo.upper())
            for serial in serials:
                games += self.by_serial.get(serial_key(serial), [])
        if not games:
            return None
        # One hash can be in several games (reissues): prefer one the text names.
        text = rominfo.lower()
        games.sort(key=lambda g: g.lower() not in text and
                   pathlib.PurePath(self.discs[g][0]).stem.lower() not in text)
        base = multi_disc_base(games[0]) or games[0]
        discs = sorted(self.by_base[base]) if multi_disc_base(games[0]) else [games[0]]
        return base, discs


def title_key(s: str) -> str:
    """A title as compared: lowercase, ": " as " - ", single spaces."""
    return " ".join(s.lower().replace(":", " -").split())


def serial_key(s: str) -> str:
    """"SLUS-00594", "SLUS_005.94" -> "SLUS00594"."""
    return re.sub(r"[^A-Z0-9]", "", s.upper())


def ascii_fold(s: str) -> str:
    """Folds a title to printable ASCII: accents dropped, typographic
    punctuation replaced, any other character turned into "?"."""
    s = unicodedata.normalize("NFKD", html.unescape(s))
    s = "".join(c for c in s if not unicodedata.combining(c))
    s = s.replace("’", "'").replace("–", "-").replace("—", "-")
    s = "".join(c if 32 <= ord(c) < 127 else "?" for c in s)
    return " ".join(s.split())


def central_directory(path: pathlib.Path):
    """Zip central directory -> {name: (header offset, compressed size, size, method, crc32)}."""
    cd = path.read_bytes()
    out = {}
    i = 0
    while i + 46 <= len(cd) and cd[i:i + 4] == b"PK\x01\x02":
        method, = struct.unpack_from("<H", cd, i + 10)
        csize, size, nlen, elen, clen = struct.unpack_from("<IIHHH", cd, i + 20)
        crc, = struct.unpack_from("<I", cd, i + 16)
        offset, = struct.unpack_from("<I", cd, i + 42)
        name = cd[i + 46:i + 46 + nlen].decode("utf-8", "replace")
        extra = cd[i + 46 + nlen:i + 46 + nlen + elen]
        j = 0
        while j + 4 <= len(extra):
            eid, elen2 = struct.unpack_from("<HH", extra, j)
            if eid == 1:  # zip64: the saturated fields, in order
                data, k = extra[j + 4:j + 4 + elen2], 0
                vals = [size, csize, offset]
                for n, v in enumerate(vals):
                    if v == 0xFFFFFFFF:
                        vals[n], = struct.unpack_from("<Q", data, k)
                        k += 8
                size, csize, offset = vals
            j += 4 + elen2
        out[name] = (offset, csize, size, method, crc)
        i += 46 + nlen + elen + clen
    return out


def disc_row(kind, key, sid, title, version, info, lang, filename, console_key, entries, base,
             dat, discs, stats):
    section = "hacks" if kind == "h" else "translations"
    if "%" in filename:
        filename = urllib.parse.unquote(filename)
    path = f"{section}/{console_key}/patches/{filename}"
    if path not in entries:
        stats[sid, "missing"] += 1
        return None
    crc = entries[path][4]
    stats[sid, "ok"] += 1
    stats["kind", archive_kind(filename)] += 1
    first = dat.discs[discs[0]]
    column = ";".join(f"{d}|{dat.discs[d][0]}|{dat.discs[d][1]}|{dat.discs[d][2]}" for d in discs)
    return (sid, base.lower(), kind, int(key), "\t".join([
        "rhdn", kind, key, ascii_fold(title), ascii_fold(version), info, lang, base,
        first[1], file_ext(filename), f"{crc:08X}", column,
    ]))


def file_ext(filename: str) -> str:
    """The patch's extension without the dot, lowercase: all the catalogue keeps of its name."""
    return pathlib.PurePath(filename).suffix.lower().lstrip(".")


def archive_kind(filename: str) -> str:
    ext = pathlib.PurePath(filename).suffix.lower()
    return {".zip": "zip", ".7z": "7z", ".rar": "rar"}.get(ext, "raw")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("sql", type=pathlib.Path)
    ap.add_argument("--cd", type=pathlib.Path, required=True)
    ap.add_argument("out", type=pathlib.Path, help="the tree of download sources, with miyoo/ and rg35xxsp/")
    args = ap.parse_args()
    sql = read_sql(args.sql)
    entries = central_directory(args.cd)
    consoles = {int(r["consoleid"]): r["consolekey"] for r in sql_rows(sql, "console")}
    languages = {r["id"]: r["name"] for r in sql_rows(sql, "language")}
    hack_cats = {r["categorykey"]: r["catname"] for r in sql_rows(sql, "Hackscat")}
    status = {r["id"]: r["description"] for r in sql_rows(sql, "patchstatus")}
    games = {r["gamekey"]: r["gametitle"] for r in sql_rows(sql, "gamedata")}

    items = []
    for r in sql_rows(sql, "Hacks"):
        items.append(("h", r["hackkey"], int(r["consolekey"]), r["hacktitle"], r["version"],
                      hack_cats.get(r["category"], ""), "", r["filename"], r["nofile"], r["rominfo"]))
    for r in sql_rows(sql, "transdata"):
        title = games.get(r["gamekey"], "?")
        items.append(("t", r["transkey"], int(r["consolekey"]), title, r["patchver"] or "",
                      status.get(r["patchstatus"], ""), languages.get(r["language"], ""),
                      r["patchfile"] or "", r["nofile"], r["rominfo"]))

    dats = {}
    rows = []
    stats = collections.Counter()
    disc_dats = {}
    for kind, key, console, title, version, info, lang, filename, nofile, rominfo in items:
        if console in DISC_CONSOLES:
            sid, dat_name = DISC_CONSOLES[console]
            stats[sid, "total"] += 1
            if nofile == "1" or not filename:
                stats[sid, "nofile"] += 1
                continue
            if console not in disc_dats:
                print(f"fetching {dat_name}.dat", file=sys.stderr)
                disc_dats[console] = DiscDat(fetch_dat(dat_name, "redump"))
            dat = disc_dats[console]
            found = dat.resolve(rominfo or "")
            if not found:
                stats[sid, "unmatched"] += 1
                continue
            base, discs = found
            row = disc_row(kind, key, sid, title, version, info, lang, filename, consoles[console],
                           entries, base, dat, discs, stats)
            if row:
                rows.append(row)
            continue
        if console not in CONSOLES:
            continue
        system_ids, dat_names = CONSOLES[console]
        sid = system_ids[0]
        stats[sid, "total"] += 1
        if nofile == "1" or not filename:
            stats[sid, "nofile"] += 1
            continue
        if console not in dats:
            d = Dat()
            for i, n in enumerate(dat_names):
                print(f"fetching {n}.dat", file=sys.stderr)
                d.add(fetch_dat(n), i)
            dats[console] = d
        found = resolve(rominfo or "", dats[console])
        if not found:
            stats[sid, "unmatched"] += 1
            continue
        base, crc, which = found
        system = system_ids[which]
        section = "hacks" if kind == "h" else "translations"
        if "%" in filename:  # a few names were stored URL-encoded
            filename = urllib.parse.unquote(filename)
        path = f"{section}/{consoles[console]}/patches/{filename}"
        if path not in entries:
            stats[sid, "missing"] += 1
            continue
        entry_crc = entries[path][4]
        stats[sid, "ok"] += 1
        rows.append((system, base.lower(), kind, int(key), "\t".join([
            "rhdn", kind, key, ascii_fold(title), ascii_fold(version), info,
            lang, base, crc, file_ext(filename), f"{entry_crc:08X}",
        ])))
        stats["kind", archive_kind(filename)] += 1

    rows.sort(key=lambda r: r[:4])
    by_system = collections.defaultdict(list)
    for r in rows:
        by_system[r[0]].append(r[-1] + "\n")
    for console, folders in FOLDERS.items():
        missing = set(by_system) - set(folders)
        assert not missing, f"{console}: no folder for {sorted(missing)}"
        written = 0
        for system, lines in by_system.items():
            if folders[system] is None:
                continue
            path = args.out / console / "Roms" / folders[system] / ".kiln-patches.tsv"
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("".join(lines), encoding="utf-8")
            written += len(lines)
        print(f"wrote {written} patches to {args.out / console}", file=sys.stderr)
    for sid in sorted({k[0] for k in stats if k[0] != "kind"}):
        print(f"  {sid:20} ok {stats[sid, 'ok']:5}  unmatched {stats[sid, 'unmatched']:5}"
              f"  nofile {stats[sid, 'nofile']:4}  missing {stats[sid, 'missing']}"
              f"  of {stats[sid, 'total']}", file=sys.stderr)
    print("  archives:", {k[1]: v for k, v in stats.items() if k[0] == "kind"}, file=sys.stderr)


main()
