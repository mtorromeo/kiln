# How downloads work

Kiln downloads games into the folders of the SD card, only from the
sources that each folder's `.kiln.toml` file lists. Kiln has no sources
of its own. A folder without that file offers no downloads, and Kiln
shows its games as usual. Download only what you have the right to.

Downloads need Wi-Fi. Turn it on in Settings, Device, Network, Wi-Fi.

## The queue

![The games to download of a folder](../img/folder-download.png)

Download adds the game to the end of the queue. Home, Downloads lists
every queued job with its state:

| State | Meaning |
|---|---|
| Queued | The job waits for its turn. |
| A percentage | The file is downloading. |
| Waiting | No peer or server has sent data for a while. Kiln keeps trying. |
| Waiting to install | The file is complete, and waits for the previous install to end. |
| Installing | Kiln is extracting the game or moving it into its folder. |
| Waiting for its SD card | The console does not have the card of the job. Kiln moves the job to the end of the queue. |
| Failed | The download or the install failed. The row shows the reason. |

A on a job offers Move to end of queue and Cancel download. In a folder,
the rows of queued games have the same badge and a thin progress bar,
and the system's tile on Games shows its active download.

## Simultaneous downloads

The Miyoo runs one download at a time. The RG35XXSP runs up to four, as
Settings, Downloads, "Simultaneous downloads" sets, with 2 by default.
When a download has waited for peers for 90 seconds, Kiln starts the next
job in its place. Kiln runs installs and patches one at a time, after the
downloads.

## Pausing and resuming

Downloads run only while Kiln is open. Kiln pauses them when you start a
game or an app, or exit Kiln, and a dialog asks first when the queue is
not empty. The next time Kiln opens, it resumes the queue. A partial file
continues from where it stopped when its server supports that.

Settings, Downloads, "Download games" turns every download off. Kiln then
keeps the queue paused until you turn downloads back on.

## Temporary files

During a download, Kiln writes the file as `.kiln-<number>.part` in its
destination folder. The name starts with a dot, so the firmware does not
list the file. At the end, Kiln renames it to its final name. Cancel
deletes the temporary files of the job.

After an install, Kiln also:

- downloads the game's images;
- extracts a zip when the source sets `install = "extract"`, as for CD
  games;
- puts the discs of a multi-disc game in a hidden `.<Game>/` folder, with
  a `<Game>.m3u` playlist next to it, as Onion does;
- on Onion, writes `.game_config/<game>.cfg` for an arcade game, so that
  the game starts with the right core;
- for a PlayStation game, downloads the SBI file the game needs, if any.
