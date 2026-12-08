# Device

Settings has one tab per area, and L1 and R1 switch between the tabs.
The Device tab holds the audio, the display and the network, each under
its own header. Kiln omits a tab that has no settings on your console.
On a slider or a choice, LEFT and RIGHT change the value. On a switch, A
turns it on or off.

Kiln saves its settings in `settings.json` in its folder. On the Miyoo it
also writes the sound and display values to the firmware's settings, so
the volume and brightness keys start from the value you set.

## Audio

| Setting | Consoles | Meaning |
|---|---|---|
| Volume | all | The volume, from 0 to 20 on the Miyoo. |
| Audio fix | Miyoo | The firmware's audio fix setting. Kiln writes it to the firmware's settings. |

## Display

| Setting | Consoles | Meaning |
|---|---|---|
| Brightness | all | The brightness of the backlight. |
| Luminance, Hue, Saturation, Contrast | Miyoo | The colours of the panel, from 0 to 20, as in Onion's Tweaks. |

## Network

| Setting | Consoles | Meaning |
|---|---|---|
| Wi-Fi | all with Wi-Fi | The network the console is connected to. A opens the Wi-Fi page. |
| Hotspot | Miyoo with Onion | Turns the hotspot on or off. See [Wi-Fi and hotspot](wifi.md). |

The network services of Onion are on their own tab, [Services](services.md).
