# bwn(4): Broadcom BCM43xx SoftMAC wireless for NetBSD

bwn is a NetBSD driver for Broadcom SoftMAC 802.11 PCIe chips: the N-PHY BCM43224/BCM43225, the HT-PHY BCM4331 and the 802.11ac AC-PHY
BCM4360. The chip support is a port of Linux b43 (v6.6.151), with the AC-PHY,
the 802.11ac MAC interface and the BCM4360 bring-up written from a hardware
description (see "Origins"). The NetBSD side attaches to pci(4) as `bwn_pci` and
plugs into net80211.

It is built into the kernel (amd64, NetBSD 11 source tree); it is not
distributed with NetBSD.

## Supported hardware

The driver checks the ChipCommon chip ID, the 802.11 core revision and the
PHY type at attach.

| Chip | PCI ID | 802.11 core rev | PHY | Radio | Status |
|---|---|---|---|---|---|
| BCM43224 | 14e4:4353 | 16-19, 23 | N | 2056 | works (HT20 with A-MPDU, software CCMP) |
| BCM43225 | 14e4:4357 | 16-19, 23 | N | 2056 | same family, untested |
| BCM4331 | 14e4:4331 | 29 | HT | 2059 | joins WPA2 on 2.4 GHz (legacy TX rates, software CCMP) |
| BCM4360 | 14e4:43a0 | 42 | AC | 2069 | primary target; see the note below |

**The BCM4360's PHY code was rewritten and has not run on hardware yet.** It
makes the same register writes as the code before it, checked against a model
of the chip (`tests/acphy`); what this README says about the BCM4360's
behaviour and speed was measured with the earlier code.

A device that matches one of these PCI IDs but not the table attaches
inert: it is identified from ChipCommon only, never powered up, gets no
firmware and no sysctls, and registers empty power handlers so it cannot veto
system suspend. A kernel with bwn therefore runs safely on machines with
other Broadcom chips.

Cores before rev 40 (BCM43224, BCM4331) use the legacy fw598 TX header, stay
at 20 MHz and run CCMP in net80211 (`hw.bwn.hwcrypto` stays 0). The N-PHY
cores (rev 17, 20, 22, 23) aggregate both ways, with TX A-MPDUs built by the
driver; the others receive HT but decline block ack sessions and send at
legacy rates. Measured on a BCM43224 (TCP, 4-11 s runs):

| | without A-MPDU | with |
|---|---|---|
| 5 GHz HT20, down | 32 Mbit/s | 60-94 Mbit/s |
| 5 GHz HT20, up | 4-9 Mbit/s | 18-39 Mbit/s |
| 2.4 GHz HT20, down | 14-16 Mbit/s | 29-34 Mbit/s |

## Features

- Station mode, 2.4 and 5 GHz.
- 802.11n and 802.11ac: HT20, HT40 and VHT80 (wide channels on 5 GHz only),
  two spatial streams RX and TX.
- WPA2 (wpa_supplicant) with hardware CCMP for the pairwise key; group keys
  are handled in software.
- RX A-MPDU with reordering and TX A-MPDU (best-effort TID).
- Rate adaptation over HT/VHT MCS and legacy OFDM rates.
- EDCF frame bursting.
- S3 suspend and resume on the BCM4360.

The BCM4360 offers 2.4 GHz plus 5 GHz UNII-1 (36-48) and UNII-3 (149-165);
the N/HT chips also list the 5 GHz DFS channels (see
[docs/driver.md](docs/driver.md), "Channels").

## Performance

BCM4360 at VHT80, two streams, TCP: about 240 Mbit/s down and 230 Mbit/s up
in good conditions; 117-193 Mbit/s down in a weaker spot.

## Limitations and known issues

- Under sustained load the microcode can stop transmitting (seen on two APs,
  more often on one; a few times per minute of saturated traffic at worst).
  The cause is not known. The driver detects it (frames queued, no TX status
  for 2 s) and resets the chip, which costs about 0.4 s and a reassociation;
  see [docs/driver.md](docs/driver.md), "TX stall recovery".
- At times the BCM4360 stops getting long frames through (small pings and
  downloads work, uploads and large pings do not), with or without TX stalls;
  repeated stall resets can also leave the radio 2069 AFE calibration
  incomplete. Under investigation.
- The BCM43225 is untested.
- Firmware is not included (see [Firmware](#firmware)).
- The BCM4360's SPROM/OTP is not read. The driver synthesizes a board image
  with the locally administered MAC address 02:4e:43:60:00:42, two chains and
  no board flags.
- No radar detection: the DFS channels offered on the N/HT chips are used
  without a channel availability check.
- 802.11ac TX is limited to VHT MCS 7 by default (MCS 8 and 9 lose every
  frame on the tested board).
- A PCI driver cannot be detached, so a driver change needs a reboot.

## Directory layout

| Path | Contents |
|---|---|
| `if_bwn_pci.c` | PCI attach, backplane scan, hardware check, chip power-up, SPROM, firmware, interrupts, suspend/resume and the TX stall reset. |
| `bwn_net80211.c` | The net80211 side: interface attach, state machine and scanning, RX hand-off, TX path, ioctl, production sysctls. |
| `bwn_ampdu.c`, `bwn_ht.c`, `bwn_crypto.c`, `bwn_rate.c` | Block ack (RX reorder, TX A-MPDU), HT/VHT negotiation and channel width, hardware CCMP, rate control. |
| `bwn_debug.c` | The diagnostic sysctls (`options BWN_DEBUG`). |
| `bwnvar.h`, `bwn_priv.h` | The softc; constants and functions shared by the NetBSD-side files. |
| `b43/` | The Linux b43 port (`b43_*.c`, upstream headers) and the native glue (`bwn_*.c`): DMA rings, TX header and status, interrupt handler, BCMA bus. `b43/bwn_b43.h` is the only interface the NetBSD side uses. |
| `compat/` | Linux API shim and the bcma/ssb headers b43 needs; register access goes through the PCIe BAR0 windows. |
| `files.bwn` | config(1) fragment. |
| `install-tree.sh` | Installs the driver into a NetBSD source tree. |
| `tools/` | Userland diagnostics and the AC firmware cutter. |
| `tests/` | Host-side Python checks of driver code. |
| `docs/` | Reference documentation. |

## Building

`install-tree.sh` defines a bash function, `install_bwn_tree`, that installs
the driver into a NetBSD source tree:

- `if_bwn_pci.c` and `bwnvar.h` to `sys/dev/pci/`;
- `b43/` and `compat/` to `sys/dev/pci/bwn/` (replacing any previous copy);
- the non-comment lines of `files.bwn` appended to `sys/dev/pci/files.pci`
  between `# BEGIN bwn` and `# END bwn` markers. The edit is idempotent:
  the marked block and any stray `bwn_pci` lines are removed first.

```sh
. ./install-tree.sh
SRC=/usr/src install_bwn_tree
```

`BWN_SRC` overrides the driver directory (default: where `install-tree.sh`
is). The script uses `sed -i` without a suffix argument (GNU or NetBSD sed).

Add the device to the kernel configuration; `files.pci` only declares it:

```
bwn_pci*	at pci? dev ? function ?
#options 	BWN_DEBUG	# diagnostic sysctls, see docs/debugging.md
```

Then build the kernel as usual (`build.sh ... kernel=CONF`). The b43 port and
the compat shim form the `bwn_b43` config attribute, compiled with their own
include path and relaxed warnings (see [docs/driver.md](docs/driver.md),
"config(1) declarations").

## Firmware

The firmware is loaded with firmload(9) from
`/libdata/firmware/bwn/v4/<name>.fw` (any directory in `hw.firmware.path`
works; `bwn/<name>.fw` is tried if the `v4/` lookup fails). The driver
requests three files, chosen by PHY type and 802.11 core revision:

| PHY | Core rev | Microcode | Initvals | Band initvals |
|---|---|---|---|---|
| N | 16-19, 23 | `ucode16_mimo` | `n0initvals16` | `n0bsinitvals16` |
| HT | 29 | `ucode29_mimo` | `ht0initvals29` | `ht0bsinitvals29` |
| AC | 40 | `ucode40` | `ac0initvals40` | `ac0bsinitvals40` |
| AC | 41 | `ucode41` | `ac2initvals41` | `ac2bsinitvals41` |
| AC | 42 (BCM4360) | `ucode42` | `ac1initvals42` | `ac1bsinitvals42` |
| AC | 43 | `ucode43` | `ac3initvals43` | `ac3bsinitvals43` |
| AC | 46 | `ucode46` | `ac6initvals46` | `ac6bsinitvals46` |

No PCM file is needed (core rev >= 11).

- N-PHY and HT-PHY: the Linux b43 files, in b43-fwcutter's format, extracted
  with b43-fwcutter from Broadcom's wl driver.
- AC-PHY: `tools/cut-wl-ac-firmware.py` cuts the fifteen AC blobs out of
  `wlc_hybrid.o_shipped` from Broadcom's hybrid wl driver 6.30.223.271
  (Debian's `broadcom-sta` source package), converting them byte for byte
  the way b43-fwcutter does. It also makes `acphy2069.fw`, the PHY's data
  tables (channel tuning, TX gain, ...), which every AC-PHY chip needs in
  addition to the three files above:

  ```sh
  python3 tools/cut-wl-ac-firmware.py wlc_hybrid.o_shipped out/
  cp out/*.fw /libdata/firmware/bwn/v4/
  ```

The firmware and the tables are Broadcom's and are not redistributed here.

## Runtime

### Bring-up gate

Attach only identifies the chip (and, on the BCM4360, powers the 802.11 core
up far enough to read it). Nothing else runs during autoconfiguration. The
sysctl nodes appear once the root file system is mounted, and

```sh
sysctl -w hw.bwn.net80211=1
```

loads the firmware, initializes the core and PHY and creates the interface
`bwn_pci0`, from a kernel thread. A driver fault or hang during bring-up
therefore can never stop the boot; it happens at a point the integrator
chooses, normally from `/etc/rc` before wpa_supplicant and dhcpcd:

```sh
sysctl -w hw.bwn.net80211=1
wpa_supplicant -B -i bwn_pci0 -c /etc/wpa_supplicant.conf
dhcpcd bwn_pci0
```

### Sysctls

These exist in every build. Settings marked "next association" take effect
on the next (re)association, e.g. after `ifconfig bwn_pci0 down up`.

| Name | Type | Default | Meaning |
|---|---|---|---|
| `hw.bwn.net80211` | int RW | 0 | Write 1: bring the core up and create `bwn_pci0`. Reads 1 once the interface exists. |
| `hw.bwn.bw` | int RW, 20/40/80 | 80 | Widest 5 GHz channel width in MHz; 80 enables VHT. Next association. |
| `hw.bwn.ht` | int RW, 0-0x12 | 2 | 802.11n: number of RX spatial streams (1 or 2), `\| 0x10` for short GI; 0 disables HT. Next association. |
| `hw.bwn.ampdu` | int RW, 0-1 | 1 | Accept the AP's block-ack (ADDBA) requests: RX A-MPDU with reordering. |
| `hw.bwn.ampdutx` | int RW, 0-1 | 1 | TX A-MPDU on the best-effort TID. A write ends the current session. |
| `hw.bwn.hwcrypto` | int RW, 0-2 | 1 | CCMP in the MAC: 0 off, 1 pairwise key, 2 group keys too (group frames are then dropped; do not use). Applies to keys installed after the write. |
| `hw.bwn.wme` | int RW, 0-1 | 1 | Negotiate WME/QoS. HT forces it on. Next association. |
| `hw.bwn.txrate` | int RW | 0 | 0: rate adaptation. -1: fixed rate (fastest BSS rate up to 24 Mbit/s). n > 0: pin to n/2 Mbit/s, n an 802.11a OFDM rate (12, 18, 24, 36, 48, 72, 96, 108). |
| `hw.bwn.rxstats` | string RO | | RX frames and drops, TX queued/acked/failed, group-addressed RX counters. |

The diagnostic sysctls of a `BWN_DEBUG` kernel are listed in
[docs/debugging.md](docs/debugging.md).

## Origin and licensing

- `b43/` and `compat/` are derived from Linux (b43, bcma, ssb) and carry
  GPL-2.0 and GPL-2.0-or-later SPDX headers, so a kernel built with bwn falls
  under the GPL-2.0 ([LICENSE](LICENSE)). The NetBSD-side files are offered
  under the same license.
- Upstream b43 has only a stub for the AC-PHY. `b43/b43_phy_ac*.c` was written
  from the hardware description in [docs/ac-phy.md](docs/ac-phy.md), without
  access to other driver code while writing it. The description itself comes
  from an earlier port that followed Broadcom's proprietary wl driver, and the
  result was compared with that port's register writes. This was an effort to
  have independent code, not a legally vetted clean-room process.
- The 802.11ac parts of the MAC code (TX header, key and buffer manager set-up
  for core revisions 40 and up, in `b43/b43_main_glue.c`, `b43/bwn_b43.c` and
  `b43/bwn_tx.c`) follow wl directly and cite its routines.
- Broadcom's firmware and PHY data tables are not included; see
  [Firmware](#firmware).

## Documentation

| File | Contents |
|---|---|
| [docs/driver.md](docs/driver.md) | NetBSD side: architecture, locking, attach, net80211 integration, rate control, A-MPDU, crypto, suspend/resume, link defaults, build declarations. |
| [docs/core.md](docs/core.md) | b43 side: backplane windows, firmware, buffer manager, DMA, TX header and status, interrupts, RX, hardware keys, deviations from Linux b43. |
| [docs/ac-phy.md](docs/ac-phy.md) | The AC-PHY and its 2069 radio: registers, tables, calibrations, tuning, gain, power. |
| [docs/debugging.md](docs/debugging.md) | `options BWN_DEBUG`, diagnostic sysctls, the boot-timing hook, userland tools, tests. |
