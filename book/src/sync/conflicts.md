# Conflicts

A conflict happens when a save or a save state changed on this console
and on the Sync storage, both since the last sync that brought them in
step. Kiln cannot tell which copy is newer, so it asks you.

Kiln marks the game in the list with an exclamation mark. After a game
sync, Kiln asks which copy to keep, one game at a time: when you start a
game, or when Kiln checks the games at its start.

The dialog shows the size and the time of both copies, and the name of
the console that wrote the copy on the Sync storage. Choose a copy with A.
The other copy is lost.

B leaves the conflict open. When you start a game, B starts it with this
console's copy. A later sync asks again.

## Keep all

Settings, Save sync lists the open conflicts, one row for each game, with
the console that wrote the other copy. The dialog for a row works as above.

The last two rows keep all the conflicts at once:

- "Keep all from this console" keeps this console's copies.
- "Keep all from the Sync storage" keeps the copies on the Sync storage.

Kiln asks you to confirm first. Once every conflict has an answer, one sync
applies the choices.

A bulk sync, from "Run full sync" or "Sync saves", does not show the
conflict dialogs. Its conflicts go to the list in Settings and to the
game rows, and you answer them there.
