# MacRemoteScreen

Turns an old Mac into a second screen for a new one. The old Mac starts from a USB stick (or over a network cable) into a small NetBSD system that does one thing: show a screen, and send back its keyboard, trackpad, camera, microphone and volume keys. Nothing on its disk changes.

![The other Mac, waiting](docs/standby.png)

- A real display for macOS: arrange, extend or mirror it in System Settings > Displays.
- Intel Macs from 2006 to 2015, and PowerPC G3/G4 (not G5). One stick starts them all.
- Up to 60 fps over WiFi. Slow Macs keep the full resolution and show fewer frames.
- Sound, volume and brightness keys, 2, 3 and 4 finger gestures, keyboard light, battery on the screen.
- The old Mac's camera and microphone as devices on the new one.
- Moves to the strongest access point by itself. Tailscale built in, PowerPC too.
- Can be installed next to the system on the internal disk (press I on the old Mac).

## Get it running

You need a Mac with Apple silicon and macOS 14 or later for the app, and a USB stick of 1 GB or more.

1. Download `MacRemoteScreen.zip` from [Releases](../../releases), unpack it, and move the app to Applications.
2. The app is **not notarized**, so macOS blocks its first start. In Terminal:

   ```bash
   xattr -r -d com.apple.quarantine "/Applications/MacRemoteScreen.app"
   ```

   This resolves "MacRemoteScreen is damaged and can't be opened" and "Apple could not verify MacRemoteScreen is free of malware".
3. Open it. It lives in the menu bar. Allow **Screen Recording** when macOS asks, and **Accessibility** if you want the other Mac's keyboard and trackpad to work here.
4. Settings > **Other Macs**: fill in your WiFi if the old Mac should join by itself (**Fill from Keychain** gets the password), choose the stick, and write it.
5. Start the old Mac holding **Option (⌥)** and choose the stick.
6. It shows up in the app by its name. Turn it on.

macOS asks for Screen Recording again after an update, because the app has no Apple certificate. Remove the old entry in System Settings > Privacy & Security first if it does not work.

### Write the stick without the app

`MacRemoteScreen-stick.img.xz` from Releases works with [balenaEtcher](https://etcher.balena.io) or `dd`. It then has no WiFi firmware and no network: use a cable, or let the app add them later (**Change Settings Only**).

### Start over the network

Settings > **Other Macs** also lets Intel Macs on a cable start from the app, without a stick: hold Option and choose "MacRemoteScreen (Network)", or hold N. They get the same WiFi, ssh key and firmware as a stick, and the log on that page shows how far they are. It is new: tried on one MacBook Air 2012 with a USB network adapter so far.

An iMac G3 does not start from USB, but it can use the stick once it runs. Plug in the stick and a cable, hold ⌘⌥O F when you switch it on, and type the two lines that the same page shows under "iMac G3".

### If something does not work

- *The stick is not in the Option screen:* PowerPC Macs take up to a minute to look. Try another USB port. On some PowerPC Macs only Open Firmware starts it: hold ⌘⌥O F when you switch it on, then type `boot usb1/disk@1:2,\ofboot.b` (or `usb0`, for the other port).
- *No WiFi:* write the stick again with "Add firmware" on. See the table below.
- *Slow:* 5 GHz beats 2.4 GHz, a cable beats both. Caps Lock on the old Mac shows frame rate and delay.
- *Look inside:* put an ssh key on the stick, then `ssh root@<the address on its screen>`.

## What runs where

| Mac | WiFi | State |
|---|---|---|
| MacBook Air 2012 | BCM43224 | works, 802.11n: 70 to 90 Mbit/s on 5 GHz |
| MacBook Air 2013 to 2017 | BCM4360 | works with an earlier driver; the one in this repository is a rewrite that has not run on the chip yet |
| MacBook Pro 2012 | BCM4331 | works, 2.4 GHz at 802.11g speed |
| MacBook 2006, 2010 | Atheros, Broadcom | starts and shows a screen |
| iBook G4 | BCM4306 (AirPort Extreme) | works; a cable is better |
| iMac G4 (2002), and others with the first AirPort card (802.11b) | none: the card does not know WPA | works with a cable |
| iMac G3 (1998, 233 MHz) | cable | works, about 25 frames a second for a film; starts with the help of the app |
| other Macs from 2000 to 2015 | | may work. Tell us. |

A USB Ethernet adapter helps wherever the built-in WiFi does not work.

## Privacy

The picture, sound and input go straight between the two Macs on your network, **without encryption**. Do not use it on a network you do not trust; Tailscale encrypts it. There is no account and no server.

At every start and once a day the app asks GitHub whether there is a newer version, and tells you. It sends nothing about you or your Mac, and you can turn it off in Settings > General.

WiFi firmware belongs to Broadcom and the camera's to Apple. Neither is in this repository or the stick image: the app fetches it from its owners' own packages (`driver/firmware`).

## How it is built

| | |
|---|---|
| `server/` | the Mac app (Swift): virtual display, capture, encoder, stick writer, network start |
| `client/` | `mrsd` (Rust): everything the old Mac shows and sends |
| `common/` | what they say to each other |
| `driver/` | NetBSD drivers: WiFi (`bwn`, `bwfm`), trackpad, camera, battery |
| `image/netbsd/storm/` | the NetBSD system and the stick, built from source on Linux with Docker |

```bash
server/build-app.sh                     # the app, without a stick image in it
git config mrs.buildHost root@linuxbox  # a machine with Docker
git config mrs.buildDir /srv/mrs
image/netbsd/storm/release.sh           # the stick; then build-app.sh puts it in the app
cargo test && (cd server && swift test)
```

`image/netbsd/storm/README.md` has the details, and the first build of NetBSD itself.

## Licence

GPL 2.0 or later, see `LICENSE`: whoever passes on a changed version passes on its source too. Parts by others keep theirs: `THIRD-PARTY.md`. Before you send code: `CONTRIBUTING.md`.
