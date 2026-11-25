# Uninstall

## Miyoo Mini Flip and Miyoo Mini Plus

1. If Kiln is the main interface, turn off Settings, Interface, "Kiln as
   main interface". MainUI then opens at boot again.
2. Delete `App/Kiln` from the card. That folder has Kiln's settings,
   download queue and caches.

Deleting `App/Kiln` does not delete the games, images, saves and
`.kiln.toml` files on the card. MainUI ignores the `.kiln.toml` files,
because their names start with a dot.

## Anbernic RG35XXSP

- Delete `dmenu.bin` from the root of the card. The stock frontend then
  opens at boot again.
- Delete the `Kiln` folder to remove Kiln and its settings.
