# fthd - FaceTime HD camera (PCIe, Broadcom 1570)

video(4) driver for the camera of the 2013-2017 MacBooks (MacBookAir6,x/7,x, MacBookPro11-14, ...).
Older ones have a USB camera, which NetBSD's uvideo(4) runs.

- `fthd.c` is a port of the Linux driver [facetimehd](https://github.com/patjak/facetimehd) and
  carries its licence, **GPL-2.0-only**. A kernel with it in can only be passed on under the GPL.
- The firmware and calibration files are Apple's and not in the repo: `../firmware/fthd/fetch.sh`
  takes them out of Apple's 10.12.6 update. `assemble.sh` puts them in `/libdata/firmware/fthd`.
- `kernel/build.sh` installs it into the source tree (`install-tree.sh`); `mkconf.py` adds
  `fthd* at pci?` to the amd64 kernel.

What differs from Linux: the chip is off until `/dev/video0` is opened and off again after the last
close, so it cannot hold up a boot or a suspend; one rate, 15 fps (what mrsd sends); YUYV only; page
table slots without a buffer point at a page of the driver's instead of physical page 0.

Messages are in `dmesg` (also the firmware's own), on the console only when something fails.

## Trying a change

- `test/run.sh`: the driver on this computer against a simulated camera (start, stream, sleep, firmware that
  hangs at any command), about 11 s. It checks the driver against the protocol as Linux describes it, not the chip.
- `module/build.sh`: the driver as a module, loaded over ssh without a reboot. Only on a kernel without it built in.
