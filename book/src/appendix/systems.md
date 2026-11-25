# Folders and system ids

Kiln recognises a folder of games by its name, in upper or lower case.
Each folder in the table below has the listed systems, unless its
`.kiln.toml` sets `systems`. The numbers are ScreenScraper system ids,
the values that `systems` takes. Ids from 100000 up are systems that
ScreenScraper does not list.

For a folder with another name, Kiln looks for a system with that name
in ScreenScraper's list, such as `megadrive` or `snes`, the folder names
of Recalbox and RetroPie. The full list of ScreenScraper ids is on
[screenscraper.fr](https://www.screenscraper.fr/).

The folders `APPS`, `GME`, `Imgs` and `BIOS` are not systems, and their
subfolders do not have the systems of an outer folder.

| Folder | Systems |
|---|---|
| `CPC` | 65 Amstrad CPC |
| `ARCADE` | 75 Arcade |
| `FBNEO` | 75 Arcade |
| `VARCADE` | 75 Arcade |
| `HBMAME` | 75 Arcade |
| `MAME` | 75 Arcade |
| `MAME2003PLUS` | 75 Arcade |
| `PGM2` | 75 Arcade |
| `ATOMISWAVE` | 53 Atomiswave |
| `NAOMI` | 56 SEGA Naomi |
| `Shoot` | 75 Arcade |
| `FBAHACK` | 75 Arcade |
| `ADVMAME` | 75 Arcade |
| `FBA2012` | 75 Arcade |
| `MBA` | 75 Arcade |
| `MAME2000` | 75 Arcade |
| `IGS` | 176 IGS IGS |
| `CPS1` | 6 Capcom Capcom Play System |
| `CPS2` | 7 Capcom Capcom Play System 2 |
| `CPS3` | 8 Capcom Capcom Play System 3 |
| `NEOGEO` | 142 SNK Neo-Geo |
| `GNGEO` | 142 SNK Neo-Geo |
| `DAPHNE` | 49 Daphne |
| `ATARI` | 26 Atari Atari 2600 |
| `A2600` | 26 Atari Atari 2600 |
| `FIFTYTWOHUNDRED` | 40 Atari Atari 5200 |
| `A5200` | 40 Atari Atari 5200 |
| `SEVENTYEIGHTHUNDRED` | 41 Atari Atari 7800 |
| `A7800` | 41 Atari Atari 7800 |
| `A800` | 43 Atari Atari 8bit |
| `EIGHTHUNDRED` | 43 Atari Atari 8bit |
| `LYNX` | 28 Atari Lynx |
| `ATARIST` | 42 Atari Atari ST |
| `JAGUAR` | 27 Atari Jaguar |
| `SUFAMI` | 108 Sufami Turbo |
| `WS` | 45 WonderSwan |
| `WSC` | 45 WonderSwan |
| `COLECO` | 48 Colecovision |
| `COMMODORE` | 66 Commodore Commodore 64 |
| `C64` | 66 Commodore Commodore 64 |
| `AMIGA` | 64 Commodore Amiga, 130 Commodore Amiga CD32 |
| `AMIGACD` | 130 Commodore Amiga CD32, 134 Commodore Amiga CD |
| `VIC20` | 73 Commodore Vic-20 |
| `FAIRCHILD` | 80 Channel F |
| `VECTREX` | 102 Vectrex |
| `ODYSSEY` | 104 Videopac G7000 |
| `VIDEOPAC` | 104 Videopac G7000 |
| `INTELLIVISION` | 115 Intellivision |
| `MEGADUCK` | 90 Mega Duck |
| `DOS` | 135 Microsoft PC Dos |
| `MSX` | 113 Microsoft MSX |
| `PCE` | 31 PC Engine |
| `PCECD` | 114 PC Engine CD-Rom |
| `SGFX` | 105 PC Engine SuperGrafx |
| `PCFX` | 72 PC-FX |
| `NDS` | 15 Nintendo Nintendo DS |
| `FDS` | 106 Nintendo Family Computer Disk System |
| `GB` | 9 Nintendo Game Boy |
| `GBC` | 10 Nintendo Game Boy Color |
| `SGB` | 127 Nintendo Super Game Boy |
| `GBA` | 12 Nintendo Game Boy Advance |
| `GW` | 52 Nintendo Game & Watch |
| `FC` | 3 Nintendo NES |
| `POKE` | 211 Nintendo Pokémon mini |
| `SFC` | 4 Nintendo Super Nintendo |
| `SATELLAVIEW` | 107 Nintendo Satellaview |
| `VB` | 11 Nintendo Virtual Boy |
| `N64` | 14 Nintendo Nintendo 64 |
| `PICO` | 234 Pico-8 |
| `TIC` | 222 TIC-80 |
| `PORTS` | 100002 Ports |
| `PRBOOM` | 290 PrBoom |
| `SCUMMVM` | 123 ScummVM |
| `EASYRPG` | 231 EasyRPG |
| `OPENBOR` | 214 OpenBOR |
| `ONS` | 100001 ONScripter |
| `JAVA` | 302 J2ME |
| `NEOCD` | 70 SNK Neo-Geo CD |
| `NGP` | 82 SNK Neo-Geo Pocket Color |
| `THIRTYTWOX` | 19 SEGA Megadrive 32X |
| `SEGA32X` | 19 SEGA Megadrive 32X |
| `MD32X` | 19 SEGA Megadrive 32X |
| `SEGACD` | 20 SEGA Mega-CD |
| `MDCD` | 20 SEGA Mega-CD |
| `DREAMCAST` | 23 SEGA Dreamcast |
| `SATURN` | 22 SEGA Saturn |
| `GG` | 21 SEGA Game Gear |
| `GameGear` | 21 SEGA Game Gear |
| `MD` | 1 SEGA Megadrive |
| `MDHACKS` | 1 SEGA Megadrive |
| `MS` | 2 SEGA Master System |
| `SMS` | 2 SEGA Master System |
| `SEGASGONE` | 109 SEGA SG-1000 |
| `ZXS` | 76 Sinclair ZX Spectrum |
| `ZXEIGHTYONE` | 77 Sinclair ZX81 |
| `PS` | 57 Sony Playstation |
| `PSX` | 57 Sony Playstation |
| `PSP` | 61 Sony PSP |
| `SUPERVISION` | 207 Watara Watara Supervision |
| `PANASONIC` | 29 Panasonic 3DO |
| `ARDUBOY` | 263 Arduboy |
| `EBK` | 93 Elektronika BK |
| `XONE` | 220 Sharp Sharp X1 |
| `X68000` | 79 Sharp Sharp X68000 |
| `PCEIGHTYEIGHT` | 221 NEC PC-8801 |
| `PCNINETYEIGHT` | 208 NEC PC-9801 |
| `PALM` | 219 Palm OS |
| `THOMSON` | 141 Thomson MO/TO |
| `UZEBOX` | 216 Uzebox |
| `LOWRESNX` | 244 LowRes NX |
| `LUTRO` | 206 Lutro |
| `CHAI` | 100003 ChaiLove |
| `MICROW8` | 100004 MicroW8 |
| `PUZZLE` | 100005 PuzzleScript |
| `VMU` | 100006 Dreamcast VMU |
| `TI83` | 100007 TI-83 |
