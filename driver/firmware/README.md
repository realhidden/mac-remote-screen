# Firmware

What the WiFi chips and the camera need, and we may not hand out. `recipe.json` names every file, the package of its
owner it comes from, where it is in there, and its SHA-256. The Mac app follows it when it writes a stick
(`server/Sources/StickWriter/Firmware.swift`); `fetch.py` does the same for people who build the image.

    ./fetch.py OUT      # downloads 37 MB, makes 50 files

| Files | For | From |
|---|---|---|
| `bwn/v4` | Broadcom N, HT and AC WiFi | Broadcom's drivers, as OpenWrt and Debian mirror them |
| `bwi/v3` | AirPort Extreme (BCM4306, BCM4318) | the b43legacy set, as DragonFly BSD mirrors it |
| `fthd` | FaceTime HD camera | Apple's macOS 10.12.6 update |

`bwfm` holds the one file whose licence allows passing it on (`LICENCE.broadcom_bcm43xx`).
