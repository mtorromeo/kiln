# Kiln as the main interface

## Miyoo Mini Flip and Miyoo Mini Plus

Kiln first runs as an app from the firmware's Apps menu. To open Kiln at
boot and after every game and app, turn on Settings, Interface, "Kiln as
main interface". A dialog asks for confirmation, and Kiln then starts
again in place of MainUI.

To use MainUI again, turn the same setting off. MainUI then opens at
boot, and Kiln remains available in Apps.

## Anbernic RG35XXSP

Kiln is the frontend as soon as its `dmenu.bin` is on the card. See
[Install](install.md).

## Differences from Kiln as an app

- After a game or an app, Kiln opens the page and the row you left, with
  the same search and filter.
- B on Home does nothing, because the console returns to Kiln after every
  game and app.
- On Onion, MENU on Home opens the GameSwitcher. Kiln opens again when the
  GameSwitcher closes.
- To open the firmware's own menu once, hold SELECT while the console
  boots. See [If Kiln does not start](troubleshooting.md).

## Missing MainUI features

Kiln does not have these MainUI features:

- the theme's background music;
- the MENU, X and Y shortcuts of Onion's Tweaks.
