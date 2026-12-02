Files copied from a Miyoo Mini Plus with the stock firmware (RetroArch
1.16.0.3), November 2026:

- `RetroArch/.retroarch/retroarch.cfg`: the keys of the console's
  configuration that place and compress Saves and Savestates.
- `RetroArch/.retroarch/saves/Star Ocean - Blue Sphere.srm`: a plain Save
  of a Game Boy Color game written by Gambatte, 32 KiB.
- `RetroArch/.retroarch/states/Puyo Puyo.state`: a Savestate of a Game Boy
  game, RZIP-compressed, because `savestate_file_compression` is on.

- `Emu/MS/launch.sh`: the script of the Master System emulator, which runs
  `sms.elf`, not RetroArch.
- `Roms/MS/.smsplus/sram/Phantasy Star.sav`: the Save that `sms.elf` wrote
  for Phantasy Star (USA, Europe) (Rev 3), 32 KiB of the cartridge's RAM.
  PicoDrive's `.srm` of the same game on the Flip has the same size and
  layout.

The files were renamed to shorter names.
