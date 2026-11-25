# Games

![Games](img/systems.png)

Games lists every system that has a ROM folder on the card, or an
emulator that could start the games of one, with the number of games in
each. Kiln dims the systems with no games. With "Systems with games
first" on in Settings, Interface, those systems come after the others.

A system's tile shows the progress of its active download, or the number
of its queued downloads.

## Folder tabs

A on a system opens its folder. The folder has up to three tabs, and L1
and R1 switch between them.

| Tab | Content |
|---|---|
| On SD | The games on the SD card. A plays the selected game. |
| To download | The games you can download into this folder. Only a folder with sources has this tab. See [Games to download](downloads/to-download.md). |
| Settings | The systems of the folder and the emulator that starts its games. See [Systems and emulator of a folder](sources/folder-settings.md). |

![A system's folder, On SD](img/folder-sd.png)

The folder opens on "On SD", or on "To download" when it has no game on
the SD card yet. Each tab's label shows its number of rows.

The list shows the subfolders first, then the games, each group in name
order. Kiln hides files whose name starts with a dot, and the `Imgs`
folder. A game shows its file name without the extension. Arcade games
show their full title in place of the short file name, as in MainUI.
Kiln lists an EasyRPG game folder as one game, which A starts.

## Search

- Y in a folder searches both of its tabs.
- Y on Games searches every system. The results list the games on the SD
  card first, which A plays, and then the games to download. The search
  skips a system whose list of games to download Kiln has not read yet,
  and a row at the end offers to download the missing lists.

## System menu

SELECT on a system opens its menu:

- Open opens the folder.
- Fetch missing images downloads the images that the folder's games lack.
  See [Game images](images.md).
- Fetch game information asks ScreenScraper about every game that has no
  information yet, one game at a time.
- Refresh download list reads the folder's sources again.
- Enable and Disable, on Onion, install or remove the system's emulator
  package, as Onion's Package Manager does.

## Systems that are not installed

On Onion, a "Not installed" section after the installed systems lists the
emulator packages of the Package Manager that the card lacks. A on one of
them asks for confirmation, then installs it. Disable removes only the
package's files. It does not delete your ROMs, saves and images.

Kiln also lists a folder whose system no emulator runs. Starting a game
there opens the folder's Settings tab, where you choose an emulator.
