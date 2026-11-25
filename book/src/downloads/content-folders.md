# Folders outside Roms

Sources also work for files other than games. A folder at the root of a
card, or one level below the root, can have a `.kiln.toml`. Examples are
`BIOS/` for the BIOS files of the emulators, or `Media/Music/` for music.

Kiln lists these folders in Home, Downloads, under "Folders", after the
queue. A folder's page lists its files first, then "Available to
download" with the files of its sources that the folder does not have. A
on a file to download queues it. With two cards, Kiln asks for the
destination card.

These pages have no images, versions, hidden categories or patches. Kiln
does not look for these folders inside `Roms/`, because every folder
there is a system's folder.

The [BIOS folder recipe](../sources/recipes.md#bios-folder) is an
example.
