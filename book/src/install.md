# Install

## Download the release

Download the zip for your console from the
[releases page](https://github.com/mtorromeo/kiln/releases/latest):

- `kiln-miyoo-<version>.zip` for the Miyoo Mini Flip, the Miyoo Mini Plus,
  the Miyoo Mini and the Miyoo Flip, with Onion OS or with the stock firmware.
- `kiln-rg35xxsp-<version>.zip` for the Anbernic RG35XXSP with its
  stock firmware.

## Extract the zip on the SD card

1. Turn the console off and put its SD card in your computer.
2. Extract the zip at the root of the card. The zip has the folders of
   the card, so its files must not end up in a new folder named after the
   zip. Some "Extract all" commands create that folder, so check that the
   result matches the steps below.
3. The zip replaces the files of an earlier version of Kiln. Your games
   and saves are not in the zip, and it does not change them.

### Miyoo consoles

The zip creates the folder `App/Kiln`. Put the card back and turn the
console on. Kiln is in the firmware's Apps menu.

Kiln works as an app from there. To open Kiln at boot and after every
game, open it and turn on Settings, Interface, "Kiln as main interface".
See [Kiln as the main interface](main-interface.md).

### Anbernic RG35XXSP

Use the card in the first slot, the one with the `Roms` folder that the
stock frontend reads. The zip creates the folder `Kiln` and the file
`dmenu.bin` at the root of the card. The firmware runs that `dmenu.bin`
in place of its own frontend, so Kiln opens at the next boot.

## Next steps

- Turn on Wi-Fi in Settings, Device, Network, Wi-Fi. Kiln needs it for downloads,
  images, game information and updates.
- To download games, add a `.kiln.toml` file to each folder you want to
  download into. [Your first source file](sources/basics.md) shows how.
