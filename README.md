# Kiln

Kiln is a frontend for retro gaming handhelds. It replaces the main menu of
the Miyoo Mini Flip, the Miyoo Mini Plus, the Miyoo Mini, the Miyoo Flip and
the Anbernic RG35XXSP. Each
system folder has a tab with the games on the SD card and a tab with the
games to download. The console downloads the games, their hacks and
translations, their box art and their descriptions by itself.

- Downloads from the game list, over BitTorrent, HTTP, WebDAV, FTP, SMB, or
  SFTP on the RG35XXSP. A `.kiln.toml` file in each folder lists the
  sources, and Kiln ships no sources of its own.
- Hacks and translations from romhacking.net's archive. Kiln applies IPS,
  UPS, BPS, PPF and xdelta patches on the console, also to CD games.
- Box art, screenshots and title screens from libretro's thumbnails, and an
  information panel with the facts of libretro-database and the
  descriptions of ScreenScraper.
- A main menu that changes no file of the firmware. Holding SELECT at boot
  opens the stock menu, and the stock menu also opens after Kiln exits
  with an error.
- A translation for every MainUI language, with fonts for Arabic, Bengali
  and Hangul.
- Every Wi-Fi network saved, updates from Settings, and a light and a dark
  theme with eight accent colours.

On the Miyoo consoles Kiln runs on the stock firmware and on Onion OS. On the
RG35XXSP it runs on the stock firmware only.

The four Miyoo consoles are the Mini Flip and the Miyoo Flip, which are
clamshells, and the Mini Plus and the Mini, which are not. The Mini Flip and
the Mini Plus were tested on the hardware. The Mini and the Miyoo Flip are
supported from their firmware's files and are not tested yet.

The project page, with screenshots, is <https://mtorromeo.github.io/kiln/>.

## Documentation

The [user guide](https://mtorromeo.github.io/kiln/docs/) explains how to
install and use Kiln. These pages are the usual places to start:

- [Install](https://mtorromeo.github.io/kiln/docs/install.html)
- [If Kiln does not start](https://mtorromeo.github.io/kiln/docs/troubleshooting.html)
- [How downloads work](https://mtorromeo.github.io/kiln/docs/downloads/overview.html)
- [Your first source file](https://mtorromeo.github.io/kiln/docs/sources/basics.html)
  and the [reference of `.kiln.toml`](https://mtorromeo.github.io/kiln/docs/sources/reference.html)
- [Questions and answers](https://mtorromeo.github.io/kiln/docs/faq.html)

The source of the guide is in `book/`.

## Install

Download the zip for the console from the
[releases](https://github.com/mtorromeo/kiln/releases), and extract it at the
root of the SD card:

- `kiln-miyoo-<version>.zip` for the four Miyoo consoles, with either firmware;
- `kiln-rg35xxsp-<version>.zip` for the RG35XXSP.

## Repository

The repository is a Cargo workspace with three crates:

- `app/` is the `kiln` crate, the application.
- `kiln-slintui/` is a Slint platform for the consoles. It draws with Slint's
  software renderer into `/dev/fb0`, rotated when the panel is mounted upside
  down, and reads the buttons from evdev.
- `xdelta3/` is a VCDIFF decoder in Rust, with the LZMA, DJW and FGK
  secondary compression of xdelta3.

Other folders:

- `app/ui/app.slint` is the interface. `app/src/app.rs` owns the pages and
  the navigation, and sends the view only the rows on screen.
- `app/src/os/` has the code that differs between the consoles: `miyoo/` for
  Onion OS and the stock Miyoo firmware, `rg35xxsp/` for the RG35XXSP.
- `app/src/finder/` has the downloads: the sources, one transport per URL
  scheme, the catalogue, the queue and the patches.
- `app/po/` has the translations.
- `app/data/` has the arcade set lists, the SBI table and the time zones, which the build
  embeds in the binary. `app/meta/` has the game facts from
  libretro-database, which the release ships next to the binary.
- `app/onion/` and `app/rg35xxsp/` have the files that go on the SD card next
  to the binary.
- `app/tools/` has the packaging script and the scripts that generate the
  tables.
- `book/` is the user guide, an mdbook.
- `vendor/` has a patched copy of `librqbit-tracker-comms`. The console's
  kernel has no IPv6, and the copy falls back to IPv4 for the UDP tracker
  socket. `vendor/README.md` has the details.

Kiln takes Slint from a fork, <https://github.com/mtorromeo/slint>, at the
commit in `Cargo.toml`. The fork's `embedded` branch is Slint's main branch
without fontconfig, which the consoles do not have. The binary has no font.
Kiln maps the fonts of its folder on the SD card at start, and Slint shapes
and draws the text at run time.

## Build

Kiln builds as a static musl binary, linked with `rust-lld` and the musl of
the Rust target. It needs:

- Rust stable with the targets `armv7-unknown-linux-musleabihf` for the
  Miyoo and `aarch64-unknown-linux-musl` for the RG35XXSP;
- zig, which compiles the C code of aws-lc through the wrappers in `tools/`;
- mold and a C compiler for the tests, which run on the build machine;
- `zip` and `curl` for `app/tools/package.sh`.

Each console has its own Cargo feature and target. `miyoo` is the default
feature, and `armv7-unknown-linux-musleabihf` is the default target in
`.cargo/config.toml`.

```sh
# Miyoo consoles
cargo build --release -p kiln

# Anbernic RG35XXSP
cargo build --release -p kiln --target aarch64-unknown-linux-musl \
  --no-default-features --features rg35xxsp
```

To make the zip of a release from a binary:

```sh
app/tools/package.sh miyoo target/armv7-unknown-linux-musleabihf/release/kiln kiln-miyoo.zip
app/tools/package.sh rg35xxsp target/aarch64-unknown-linux-musl/release/kiln kiln-rg35xxsp.zip
```

With a folder that ends in `/` in place of the zip, the script copies the
files into that folder. The zip has the folders of the SD card: `App/Kiln/`
on the Miyoo, `Kiln/` and `dmenu.bin` on the RG35XXSP.

The ScreenScraper descriptions need a developer account, which the build
reads from `KILN_SS_DEVID` and `KILN_SS_DEVPASSWORD`. Without them Kiln shows
only the facts it ships.

### Feature flags

- `miyoo` and `rg35xxsp` pick the console. A build has only one of them.
- `http`, `webdav`, `ftp`, `sftp` and `smb` are the download transports
  besides BitTorrent, which is always built. Each console feature turns on
  its own set. The Miyoo build leaves SFTP out, because it adds 2 MiB.
- `debug-state` writes the state of the screen to `/tmp/kiln-state.json`
  after each frame, for automated tests on the console.

The `device-debug` profile is a dev build with the dependencies and
`kiln-slintui` optimised. Slint's software renderer is too slow on the
consoles without optimisations.

## Tests

The tests run on the build machine. Some tests depend on the console
feature, so run them with both:

```sh
cargo test --target x86_64-unknown-linux-gnu
cargo test -p kiln --target x86_64-unknown-linux-gnu --no-default-features --features rg35xxsp
cargo clippy --target x86_64-unknown-linux-gnu --all-targets -- -D warnings
cargo fmt --check
```

The `release` workflow runs the same tests before each release.

The tests against real servers are ignored, because they need podman or
docker. `app/tools/test-servers.sh` starts the servers in containers and
runs the tests named `test::server::` with `--ignored`; `--help` lists its
options. The `servers` job of `.github/workflows/ci.yml` runs them.

## Translations

Every user-visible text in the code goes through `tr!`, or `trn!` for
counts. The English text is the gettext msgid, and `app/po/<code>.po` has the
translation for one language. `<code>` is the name of MainUI's language file
without `.lang`, such as `it` for `it.lang`. A message without a translation
is shown in English.

After adding or changing a message, from `app/`:

```sh
tools/extract-strings.py                   # updates po/kiln.pot
msgmerge -U po/it.po po/kiln.pot           # updates one catalogue
msginit -l xx -i po/kiln.pot -o po/xx.po   # starts a new language
```

Placeholders such as `{label}` keep their names, and a translation can change
their order. The build fails when a translation uses a placeholder that the
English text does not have. `tools/extract-strings.py --check` tells whether
`po/kiln.pot` is up to date.

## User guide

The guide is in `book/src/`. Build it with `mdbook build book`. The `book`
workflow publishes it to `https://mtorromeo.github.io/kiln/docs/`. A change
to a feature, a setting or a `.kiln.toml` key that users see also changes
the guide.

## Releases

Kiln updates itself from the releases of this repository. To publish one, set
`version` in `app/Cargo.toml`, commit, and push a tag with the same version:

```sh
git tag v0.2.0 && git push origin v0.2.0
```

The `release` workflow checks that the tag matches the version, runs the
tests, builds both consoles, makes one zip per console with
`app/tools/package.sh` and publishes the release. The updater looks for
`kiln-<system>-<tag>.zip` in each release and skips a release without the
zip for its console. It downloads the release without a token, so the
repository has to be public.

## Other consoles

Kiln supports only the consoles listed above, because only those were
available to test on the hardware. Donations of other handheld consoles are
welcome: a donated console lets Kiln be tested and supported on that model.
Write to the author on GitHub, at <https://github.com/mtorromeo>, or open an
issue at <https://github.com/mtorromeo/kiln/issues>, to talk about a donation
or about a console you would like Kiln to support.

## Contact

The author can be reached on GitHub, at <https://github.com/mtorromeo>.
Questions, bug reports and ideas go to the
[issues](https://github.com/mtorromeo/kiln/issues) of this repository.

## License

Kiln is free software under the GNU General Public License, version 3 or any
later version. The full text is in `LICENSE`, and every release has it in
Kiln's folder.

The fonts in `kiln-slintui/ui/fonts/` are under the SIL Open Font License
(`OFL.txt`). `cacert.pem` is Mozilla's CA list from curl.se, under MPL-2.0.
