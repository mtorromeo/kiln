# Set lists

The `sets` key of a source names one of the lists of arcade sets that
Kiln ships. A list gives the full title of each game, and the parent,
BIOS and CHD files that the game needs. Kiln queues those files with the
game.

| Name | Sets | Folder |
|---|---|---|
| `fbneo-arcade` | The arcade games of FinalBurn Neo | `ARCADE` on the Miyoo, `FBNEO` on the RG35XXSP |
| `fbneo-vertical` | The arcade games of FinalBurn Neo with a vertical screen | `VARCADE` on the RG35XXSP |
| `fbneo-spectrum` | The ZX Spectrum games of FinalBurn Neo | `ZXS` |
| `mame-naomi` | The NAOMI games of MAME that Flycast runs, with their CHD files | `NAOMI` |
| `mame-atomiswave` | The Atomiswave games of MAME | `ATOMISWAVE` |
| `mame-pgm2` | The PGM2 games of MAME that the console's MAME core runs | `PGM2` |
| `hbmame` | The merged set of HBMAME. The NebulARM core starts the original game of each zip | `HBMAME` |

Kiln takes the files that a set list adds to a game from the same source,
regardless of its `include`, `exclude` and `depth`. For a source other
than a torrent, Kiln looks for them in `path` and in the folders one
level below it.
