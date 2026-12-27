# What others made

In this repository:

| What | Where | Licence |
|---|---|---|
| edge264, by Thibault Raffaillac and others: H.264 decoder | `vendor/edge264` | BSD, `vendor/edge264/LICENSE_BSD.txt` |
| XZ Embedded, by Lasse Collin and others | `image/netbsd/storm/efiboot/xz` | 0BSD, `COPYING` there |
| Linux b43, by Michael Büsch and others: base of the WiFi driver | `driver/bwn` | GPL 2, `driver/bwn/LICENSE` |
| `bwfm`, from OpenBSD and NetBSD | `driver/bwfm` | ISC, `driver/bwfm/LICENSE` |
| facetimehd, by Patrik Jakobsson and Sven Schnelle: base of the camera driver | `driver/netbsd-fthd` | GPL 2 only |
| BCM43602 firmware, by Broadcom | `driver/firmware/bwfm` | redistributable, `LICENCE.broadcom_bcm43xx` there |
| ChicagoFLF, by Robin Casady | `client/fonts` | public domain |

In the app and the stick image as well, fetched when they are built:

| What | Used for | Licence |
|---|---|---|
| NetBSD, by The NetBSD Foundation and others | the system on the stick | BSD and others: `src/` of the NetBSD 11 branch, every file names its own |
| x264, by VideoLAN | encoder for slow screens (`server/x264.sh` names the commit) | GPL 2 or later |
| FFmpeg 7.1.1 (libavcodec), with `image/netbsd/ffmpeg-h264.patch` | decoder on PowerPC (`image/netbsd/ffmpeg-ppc.sh`) | LGPL 2.1 or later |
| OpenH264, by Cisco | spare decoder | BSD |
| Tailscale and tailscale-rs | network, if turned on | BSD |
| Rust crates in `Cargo.lock` | the client | MIT, Apache 2.0, BSD, Zlib and the like |

Sources: every release is built from the commit it is tagged with, by the scripts here, and these fetch the versions named above.

Mac, FaceTime HD, AirPort and macOS are trademarks of Apple Inc. This project has nothing to do with Apple.
