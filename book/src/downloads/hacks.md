# Hacks and translations

![The hacks of a game](../img/patches.png)

A folder's `.kiln.toml` can list a source of patches, which are hacks and
fan translations of the folder's games. The usual source is the archive
of romhacking.net, a site that closed in August 2024. The row of a game
with patches shows their number, and the game's menu has "Hacks &
translations".

![The translations of Seiken Densetsu 3](../img/translations.png)

The page lists the patches with their kind and version, and the language
of each translation. A on a patch offers two ways to install it:

- Install writes the patched game next to the original, as
  `<game> [<hack> v<version>].<ext>`, with a copy of the original's
  images.
- Install, remove original also deletes the original game afterwards.

When the card does not have the original game, Kiln queues it first.
When the patch archive has more than one patch file, a dialog asks which
one to apply.

## Patch formats

Kiln applies IPS, UPS, BPS, PPF and xdelta patches on the console. It
also opens zip, 7z and RAR archives on the console.

- UPS and BPS patches check the original game, and Kiln rejects a
  different dump.
- IPS patches and most PPF patches have no check. When an archive has one
  patch per region or dump, Kiln installs any of them, but only the patch
  for your dump works.

## CD games

PlayStation, Sega CD, PC Engine CD and Neo Geo CD games have patches too.
Kiln copies every track of the disc and patches the data track, so you
can delete the patched copy and the original separately. The dialog shows
the free space that the copy needs. Kiln cannot patch a disc in the CHD,
PBP or ISO format. Download the original as a `.cue` file with its
tracks instead.

## Your own patches

A folder can list your own patch files, for example a folder of `.ips`
files on a server, each named after its game. See
[Patches](../sources/patches.md).
