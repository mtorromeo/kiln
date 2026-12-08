# Game information

![The information panel](img/info.png)

START on a game opens a panel on the right of the list. START again
closes it, and Kiln remembers the choice. The panel works on the games of
a folder, Recent, Favourites, the search and the games to download.

The panel shows:

- the game's image;
- the developer, the publisher and the year;
- the genre and the number of players;
- the rating out of 10;
- for a game to download, its size and its number of versions and
  patches;
- the system, outside the system's own folder;
- the state of the game's saves and save states when Save sync is on: see
  [Sync status](sync/overview.md#sync-status);
- the description.

LEFT and RIGHT scroll the panel when the text does not fit on the screen.

## Information sources

Kiln ships facts from libretro-database for about 47 systems. They work
without a network, and only the PlayStation facts have a description.

When the panel shows a game that Kiln has not asked about yet and Wi-Fi
is connected, Kiln asks ScreenScraper and fills the panel with the
answer. The description is in Kiln's language when ScreenScraper has it,
and in English otherwise. Kiln saves each answer on the card, so the
panel needs no network the next time.

![The same panel with an Italian description](img/info-it.png)

ScreenScraper limits the number of requests per day. A ScreenScraper
account of your own raises the limit. Enter it in Settings, Downloads,
"ScreenScraper account". On Onion, when that setting is empty, Kiln uses
the account of Onion's Scraper app.

To fetch the information of a whole system, use "Fetch game information"
in the system's menu on Games. Kiln asks about one game at a time, and
shows the progress in a message at the bottom of the screen.

When ScreenScraper does not know a game, Kiln asks again after 30 days,
or at once when you change the folder's systems.
