# Kiln

![Kiln's home screen](img/home.png)

Kiln is a frontend for handheld consoles. It lists your systems and
games and starts them in place of the console's main menu. The emulators,
the saves, Onion's GameSwitcher and the firmware's own keys keep working
as before.

Kiln adds these features to a plain game list:

- A "To download" tab in every system folder, with the games of the
  sources that a small file in that folder lists. Kiln has no sources of
  its own.
- Hacks and translations from romhacking.net's archive, patched on the
  console.
- Box art, screenshots and title screens for every game you install.
- A panel with the year, developer, genre, players, rating and
  description of each game, in your language when ScreenScraper has it.
- Save sync between your consoles, through a folder on a NAS, a Windows
  share or an FTP server. See [Save sync](sync/overview.md).
- A list of every Wi-Fi network you join. The console joins any of them
  that is in range.
- Updates from Kiln's GitHub releases, installed from Settings.

## Consoles

| Console | Firmware | How Kiln runs |
|---|---|---|
| Miyoo Mini Flip | Onion OS or the stock Miyoo firmware | As an app in the Apps menu, or in place of MainUI |
| Miyoo Mini Plus | the stock Miyoo firmware or Onion OS | The same, with the same release zip |
| Miyoo Mini | the stock Miyoo firmware or Onion OS | The same, with the same release zip |
| Miyoo Flip | the stock Miyoo firmware or Onion OS | The same, with the same release zip |
| Anbernic RG35XXSP | the stock Anbernic firmware | In place of the stock frontend, with the games of both SD cards |

The Mini Flip and the Mini Plus were tested on the hardware. The Mini and the
Miyoo Flip are supported from their firmware's files; reports from their
owners are welcome.

On the Miyoo consoles Kiln detects the firmware at start, and sets volume,
brightness and Wi-Fi the way that firmware expects. Some settings exist
only on one console or firmware, and this guide names them.

Kiln changes none of the firmware's files. Hold SELECT while the console
boots to open the console's own menu instead of Kiln. The console's own
menu also opens by itself when Kiln exits with an error.

## Parts of this guide

- [Getting started](install.md) installs Kiln and explains what to do
  when it does not start.
- [Using Kiln](buttons.md) describes the pages and the buttons.
- [Downloads](downloads/overview.md) explains the games to download, the
  queue, and hacks and translations.
- [Writing .kiln.toml](sources/basics.md) explains how to add your own
  download sources, such as a server at home, a NAS, a website or a
  torrent.

Kiln is free software under the GNU GPL, version 3 or later. The source
code is at [github.com/mtorromeo/kiln](https://github.com/mtorromeo/kiln).
