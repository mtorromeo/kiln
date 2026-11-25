# Delete and Purge

SELECT on a game in a system's folder has two entries that remove the
game. Both show a dialog first, with the number of files to delete.

**Delete** removes the game itself. That is the ROM file, the tracks of a
CD game, the discs of a multi-disc game, or the folder of an EasyRPG
game. Delete also removes the game from Recent and Favourites. It keeps
the saves, states, images and screenshots.

**Purge** removes the game, and also these files when the card has them:

- the game's images;
- its per-game settings in `.game_config/`;
- its saves and save states in both of Onion's profiles;
- its RetroArch per-game settings and play logs;
- its GameSwitcher screenshot;
- its screenshots in `Screenshots/`.

Purge keeps the files of another game whose name starts the same way,
such as "Game.v2" next to "Game".

Neither entry changes the play time in Onion's Activity Tracker.
