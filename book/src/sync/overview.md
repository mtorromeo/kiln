# Save sync

Save sync keeps the saves and save states of your games the same on every
console. Play a game on the Flip, save it, and the Mini Plus or the
RG35XXSP has the same save when you start it there.

Kiln keeps the copies on a Sync storage that you choose. Kiln does not
run a server of its own. The Sync storage is a folder on a file server
that Kiln can write to:

- WebDAV (`webdav://` or `webdavs://`), such as a NAS or Nextcloud;
- SMB (`smb://`), such as a Windows or Samba share;
- FTP (`ftp://` or `ftps://`);
- SFTP (`sftp://`), on the RG35XXSP only.

## Set up

1. Open Settings, Save sync.
2. Turn on "Sync game saves" if it is off.
3. Choose "Sync storage" and type the folder's address, such as
   `webdav://nas.local/saves/`. The address must end with `/`.
4. If the server asks for a login, choose "Password" and type it. Kiln
   keeps the password in `App/Kiln/credentials.toml`, not in the address.
5. Check "Console name". Kiln makes a name from the model and four hex
   digits, such as "Miyoo Mini Flip 3fa2". The name tells the consoles
   apart on the Sync storage, and Kiln shows it in the conflict dialogs
   and in the info panel. Change it if you like.
6. Choose "Run full sync" once on each console. It syncs every game that
   has a save.

Turning "Sync game saves" off keeps the Sync storage's address. Turn it
on again to use the same storage.

## What is synchronised

- **Saves** of the games on the console. Kiln synchronises the save files
  of RetroArch cores, and the save files of DraStic (Nintendo DS),
  N64 (RG35XXSP) and `sms.elf` (Master System, stock Miyoo firmware).
- **Save states**, unless you turn "Sync emulator savestates" off. Kiln
  syncs the numbered slots and the automatic save state of each game, with
  their thumbnails.

Kiln does not yet synchronise the saves of PPSSPP, PICO-8, Dreamcast, Saturn,
PSP, arcade games, and the other emulators that keep one file for every
game in their own folder. Kiln also leaves out a game whose file name
matches a game of another system. On the stock Miyoo firmware, two
systems with a game of the same name share one save file, so neither
game syncs.

Kiln only reads and writes what belongs to the games on this console.
Other files on the Sync storage stay as they are.

## When a sync runs

A sync runs only while Kiln is on the screen, and only with Wi-Fi
connected. It never turns Wi-Fi on.

- **Game sync:** Kiln syncs a game before it starts from Kiln. When Kiln
  starts, it also checks which games' files changed since their last
  sync, however they were played, and syncs those. Without Wi-Fi, Kiln
  waits until Wi-Fi connects.
- **Bulk sync:** "Run full sync" in Settings syncs every game. "Sync
  saves" in the SELECT menu of a system on Games syncs that system's
  games. Both show a window with the game being synced and a Stop button.

Kiln writes a file to the Sync storage under a temporary name, then renames
it to the final name.

Before a game starts, Kiln proposes "Sync the clock" when the console's
clock reads a year before 2026. The stock firmware has no time sync, and
a wrong clock makes the server's certificate look invalid. "Start without
sync" starts the game without a sync.

## Sync status

![Favourites with the sync status of each game](../img/sync-status.png)

Kiln shows the state of a game's saves in the game list and in the info
panel, without asking the Sync storage:

- A floppy disk with a check mark: synced. This console's copy is on the
  Sync storage. Another console may have a newer copy, and only the next
  sync can tell.
- A floppy disk with an up arrow: not synced. The save changed on this
  console, or Kiln has never synced it.
- A floppy disk with an exclamation mark: in conflict. See
  [Conflicts](conflicts.md).

The info panel (START) says it in words, for example "Save: synced 2 days
ago (Miyoo Mini Flip 3fa2)" and "Savestates: not synced". The time is
when this console's sync brought the file in step, by its own clock.

## Delete savestates

SELECT on a game with save states opens "Delete savestates". Kiln asks
whether to delete them from the Sync storage too:

- **Yes:** Kiln deletes them on the Sync storage. A newer copy that
  another console wrote since stays there.
- **No:** the save states stay on the Sync storage. This console does not
  download them again. A save state that another console writes later
  comes down as usual.

The question needs Wi-Fi only when you answer Yes.

## Limits

- Kiln shares a save state only between consoles whose emulator cores can
  load each other's save states. A save state the console cannot load stays
  on the Sync storage and is not downloaded.
- A game is found by its file name. A renamed ROM counts as another game,
  so its save stays under the old name.

See also [Conflicts](conflicts.md) and [Settings: Save sync](../settings/save-sync.md).
