# Game images

![Box art beside the list and a screenshot behind it](img/md-download.png)

A game can have three images: box art, a screenshot and a title screen.
Two settings in Settings, Interface choose the images that Kiln shows.

| Setting | Position | Default |
|---|---|---|
| Image beside the list | On the right of the list, in the half away from the selected row | Box art |
| Background image | Behind the whole window, darkened so that the text is readable | Screenshot |

Each one is None, Box art, Screenshot or Title screen, and both can be
on at once. When the game lacks the chosen image, Kiln shows no image. It
does not show another type in its place.

An icon in place of the image shows its state. The game has no image,
Kiln could not read or download it, its download is queued, or it is
downloading.

## Image files

The box art is the image file that the firmware's own menu shows:

- `Roms/<folder>/Imgs/<game>.png` on Onion and the RG35XXSP;
- `Imgs/<folder>/<game>.png` on the stock Miyoo firmware.

Kiln saves screenshots in `Snaps/` and title screens in `Titles/` inside
that `Imgs` folder. Kiln uses an image that you put in `Imgs/` yourself,
for example with Onion's Scraper, as box art.

## Image downloads

- After each install, Kiln downloads the chosen types of image for the
  new game from libretro's thumbnails.
- "Fetch missing images" in a system's menu downloads them for every game
  of the folder that lacks one. Kiln never replaces an image you already
  have.
- "Fetch images and information" in a game's menu does the same for one
  game.
- With "Images of games to download" on in Settings, Downloads, Kiln also
  shows the images of a game that is not on the card yet, half a second
  after you select it. Kiln keeps up to 300 of these images per system
  and type, and moves them into the image folder when you install the
  game.

A PICO-8 cart is also its own image. See [PICO-8](downloads/special.md#pico-8).
