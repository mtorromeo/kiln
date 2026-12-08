# Save sync

Settings has the Save sync tab after Downloads. L1 and R1 switch to it.
The rows are listed below in the order they appear. The rows after "Sync
game saves" appear only while that switch is on, and "Run full sync" and
the conflicts appear only while a Sync storage is set.

| Setting | Meaning |
|---|---|
| Sync game saves | Turns the save sync on or off. Off keeps the Sync storage's address. |
| Sync storage | The address of the folder on the server, such as `webdav://nas.local/saves/`. A opens the keyboard. |
| Password | Whether a password is set for the Sync storage. A types it. Kiln keeps it in `App/Kiln/credentials.toml`. |
| Console name | The name this console has on the Sync storage. |
| Sync emulator savestates | Turns the sync of save states on or off. On by default. |
| Run full sync | Syncs every game with a save on this console. It needs Wi-Fi. |
| Conflicts | One row for each game in conflict, and the two "Keep all" rows. See [Conflicts](../sync/conflicts.md). |

See [Save sync](../sync/overview.md) for what a sync does.
