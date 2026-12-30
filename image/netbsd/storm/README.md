# The appliance image

A USB-bootable NetBSD image that shows one thing: the other Mac's screen. Built
**from source on a Linux machine with docker** (`host.sh`) - nothing NetBSD is built on the laptop.

```
./build.sh                                   # cross-build mrsd, assemble, fetch -> out/mrs-netbsd.img
MRS_SERVER=10.0.2.2:4931 MRS_SERIAL=1 ./build.sh   # QEMU-test flavour (logs on the serial port)
./flash.sh /dev/rdiskN                             # flash + verify (diskutil list; raw node, refuses internal disks)
```

## Optional internal drive install (experimental)

### Install, update and remove from the USB stick

Every stick can install itself. Boot it, press **I** on the standby screen. (**H** lists every key.) The screen
shows the Mac's drive as a picture, what stays and what is added; Enter, then **Y**.
Needs a stick of 2 GB or more and *unallocated* space on the drive (1 GB is ample; free space
inside a filesystem does not count). Nothing is written before the Y.

- **Backup:** everything the install overwrites (partition map and the space it takes, not the
  user's files) is first copied to the stick, 1 GiB in. **U** on the same screen puts it back.
  Reflashing the stick may lose that backup. Undo refuses if the partitions changed since.
- **Already installed:** the same key offers an update in place, never a second copy.
- **Update from a running install:** plug in a stick with another build and the appliance
  offers it. Changed files are replaced one by one, then the boot volume. WiFi, SSH keys and
  the other settings stay (`KEEP` in `client/src/ui/update.rs`).
- **Start it by default:** hold Option at power-on, pick "EFI Boot", hold **Control** and press
  Enter. The same with the other system's entry goes back. The installer never touches NVRAM.

The build stamp is `/etc/mrs-version` (`MRS_BUILD`, set by `build.sh`). UI: `client/src/ui/install.rs`;
disk work: `mrs-install.c`, which also runs from a shell (`mrs-install plan wd0` only looks).
PowerPC: installs, but updating in place is not supported and this UI is untested there.

Intel supports two kinds of disk with AHCI storage, GPT and plain MBR. The
installer picks by what it finds. **A disk does not have to be converted to GPT.**

**MBR** (e.g. a Linux that boots through BIOS emulation; its bootloader stays as
it is). Needs two free primary entries and unallocated space *outside* any
extended partition: about 220 MiB today, 512 MiB is ample. Adds a FAT16 EFI
volume (type `ef`) and one NetBSD root (type `a9`), the one for the CPU the
stick booted on, with its own kernel and a disklabel rewritten for the new
position. Boot code, active flag, existing entries and the sectors before 2048
(GRUB) are not written. The map is a single sector, written last. Refused: disks
that already have an `ef` or `a9` partition, hybrid maps, stale GPT headers.
Install, update and undo tested in QEMU for amd64 and i386 (`tests/qemu-install-mbr.py`);
boots next to Debian on a MacBookAir5,1.

**GPT**: Linux or macOS on a conventional GPT (128 entries, protective
MBR). The new HFS+ volume contains the Apple EFI loader.
The other slices are named NetBSD FFS roots. PowerPC requires an aligned
`Apple_Free` entry and unused map slots. The tool preserves existing partition
numbers and rejects competing bootstrap or Unix root entries. Both paths
require 512-byte sectors and drives under 2 TiB. Hybrid MBR, NVMe,
and native resizing of ext4, HFS+ and APFS are unsupported.

Run `python3 tests/test_native_install.py` from the repo root for file-only
tests. The test binary excludes the raw-device backend.

### Separate maintenance Mac workflow

`install_disk.py` runs separately on macOS with Python 3.8+. USB builds and
`flash.sh` stay independent. **Never flash the whole image onto a system disk.**

Inspect an image without accessing any disk devices. This prints the required
partition names, types and exact sizes in 512-byte sectors.

```sh
python3 install_disk.py out/mrs-netbsd-x86-apm.img
python3 install_disk.py out/mrs-netbsd-macppc.img
```

* **Intel with AHCI** uses the HFS+ boot volume from `build-x86.sh` and
  GPT partitions named `MRSBOOT`, `mrs-root` and `mrs-root32`. The latter
  two are NetBSD FFS. Use the GPT **partition names**, independent of filesystem
  labels. The patched EFI loader selects the i386 root on Core Duo/Solo.
  A single-root `mrs-netbsd-apm.img` needs only the first two partitions.
  The MBR image, MBR target disks (use the native `mrs-install`), hybrid Boot
  Camp maps, NVMe and Apple Silicon are unsupported.
* **New World PowerPC** uses the macppc image and an Apple partition map
  with `bootstrap` (Apple_HFS) and `root` (NetBSD/MACPPC). The latter needs
  the same A/UX block-zero block as the image (cluster 1, FFS, root flag).
  Use a separate macOS host with the target drive attached for maintenance.
  The USB-root kernel from `imac-setup.sh` still requires a stick.

### Use the shipped USB stick as the source

New images carry `install_disk.py` in the boot volume and at
`/usr/local/install_disk.py` in every NetBSD root. Installation is always
manual. The Python tool runs on the maintenance Mac because resizing uses
macOS disk utilities. It is independent of the native installer.

Copy the script from a trusted freshly built stick to a private directory on
the maintenance Mac. Use `/Volumes/bootstrap` for PowerPC if mounted. If the
Mac cannot read classic HFS, retrieve the script from the booted appliance
with `ssh root@mrs.local cat /usr/local/install_disk.py > install_disk.py`
on an SSH-enabled build, then shut down the appliance cleanly.

For a flashed Intel APM or PowerPC stick, replace `diskS` with its whole
disk identifier from `diskutil list`. Leave the stick connected and unmounted.
The installer reads the boot and root partitions directly, including any
saved settings, keys and credentials. Use only a trusted source.

```sh
cp /Volumes/MRSBOOT/install_disk.py .
diskutil unmountDisk diskS
sudo python3 install_disk.py --stick diskS
```

The last command shows requirements only. In the examples below you can
replace the image path with `--stick diskS`. The destination `diskN` must be
a separate drive. The generic MBR image carries the script too, but cannot
serve as an installation source.

### Shrink an Intel Mac volume and install

**Make and verify a backup first.** Attach the target Mac's drive externally
to a separate macOS maintenance host. Use stable power and close apps using
that drive. Resize mode refuses internal disks. It supports a single-store
APFS container or journaled HFS+ on a conventional 512-byte GPT disk.
PowerPC APM, CoreStorage, Fusion and hybrid Boot Camp maps need other
preparation. Keep the image on the maintenance host.

Use `diskutil list` to identify the external whole disk (`diskN`) and the
partition to shrink (`diskNsM`). For APFS choose the physical store on that
disk, not a synthesized volume. Substitute both identifiers below.

```sh
sudo python3 install_disk.py out/mrs-netbsd-x86-apm.img diskN --resize diskNsM
sudo python3 install_disk.py out/mrs-netbsd-x86-apm.img diskN --resize diskNsM --apply
```

The first command previews the size change, partition locations and
`diskutil` limits. The second requires typing `resize and install diskNsM`.
It runs `diskutil apfs resizeContainer` or `diskutil resizeVolume`, checks
both GPT copies, unmounts the target and uses `gpt add` and `gpt label` for
the new partitions. Each must fit entirely inside the space just released.
Only these new slices may contain leftover bytes. The installer writes and
verifies the image there. It does not delete snapshots or force an unmount.

**Changes are not atomic.** A failure can leave a smaller macOS volume,
free space or partially created partitions. Stop and inspect the map before
retrying. Do not run resize again blindly. There is no automatic rollback.
You may need to reselect the startup volume on the target Mac after resizing.

### Install into prepared slices (Intel or PowerPC)

Without `--resize`, the tool requires existing, unmounted, entirely
zero-filled slices. An empty formatted volume still contains metadata
and will be refused. This mode leaves the partition map intact.

On the maintenance host, identify the **target** physical disk with
`diskutil list`. Replace `diskN` below with its identifier. The first command
only checks the map and reads the slices. The second requires typing
`install diskN` before writing. Keep the disk offline and connected throughout.

```sh
sudo python3 install_disk.py out/mrs-netbsd-x86-apm.img diskN
sudo python3 install_disk.py out/mrs-netbsd-x86-apm.img diskN --apply
```

Only the selected slices are opened for writing. Roots are written and
verified before the boot volume. An interruption can leave partial slices
that fail the blank check. There is no automatic rollback. The tool leaves
the partition map, existing EFI partition and startup settings alone.

Disconnect the USB stick before booting to avoid duplicate root names.
Hold Option to select the appliance or the original OS. For Open Firmware,
try `boot hd:N,\ofboot.b` with the actual bootstrap partition number.
Internal boot and firmware discovery still need testing on real Macs.
Run `python3 tests/test_install_disk.py` from the repo root for offline tests.

## What is in it

The appliance has no sysinst or rc.d. `assemble.sh` builds the root
filesystem from an explicit manifest with `nbmakefs`, so anything not named is not
in the image.

| | |
|---|---|
| kernel | `MRS`: GENERIC minus everything an appliance that boots from USB cannot use (`kernel/mkconf.py`); no debugger, no symbols. All display drivers (i915/radeon/nouveau DRM, vga, genfb) and the Broadcom/Atheros/Marvell NICs and WiFi chips Macs shipped with stay. |
| userland | NetBSD's static `rescue` multi-tool (sh, ifconfig, mount, ...) plus `dhcpcd`, `wpa_supplicant`, `wpa_cli`, `mdnsd`, `dns-sd`, `envstat` and the closure of their shared libraries. `mrsd` is the only other program. |
| init | `rootfs/etc/rc`, ~100 lines, replaces rc(8): mounts tmpfs, **starts `mrsd` first** (so the screen has something on it immediately), then network and WiFi behind it. |
| boot | UEFI, MBR: p1 FAT16 ESP (`BOOTX64.EFI`, `BOOTIA32.EFI`, `boot.cfg`), p2 NetBSD FFS. The loaders are **patched efiboot builds** (`efiboot/build.sh`): the stock one wedges on Apple firmware while reading `boot.cfg` (screen fills with the EFI memory map and stops), so no `boot.cfg` is read and the flags are built in: silent (`-z`, no wait), or with `MRS_DEBUG_BOOT=1` verbose (`-v`, 3 s wait). On firmware without GOP (2006-07 Macs) the loader finds the framebuffer through UGA Draw (`efiboot/efiuga.c`). Run `efiboot/build.sh` on storm once before building images. |

Size: a 125 MiB image of which ~51 MiB is files (the old sysinst Minimal image was
1 GiB). `KERNEL_GZ=1` ships a gzipped kernel (4.7 MiB instead of 15).

## Screens

No boot messages are ever drawn. `mrsd` shows a boot screen (wordmark, sweeping
bar, what it is waiting for) until the machine has an address, then the standby
screen (see `client/src/ui/`). **Shift** during boot shows the log the console would
have shown (dmesg + the appliance log), scrollable; Shift or Esc closes it.
`Menu -> "Boot (verbose log on the console)"` is not reachable (timeout=0); edit
`rootfs/etc/boot.cfg` for a debug image.

## Knobs (environment for `build.sh`)

| | |
|---|---|
| `MRS_SERVER=host:port` | fixed server instead of Bonjour |
| `MRS_IP=`, `MRS_MASK=` | static wired address (direct cable to the Mac) |
| `MRS_SSHD=1` | sshd; keys from `storm/ssh_authorized_keys` (gitignored) |
| `wifi.conf` | `MRS_WIFI_SSID=...`, `MRS_WIFI_PSK=...` built-in network (gitignored) |
| `MRS_DEBUG_BOOT=1` | verbose kernel messages stay on screen (`-v`, 3 s wait before boot): for a Mac that hangs |
| `MRS_SELFTEST=1` | rc registers and browses a Bonjour service on the machine itself and logs the result (mdnsd/dns-sd proof; QEMU cannot carry multicast) |
| `MRS_SERIAL=1` | `debug_tty=/dev/tty00`: rc and mrsd log to the serial port (QEMU tests) |
| `KERNEL=path-on-storm`, `KERNEL_GZ=1`, `STEPS=mrsd,image,fetch` | |

## Build containers

`netbsd-kernel-build` (`Dockerfile.kernel`), `mrs-image-build` (`Dockerfile.image`) and
`mrs-netbsd-cross[:nightly]` (`../Dockerfile.cross`) live only in storm's Docker, so a prune
removes them. `build.sh` runs `images.sh` on storm after the sync and rebuilds any that is missing.

## Source tree

`/work/src` in the `mrs-netbsd-storm` volume is a git clone of `github.com/NetBSD/src`, detached
at **netbsd-11 `654655e59`** (11.1_STABLE, 2026-12-17; before that 11.0_STABLE `36cf5108d`, and 11.0 RC7
`2bf6bb2e3`). Keep other builds off this volume: netbsd-bwfm's `build-kernel.sh` checks out the last
commit before its `KERNEL_ABI_DATE`, which put the tree back on the 11.0 release `7d25f256a` more than
once, so give it its own volume (its default, `netbsd-build`).
Local edits (bwn/uwsp in `files.pci`/`files.usb`, the `ofw_autoconf.c` USB boot patch, the
generated `MRS*` configs) are re-applied by `kernel/build.sh` and the drivers' `install-tree.sh`,
so moving the tree is: `git stash; git fetch origin netbsd-11; git checkout --detach <commit>`,
then every world (`build-world.sh`, and the amd64 one into `/work/tools` + `/work/obj`), every
kernel and every `mrsd` again.

## Kernel

```
kernel/check.sh          # regenerate MRS from GENERIC and run nbconfig (seconds)
# full build + strip + gzip, on storm:
. ./host.sh; on "cd $J && docker run --rm \
  -v mrs-netbsd-storm:/work -v $J/src:/in:ro -v $J/kout:/out netbsd-kernel-build \
  bash /in/image/netbsd/storm/kernel/build.sh"
```

The Broadcom WiFi drivers:

- `driver/bwn`: `bwn(4)`, the SoftMAC chips
  (BCM43224, BCM4331, BCM4360). `kernel/build.sh` installs it into the source tree on every
  build (`driver/bwn/install-tree.sh`).
- `driver/bwfm`: `bwfm(4)`, a refresh of the
  in-tree BCM43602 driver. Not part of the MRS kernel; it builds its own.

Their firmware: `driver/firmware/README.md`.

## The stick for everybody

`release.sh` builds a stick without WiFi settings, keys or firmware that is not ours to pass on, and refuses one that has them
(`release-check.py`). The kernels come first, into `$J/kout`, `kout-i386` and `kout-macppc` (`KOUT=` names another set). It leaves in `out/release`:

- `MacRemoteScreen-stick.img.xz`: the Mac app has it inside and writes it (Settings > Other Macs). WiFi, an ssh key and
  firmware go into a partition of their own, `mrs-setup`, and every system on the stick takes them over when it starts.
- `netboot.efi`, `netbsd*.xz`, `netroot*.xz`: what Intel Macs get over the network (the same page). The settings go along, behind the root.
- `ofwboot.xcf`, `netbsd-g3.gz`: what an iMac G3 gets, after `macppc/mrsnet.fth`, for a line typed into its Open Firmware (the page shows it). Its root is on the stick (`kernel/build.sh CONF=MRSUSB ROOT_ON=sd0a`). That kernel asks for the stick on the screen and waits for it. `mrs-verbose` instead of `mrs-net` shows all of its messages.

Tests: `tests/qemu-stick.py`, `tests/qemu-netboot.py`, `tests/qemu-netboot-g3.py`.

## Tests (QEMU, real NetBSD)

```
python3 tests/qemu-boot.py    # boot screen, Shift -> log, standby
python3 tests/qemu-e2e.py     # stream from the host server, clone-mode input, HUD/brightness keys
python3 tests/qemu-cpus.py    # SSE2-only ... AVX2 CPU models: boots, picks the decoder path, decodes
```

They need `brew install qemu`, the Swift server built (`cd server && swift build`),
and an image built with `MRS_SERVER=10.0.2.2:4931 MRS_SERIAL=1`. QEMU has no WiFi
hardware: the WiFi controls are unit-tested with a mock backend and by hand only.

## One stick for every Mac

`./build-multi.sh` builds the PowerPC and the Intel stick and joins them (`merge-multi.py`) into
`out/mrs-netbsd-multi.img`: one Apple partition map with the PowerPC partitions first (they keep their
numbers, for `boot usb1/disk@1:2,\ofboot.b`), then the Intel boot volume and both Intel systems. Each
Mac takes its own half: Open Firmware and the PowerPC kernel go by partition type, the Intel loader by
name, and installing to the disk copies only the half this Mac runs. The same three systems as on the
separate sticks, byte for byte. Tests: `tests/qemu-ppc.py IMG`, `tests/qemu-install-mbr.py`.

An earlier version put an MBR next to the Apple map; Apple's Intel firmware ignored the MBR and did not
list the stick.

## Other architectures

`ARCH=i386 ./build.sh` and `ARCH=macppc ./build.sh` build the same image for 32-bit x86
and PowerPC. They need that port's toolchain and base system there first
(`build-world.sh`, ~25 min each) and a kernel (`MACHINE=i386 kernel/build.sh`).

| | boot | tests |
|---|---|---|
| amd64 | UEFI: `BOOTX64.EFI` and `BOOTIA32.EFI` (64-bit CPU behind 32-bit EFI) | `tests/qemu-{boot,e2e,cpus}.py` |
| i386 | UEFI: `BOOTIA32.EFI` only; `ARCH=i386 STEPS=mrsd,image,apm,fetch` makes the APM stick `out/mrs-netbsd-i386-apm.img` | `ARCH=i386 tests/qemu-e2e.py` |
| macppc | Open Firmware: Apple partition map, HFS volume with `ofwboot.xcf`, big-endian FFS root | `tests/qemu-ppc.py` (QEMU mac99) |

Rust: amd64 uses the prebuilt `x86_64-unknown-netbsd` std; i386 and PowerPC are tier-3 and
use nightly `-Zbuild-std` (`build-mrsd-tier3.sh`, container `mrs-netbsd-cross:nightly` built
from `image/netbsd/Dockerfile.cross`). PowerPC links with the NetBSD cross GNU ld; lld cannot.
PowerPC decodes with FFmpeg's libavcodec where the CPU has AltiVec: `ffmpeg-ppc.sh` builds 7.1.1 with only
its H.264 decoder, unmodified, LGPL 2.1 or later (who passes an image on has to offer that source and a way to
relink). `client/native/test/changes.c` checks the map of changed blocks against recorded streams.
The PowerPC image step needs `hfsutils` (`Dockerfile.image` -> `mrs-image-build`).

## PowerPC stick on a real Mac

`./flash.sh /dev/rdiskN out/mrs-netbsd-macppc.img`, then hold Option at power-on: the iBook G4
PowerBook6,3 lists the stick (2026-10-17). The PowerBook6,5 has never listed it, the same stick and
image included (2026-10-17 and 2026-11-15, locked and unlocked boot volume, four probe layouts);
boot it from Open Firmware with `boot usbN/disk@1:2,\ofboot.b`. `flash.sh` writes the image with the HFS volume headers (blocks
`start+2` and `start+count-2` of each `Apple_HFS` entry) zeroed so macOS mounts nothing during
the read-back, puts them back afterwards, then checks those sectors and the whole stick against
the image (`stick = image (sha256 ...)`). Nothing on a PowerPC stick is mounted by macOS, so it
must be byte-identical.

If the stick is not listed, debug it from Open Firmware (Cmd-Opt-O-F at power-on). The iBook G4
has no `ud` alias; the stick is a `disk@1` under one of the USB controllers:

```
devalias                      \ usb0 / usb1 / usb2
dev usb1 ls                   \ the stick: disk@1
dir usb1/disk@1:2,\           \ partition 2 = "bootstrap" HFS: ofboot.b, ofwboot.xcf
boot usb1/disk@1:2,\ofboot.b  \ boot it by hand (what the Option picker runs)
```

`MAC-PARTS: bad partition` / `can't open the dir device` on `dir` with a correct partition map
means the HFS volume header is missing. That was the bug: `flash.sh`'s read-back piped
115 MiB of `dd` into `head -c` for a 114.06 MiB image; `dd` died of SIGPIPE, `pipefail` +
`set -e` ended the script without a message right after `verifying...`, and the zeroed headers
never went back. Mac OS X 10.4 on the iBook showed the same thing as a disk error on the 16 MB
volume and `fsck_hfs` stopping after `(NO WRITE)`. To check a stick from macOS:

```
sudo dd if=/dev/rdiskN bs=512 count=3 | xxd | grep -v ' 0000 0000 0000 0000 0000 0000 0000 0000 '   # ER, PM Apple_partition_map, PM bootstrap Apple_HFS
sudo dd if=/dev/rdiskN bs=512 skip=66 count=1 | xxd | head -1          # 4244 ("BD") = plain HFS header present
sudo dd if=/dev/rdiskN bs=1m count=115 | head -c 119603200 | cmp - out/mrs-netbsd-macppc.img   # silent = identical
```

(66 = the bootstrap volume at block 64, + 2; the 119603200 and 115 are that image's size in bytes
and MiB, rounded up.)
