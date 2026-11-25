# Systems and emulator of a folder

Each system's folder has a Settings tab, after "On SD" and "To download".
The tab has two rows.

Systems lists the folder's systems and the origin of each one:

| Label | Origin |
|---|---|
| set here | the folder's `.kiln.toml` |
| from the folder name | the name of the folder |
| from the folder above | the folder that contains this folder |

Emulator shows the emulator that starts the folder's games. "Automatic"
means that Kiln chooses it.

## Changing the systems

Systems opens a list of every system by name. A on a system adds it at
the end of the folder's list, or removes it from the list. "Automatic"
deletes the folder's own list, and the folder then has its default
systems again.

The first system is the main one. The folder's name, icon, images and
game information come from it, so a folder named `MYGAMES` becomes a
Game Boy folder when Game Boy is its first system.

## Changing the emulator

Emulator lists the emulators that run the folder's systems first, then
the other emulators. "Automatic" restores Kiln's choice.

## Changes to the file

Kiln writes both choices as `systems` and `emulator` in the folder's
`.kiln.toml`, and creates the file when the folder has none. It changes
only the lines before the first `[[source]]` or `[[patches]]` table, and
keeps your sources and the comments below them unchanged.
