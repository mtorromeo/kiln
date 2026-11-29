Files copied from a Miyoo Mini Flip with Onion 4.4.0 (RetroArch 1.22.2),
November 2026:

- `RetroArch/.retroarch/retroarch.cfg`: the keys of the console's
  configuration that place and compress Saves and Savestates.
- `RetroArch/.retroarch/cores/*.info`: two lines of each core's `.info`
  file. Beetle Supafaust's `corename` is not its `library_name`,
  "Supafaust", which is the name of its folder in `saves/`.
- `Emu/GB`, `Emu/GBA` and `Emu/SFC`: the emulators' `launch.sh`. The GBA
  script picks its core with a variable.
- `Saves/CurrentProfile/saves/`: three Saves, RZIP-compressed because
  `save_file_compression` is on. Uncompressed, Gambatte's and Supafaust's
  are 8 KiB and gpSP's is 512 bytes.

The console had no `.rtc` file. The tests add the ROMs and stand-ins for
the cores' `.so` files.
