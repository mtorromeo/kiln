# Questions and answers

## Does Kiln include games?

No. Kiln downloads only from the sources that each folder's `.kiln.toml`
lists. Without those files, Kiln is a game list with images and
information.

## Why is the "To download" tab missing?

- The folder has no `.kiln.toml`, or the file has no `[[source]]`.
- Settings, Downloads, "Download games" is off.
- Only the top of a system's folder has the tab. Its subfolders do not.

## Why does the tab say "Turn on Wi-Fi to see the games to download"?

Kiln has not read the list of this folder yet, and Wi-Fi is off. After
Kiln reads the list, it saves the list on the card and shows it also
without Wi-Fi.

## Why does a source fail?

The "To download" tab shows the reason. These are the common ones:

- a misspelled key, which Kiln reports as an unknown field;
- a `path` without a `/` at the end;
- a server that needs a login, or has a certificate that Kiln does not
  trust. See [Logins and certificates](sources/credentials.md);
- `as = "archive"` on a server without partial downloads.

## Why does a download show "Waiting"?

No peer of the torrent sends data. After 90 seconds, Kiln starts the
next job, and keeps trying the waiting one.

## Can I turn the console off during a download?

Yes. Kiln pauses the downloads when you exit it, start a game, or turn
the console off with the power button. The download resumes the next
time Kiln opens.

## Do downloads run while I play?

No. Downloads run only while Kiln is open.

## Where does Kiln save its settings?

In `settings.json` in Kiln's folder, which is `App/Kiln/` on the Miyoo
and `Kiln/` on the RG35XXSP. The same folder has the download queue, the
caches and the logs.

## How do I report a problem?

Open an issue on [GitHub](https://github.com/mtorromeo/kiln/issues), and
attach `kiln.log` and `kiln.log.old` from Kiln's folder.
