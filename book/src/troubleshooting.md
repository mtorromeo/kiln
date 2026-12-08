# If Kiln does not start

## Opening the console's own menu

- **Hold SELECT while the console boots.** The firmware's own menu opens
  in place of Kiln until the next boot. That menu is MainUI on the Miyoo
  and the stock frontend on the RG35XXSP.
- **Kiln exits with an error.** The console's own menu then opens by
  itself until the next boot, so a Kiln that fails at start does not lock
  you out of the console.

## Turning Kiln off from a computer

- Miyoo with Onion: delete `.tmp_update/startup/kiln-home.sh` from the SD
  card. MainUI then opens at every boot.
- Miyoo with the stock firmware: open the folder that `CUSTOMER_DIR` names in
  `/customer/main` on the card: `miyoo285/app/` on the Mini Flip,
  `miyoo354/app/` on the Mini Plus, `miyoo/app/` on the Mini and
  `miyoo355/app/` on the Miyoo Flip. If the folder has
  `MainUI.stock`, delete `MainUI` and rename `MainUI.stock` to `MainUI`.
  If it does not, delete `MainUI`, and the console then starts the MainUI
  in its internal memory.
- RG35XXSP: delete `dmenu.bin` from the root of the first card.

Then [install](install.md) Kiln again, or [uninstall](uninstall.md) it.

## Log files

Kiln writes a log to `kiln.log` in its folder, which is `App/Kiln/` on
the Miyoo and `Kiln/` on the RG35XXSP. At each start, Kiln renames the
previous log to `kiln.log.old`. After a failed start, read `kiln.log`
before you start Kiln again. When you report a problem on
[GitHub](https://github.com/mtorromeo/kiln/issues), attach both files.
