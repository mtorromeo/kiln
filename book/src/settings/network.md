# Network

![Settings, Network](../img/network.png)

## Wi-Fi

The Wi-Fi row shows the network the console is connected to. A opens the
Wi-Fi page, with the switch that turns Wi-Fi on and off, the saved
networks and the networks in range.

In the list of available networks, A on a network asks for its password
and connects. An open network needs no password. "Scan again" searches
for networks again. "Add hidden network" asks for the name and the
password of a network that does not broadcast its name.

In the list of saved networks, A connects to the network, X deletes it
and Y makes it the preferred network. Kiln saves every network you join,
and the console joins any saved network in range.

After a wrong password, Kiln shows "Could not connect to ...: check the
password", and does not save the network. A password has 8 to 63
characters. For a network whose security Kiln does not support, such as
WPA-Enterprise, Kiln shows "This network's security is not supported".

## Hotspot

Onion only. The hotspot turns the console into a Wi-Fi access point, as
in Onion's Tweaks. It needs Wi-Fi on.

## Network services

Onion only. These are the services of Tweaks, Network, and Kiln and
Tweaks share their values.

| Setting | Meaning |
|---|---|
| Samba | Shares the SD card with computers on the network. Each share has its own switch. |
| HTTP | Onion's web file server, with the "HTTP authentication" switch. |
| SSH | An SSH server, with the "SSH authentication" switch. |
| FTP | An FTP server, with the "FTP authentication" switch. |
| Telnet | A Telnet server. |
| VNC | Shows the console's screen on a computer. "VNC framerate" sets 1 to 20 frames per second. |
| Disable services in games | Stops the services while a game runs. |

Kiln shows the options of a service only while the service is on. With
Wi-Fi off, Kiln dims the services.

A change to SSH or to SSH authentication ends every SSH session with the
console.
