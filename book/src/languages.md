# Languages and fonts

![The home screen in Japanese](img/lang-ja.png)

Settings, System, Language sets the language of Kiln. Kiln has a
translation for every language of MainUI, including Arabic, Korean and
Bengali. Kiln shows a text without a translation in English. Kiln draws
Arabic text from right to left, but does not mirror the layout of the
pages.

Kiln does not translate the names of systems, games and Wi-Fi networks,
or file paths.

![The home screen in Arabic](img/lang-ar.png)

## Fonts

Kiln ships Noto Sans for the Latin, Greek and Cyrillic alphabets, and
small fonts for Arabic, Bengali and Korean. For Chinese and Japanese,
Kiln uses the font of the firmware. On Onion and the stock Miyoo
firmware, that font is `miyoo/app/wqy-microhei.ttc` on the card.

To use another main font, such as the font of a theme, add a `font` key
to `settings.json` in Kiln's folder. Its value is the path of a `.ttf`,
`.otf` or `.ttc` file, absolute or relative to Kiln's folder:

```json
{
  "font": "fonts/MyFont.ttf"
}
```

Edit the file while Kiln is closed, and keep its other keys. Kiln then
uses Noto Sans for the characters that your font lacks.

## Translations

The translations are gettext `.po` files in `app/po/` of Kiln's
repository on GitHub. Send corrections and new translations as pull
requests.
