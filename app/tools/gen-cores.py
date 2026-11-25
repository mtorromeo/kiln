#!/usr/bin/env python3
"""Generate src/systems/cores.rs: the systems each libretro core runs.

The source is libretro-core-info (github.com/libretro/libretro-core-info):
each <core>_libretro.info names the core's systems in its "database" field,
with libretro-database's names. LIBRETRO_IDS maps those names to
ScreenScraper's system ids, which Kiln keys its systems by. EXTRA_CORES adds the cores of the
consoles that the repository lacks. A name missing there is printed and left out, as are the names of single games (DOOM,
Cave Story), which are no system.

A core's systems come in the order of its "database" field. A system that
is a child of another in the same list is kept: the list says what the
core runs, not what to ask ScreenScraper.

Usage: tools/gen-cores.py
"""

import io
import re
import sys
import tarfile
import urllib.request
from pathlib import Path

APP = Path(__file__).resolve().parent.parent
OUT = APP / "src" / "systems" / "cores.rs"
URL = "https://codeload.github.com/libretro/libretro-core-info/tar.gz/refs/heads/master"

# Kiln's own systems (src/systems/kiln.rs).
ONS, PORTS, CHAILOVE, MICROW8, PUZZLESCRIPT, VMU, TI83 = range(100_001, 100_008)

LIBRETRO_IDS = {
    "Amstrad - CPC": 65,
    "Amstrad - GX4000": 87,
    "Apple - II": 86,
    "Arduboy Inc - Arduboy": 263,
    "Atari - 2600": 26,
    "Atari - 5200": 40,
    "Atari - 7800": 41,
    "Atari - 8-bit Family": 43,
    "Atari - Jaguar": 27,
    "Atari - Jaguar CD": 171,
    "Atari - Lynx": 28,
    "Atari - ST": 42,
    "Atomiswave": 53,
    "BK-0010/BK-0011": 93,
    "Bandai - WonderSwan": 45,
    "Bandai - WonderSwan Color": 46,
    "ChaiLove": CHAILOVE,
    "Coleco - ColecoVision": 48,
    "Commodore - 64": 66,
    "Commodore - Amiga": 64,
    "Commodore - CD32": 130,
    "Commodore - CDTV": 129,
    "Commodore - PET": 240,
    "Commodore - Plus-4": 99,
    "Commodore - VIC-20": 73,
    "DOS": 135,
    "Emerson - Arcadia 2001": 94,
    "Epoch - Cassette Vision": 300,
    "Epoch - Super Cassette Vision": 67,
    "FBNeo - Arcade Games": 75,
    "Fairchild - Channel F": 80,
    "Fujitsu - FM Towns": 253,
    "GCE - Vectrex": 102,
    "HBMAME": 75,
    "Handheld Electronic Game": 52,
    "Infocom - Z-Machine": 215,
    "Interton - VC 4000": 281,
    "J2ME": 302,
    "LowRes NX": 244,
    "Lutro": 206,
    "MAME": 75,
    "MAME 2000": 75,
    "MAME 2003": 75,
    "MAME 2003 (Midway)": 75,
    "MAME 2003-Plus": 75,
    "MAME 2009": 75,
    "MAME 2010": 75,
    "MAME 2015": 75,
    "MAME 2016": 75,
    "Magnavox - Odyssey2": 104,
    "Mattel - Intellivision": 115,
    "MicroW8": MICROW8,
    "Microsoft - MSX": 113,
    "Microsoft - MSX2": 116,
    "Microsoft - Xbox": 32,
    "Microsoft - Xbox 360": 33,
    "Mobile - J2ME": 302,
    "NEC - PC Engine - TurboGrafx 16": 31,
    "NEC - PC Engine CD - TurboGrafx-CD": 114,
    "NEC - PC Engine SuperGrafx": 105,
    "NEC - PC-88": 221,
    "NEC - PC-98": 208,
    "NEC - PC-FX": 72,
    "Nintendo - Family Computer Disk System": 106,
    "Nintendo - Game Boy": 9,
    "Nintendo - Game Boy Advance": 12,
    "Nintendo - Game Boy Advance (e-Cards)": 119,
    "Nintendo - Game Boy Color": 10,
    "Nintendo - GameCube": 13,
    "Nintendo - Nintendo 3DS": 17,
    "Nintendo - Nintendo 64": 14,
    "Nintendo - Nintendo 64DD": 122,
    "Nintendo - Nintendo DS": 15,
    "Nintendo - Nintendo DS (Download Play)": 15,
    "Nintendo - Nintendo DSi": 15,
    "Nintendo - Nintendo DSi (Digital)": 15,
    "Nintendo - Nintendo DSi Decrypted": 15,
    "Nintendo - Nintendo Entertainment System": 3,
    "Nintendo - Pokemon Mini": 211,
    "Nintendo - Satellaview": 107,
    "Nintendo - Sufami Turbo": 108,
    "Nintendo - Super Nintendo Entertainment System": 4,
    "Nintendo - Virtual Boy": 11,
    "Nintendo - Wii": 16,
    "Nintendo - Wii (Digital)": 16,
    "Nintendo - Wii U": 18,
    "ONScripter": ONS,
    "PICO-8": 234,
    "Philips - CD-i": 133,
    "Philips - P2000T": 287,
    "Philips - Videopac+": 104,
    "PuzzleScript": PUZZLESCRIPT,
    "RPG Maker": 231,
    "SAM coupe": 213,
    "SNK - Neo Geo": 142,
    "SNK - Neo Geo CD": 70,
    "SNK - Neo Geo Pocket": 25,
    "SNK - Neo Geo Pocket Color": 82,
    "ScummVM": 123,
    "Sega - 32X": 19,
    "Sega - Dreamcast": 23,
    "Sega - Game Gear": 21,
    "Sega - Master System - Mark III": 2,
    "Sega - Mega Drive - Genesis": 1,
    "Sega - Mega-CD - Sega CD": 20,
    "Sega - Model 3": 55,
    "Sega - Naomi": 56,
    "Sega - Naomi 2": 230,
    "Sega - PICO": 250,
    "Sega - SG-1000": 109,
    "Sega - ST-V": 69,
    "Sega - Saturn": 22,
    "Sharp - X1": 220,
    "Sharp - X68000": 79,
    "Sinclair - ZX 81": 77,
    "Sinclair - ZX Spectrum": 76,
    "Sinclair - ZX Spectrum +3": 76,
    "Sony - PlayStation": 57,
    "Sony - PlayStation 2": 58,
    "Sony - PlayStation 3": 59,
    "Sony - PlayStation Portable": 61,
    "Sony - PlayStation Vita": 62,
    "Spectravideo - SVI-318 - SVI-328": 218,
    "TIC-80": 222,
    "The 3DO Company - 3DO": 29,
    "Thomson - MOTO": 141,
    "Uzebox": 216,
    "Vircon32": 272,
    "WASM-4": 262,
    "Watara - Supervision": 207,
}

# Names of single games and other databases that are no system.
NOT_SYSTEMS = {
    "2048", "BBK", "BennuGD", "Cannonball", "CHIP-8", "Cave Story", "Commodore - CBM-II",
    "Commodore - CBM-5x0", "DICE", "DOOM", "Dingoo A320", "Dinothawr", "Doom 3",
    "Duke Nukem 3D", "Elektor - TV Games Computer", "Enterprise - 128", "Flashback",
    "HyperScan", "Jump 'n Bump", "Minecraft", "MrBoom", "Native32", "Nicai", "Playdia",
    "Quake", "Quake II", "Quake III", "RVVM", "Rick Dangerous", "SPMP8000", "SyobonAction",
    "Tomb Raider", "Tyrian", "VM Labs - NUON", "VaporSpec", "Videoton - TV-Computer",
    "Wenquxing", "Wolfenstein 3D", "eternal", "gam4980", "null", "uxn", "Sony - PocketStation",
}


# Cores of Onion, the stock Miyoo firmware and the RG35XXSP that
# libretro-core-info lacks, or lists only with a game's name.
EXTRA_CORES = {
    "advancemame": [75],
    "daphne": [49],
    "fbalpha": [75],
    "fbalpha2012": [75],
    "fbalpha2012_cps1": [6],
    "fbalpha2012_cps2": [7],
    "fbalpha2012_cps3": [8],
    "fbalpha2012_neogeo": [142],
    "fb_32b": [75],
    "fbneo_plus": [75],
    "mame2003_xtreme": [75],
    "mame2022xtreme": [75],
    "mba_mini": [75],
    "nebularm_legacy": [75],
    "numero": [TI83],
    "prboom": [290],
    "sameduck": [90],
    "vemulator": [VMU],
}


def main():
    with urllib.request.urlopen(urllib.request.Request(URL, headers={"User-Agent": "kiln"})) as r:
        data = r.read()
    cores = {}
    unknown = set()
    with tarfile.open(fileobj=io.BytesIO(data)) as tar:
        for member in tar.getmembers():
            name = Path(member.name).name
            if not member.isfile() or not name.endswith("_libretro.info"):
                continue
            text = tar.extractfile(member).read().decode("utf-8", "replace")
            m = re.search(r'^database\s*=\s*"([^"]*)"', text, re.M)
            if not m:
                continue
            ids = []
            for db in m.group(1).split("|"):
                db = db.strip()
                if not db or db in NOT_SYSTEMS:
                    continue
                if db not in LIBRETRO_IDS:
                    unknown.add(db)
                    continue
                if LIBRETRO_IDS[db] not in ids:
                    ids.append(LIBRETRO_IDS[db])
            if ids:
                cores[name.removesuffix("_libretro.info")] = ids
    for core, ids in EXTRA_CORES.items():
        cores.setdefault(core, ids)
    for db in sorted(unknown):
        print(f"no system id for {db!r}", file=sys.stderr)
    rows = [f'    ("{c}", &[{", ".join(map(str, ids))}]),' for c, ids in sorted(cores.items())]
    OUT.write_text(
        "//! The systems each libretro core runs, from the `database` field of\n"
        "//! libretro-core-info, as ScreenScraper's system ids.\n"
        "//!\n"
        "//! Generated by `tools/gen-cores.py`. Do not edit.\n"
        "\n"
        "use super::SystemId;\n"
        "\n"
        "/// (core name without `_libretro`, its systems), sorted by name.\n"
        "#[rustfmt::skip]\n"
        "pub static CORES: &[(&str, &[SystemId])] = &[\n" + "\n".join(rows) + "\n];\n"
    )
    print(f"{len(rows)} cores written to {OUT.relative_to(APP)}")


if __name__ == "__main__":
    main()
