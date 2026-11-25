# Arcade, PICO-8 and other special cases

## Arcade sets

![Neo Geo sets listed by their titles](../img/neogeo.png)

An arcade game is a zip with a short name, such as `mslug.zip`. A source
with a [set list](../appendix/sets.md) gives Kiln the full title of each
game and the list of the other files it needs:

- A clone, or a game that runs on a BIOS, needs its parent and BIOS zips.
  Kiln queues them with the game, also when the source's filters exclude
  them.
- Some MAME games also need a CHD disc image. Kiln queues it and installs
  it in the game's folder, where the emulator reads it.
- On Onion, Kiln writes `.game_config/<game>.cfg` for each FinalBurn Neo
  game, so that the game starts with the FinalBurn Neo core. Onion's
  default arcade core expects older sets.

A line under the folder's title names the kind of set the folder expects.

## Disc games

A CD game usually comes as a zip of a `.cue` file and its `.bin` tracks.
With `install = "extract"` in the source, Kiln extracts the zip into the
folder. For a game with more than one disc, Kiln puts the discs in a
hidden `.<Game>/` folder and writes a `<Game>.m3u` playlist that the
emulator opens, as Onion does.

## SBI files for PlayStation

Many European PlayStation discs have LibCrypt copy protection. The
emulator needs a `<disc>.sbi` file next to the disc, or the game stops at
some point. After each PlayStation install, Kiln downloads the SBI files
that the game needs from the `psx-cue-sbi-collection` repository on
GitHub. For a game you copied yourself, the SELECT menu has "Download SBI
file" when the collection has a file for the game and the folder does
not. Delete and Purge also delete the SBI file of the disc.

## PICO-8

The source `lexaloffle-bbs:featured` of the PICO folder lists the
featured carts of the Lexaloffle BBS, the same list as PICO-8's Splore.
Kiln saves each cart as `Roms/PICO/<title>.png`. A PICO-8 cart is a PNG
image, so the cart file is also the game's box art. The list has no file
sizes, so each row shows the cart's author instead.

Kiln also shows a `.p8` cart as its own image when the file is a PNG
image.

## EasyRPG

An EasyRPG game is a folder with an `RPG_RT` file in it. Kiln lists the
folder as one game with the folder's name, and A starts it. The game's
image, its information and Purge use the folder's name.
