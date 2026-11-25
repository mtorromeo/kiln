# Games to download

A system's folder with sources has a "To download" tab after "On SD". The
tab lists the games of the folder's sources that are not on the card. A
game is on the card when the folder has a file or folder with the same
name, with any extension.

![Games to download](../img/folder-download.png)

Each row shows the game's size, and its number of versions and patches.
While Kiln reads the list, the tab shows one line that says so. It shows
the same kind of line when Wi-Fi is off and Kiln has not read the list
before. Kiln saves each list on the card, and checks some kinds of
sources for changes once a day at most. "Refresh download list" in the
system's menu reads the sources again.

## Versions

With "Group ROM versions" on in Settings, Downloads, Kiln shows the
regions and revisions of a game as one row. A opens its Versions page,
where the versions on the card have an "On SD" badge. A game with one
version opens its download dialog at once.

## The download dialog

The dialog shows the size, the destination folder, and the other files
the game needs:

- "Also downloads ..." lists the files the game needs, such as the parent
  and BIOS sets of an arcade game, with their size.
- "Already on the SD card: it will be replaced." means that the folder
  has a file with the same name.
- "Which SD card?" asks for the card when both cards have the folder.

## Hidden categories

Settings, Downloads, "Hidden ROMs" removes categories from the list:
BIOS, betas, protos, demos, pirates, unlicensed and aftermarket. Kiln
hides all of them by default. X in the folder shows them dimmed, and X
again hides them. Kiln reads the category from the tags in the file
name, such as `(Beta)` or `[BIOS]`.

## Search

Y searches both tabs of the folder. Y on Games searches every system that
has sources. See [Games](../games.md#search).
