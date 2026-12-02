Files copied from an Anbernic RG35XXSP with the stock firmware (RetroArch
in `/mnt/vendor/deep/retro`), November 2026:

- `retroarch.cfg` and `retroarch_GBA.cfg`: the keys of
  `/.config/retroarch/retroarch.cfg` and of the GBA folder's copy that
  `RA_launch.sh` made at the folder's first game, which place and compress
  Saves and Savestates. Both keep them "in the content's folder", in a
  folder of the core. The firmware's RetroArch takes that folder as
  `saves_RA` or `states_RA` on the game's card: an mGBA game at
  `/mnt/mmc/Roms/GBA/Lunar Legend (USA).zip` wrote
  `/mnt/mmc/saves_RA/Roms/GBA/mGBA/Lunar Legend (USA).srm` and
  `/mnt/mmc/states_RA/Roms/GBA/mGBA/Lunar Legend (USA).state.auto`.
- `save_nds/backup/*.dsv`: a Save of DraStic, the Nintendo DS emulator,
  which `setNDS.sh` points at `save_nds/backup` on the game's card: 8 KiB
  of the cartridge's backup memory, then DeSmuME's footer of 122 bytes.
