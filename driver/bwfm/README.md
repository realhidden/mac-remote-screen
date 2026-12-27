# bwfm(4) PCIe: Broadcom FullMAC 802.11ac for NetBSD

A refresh of NetBSD's PCIe attachment for Broadcom FullMAC wireless chips,
aimed at the **BCM43602** (PCI `14e4:43ba`). On a FullMAC chip the firmware
runs the 802.11 state machine, and the driver talks Broadcom's msgbuf protocol
over PCIe rings. The SoftMAC chips (BCM43224, BCM4331, BCM4360) need a
different driver.

NetBSD already has this attachment (`sys/dev/pci/if_bwfm_pci.c`, in amd64
GENERIC as `bwfm* at pci?`), but it is a 2018 sync of OpenBSD's driver. The
two files here are the in-tree ones with OpenBSD's `if_bwfm_pci.c` rev 1.78
(2025) grafted in, keeping the NetBSD glue: firmware selector tables,
`MEXTMALLOC` clusters and workqueue-based flowring commands.

## Status

Compiles into a NetBSD 11 amd64 kernel. **Not yet tested on hardware.**

## What changes over the in-tree driver

- NVRAM conversion and upload, with the random-seed footer (was a TODO).
- Shared-area version 6/7 negotiation: host capabilities, host-ready doorbell,
  completion-ring item sizes for v7 firmware.
- The PCIE2 register block as its own BAR0+0x2000 subregion, plus the
  rev >= 64 register layout.
- Concurrent ioctls: one buffer per request, matched by transaction ID. The
  single shared buffer let two callers get each other's responses.
- `MSGBUF_TYPE_IOCTLPTR_REQ_ACK` is handled; ignoring it leaked every ioctl
  request buffer.
- TX request IDs are pktid + 1, so `request_id` 0 stays reserved.
- Flowring DMA memory is freed from the workqueue, not the interrupt handler.
  A failed flowring create no longer leaks the pool command and the queued
  mbuf or dereferences a NULL `ring->m`.
- `if_start` restarts no longer call `ifp->if_start(ifp)` from the interrupt
  handler.
- Mailbox (FN0) interrupts are handled instead of printed.

## Building

In an existing NetBSD source tree:

```sh
. ./install-tree.sh
SRC=/usr/src install_bwfm_tree
```

This replaces `sys/dev/pci/if_bwfm_pci.c` and `if_bwfm_pci.h`. `files.pci` and
GENERIC need no change, so build the kernel as usual. It cannot be a module:
the built-in driver would claim the device first.

Or build a kernel from scratch in Docker:

```sh
./build-kernel.sh
```

This fetches netbsd-11 (pinned to `KERNEL_ABI_DATE`), builds the toolchain
once and writes `kernel/netbsd-BWFM`, which is GENERIC plus this driver.

## Firmware

The BCM43602 firmware is in
[linux-firmware](https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git)
(`brcm/brcmfmac43602-pcie.bin`, under `LICENCE.broadcom_bcm43xx`). Install it
as `/libdata/firmware/if_bwfm/brcmfmac43602-pcie.bin`.

An NVRAM file is optional, since the card's OTP carries the board data and the
MAC address. To override something, put it in
`/libdata/firmware/if_bwfm/brcmfmac43602-pcie.txt`.

## License

ISC, see [LICENSE](LICENSE).
