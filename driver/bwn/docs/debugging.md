# bwn(4): debugging

Diagnostic sysctls, the boot-timing hook, the userland tools in `tools/` and
the host-side tests in `tests/`.

## options BWN_DEBUG

`BWN_DEBUG` is a kernel option (`defflag opt_bwn.h BWN_DEBUG` in
`files.bwn`):

```
options 	BWN_DEBUG
```

It enables the diagnostic `hw.bwn.*` sysctls listed below. Without it only
the production sysctls exist (`net80211`, `bw`, `ht`, `ampdu`, `ampdutx`,
`hwcrypto`, `wme`, `txrate`, `rxstats`; see the README). The defaults in the
tables below are the driver's behaviour in either kernel; `BWN_DEBUG` only
makes them visible and writable.

All nodes are created once the root file system is mounted. "Next
association" means the value is read when associating; apply it with
`ifconfig bwn_pci0 down up`. Writes that touch the chip are serialized with
the interrupt path (see driver.md, "Locking rules").

## Kernel messages

A production kernel logs only the attach line, the chip identification, the
interrupt, and events that need attention: a chip left inert, a TX stall
reset, a chip reset or resume result, the dead-ACK restart, TX aggregation
giving up, and errors. Everything else is debug output:

- NetBSD side: `BWN_DPRINTF()` and `BWN_TRACE()` (EROM and BAR dumps, PHY
  identification, power-up steps, net80211 state changes, block-ack
  sessions, channel width, association details). With `BWN_DEBUG` they print
  as `aprint_normal` (`BWN_TRACE` also writes the cache back with `wbinvd`,
  so the message buffer that survives a warm reset ends at the last step
  reached); otherwise as `aprint_debug`, visible after `boot -x`.
- b43 side: `b43info()` follows `b43_modparam_verbose`, which is
  `B43_VERBOSITY_INFO` with `BWN_DEBUG` and `B43_VERBOSITY_WARN` otherwise
  (firmware version, PHY and radio calibration details, BMC init).
- Traces: the TX status trace (`hw.bwn.txstrace`), the aggregate trace
  (`hw.bwn.aggtrace`) and the DMA traces in `b43/bwn_dma.c` default to off
  without `BWN_DEBUG`.

## Diagnostic sysctls

### Bring-up

| Name | Type | Default | Meaning |
|---|---|---|---|
| `hw.bwn.b43` | int RW | 0 | Write 1: bring the core, firmware and PHY up without creating the interface (kthread `bwnb43`). Reads 1 once b43 is attached. `hw.bwn.net80211=1` does this step itself when needed. |

### 802.11n/ac link settings

Every write also resets the rate ladder.

| Name | Type | Default | Meaning |
|---|---|---|---|
| `hw.bwn.txmcs` | int RW | 16 | HT TX: -1 legacy, 0-15 pin MCS, 16 adapt MCS 0-7, 17 adapt including MCS 12-15, 32+n pin VHT MCS n (aggregates only), 48+n the same with two streams. 18-31 and 42-47 are rejected. Pinned VHT MCSs ignore `vhtmax`. |
| `hw.bwn.txop` | int RW, 0-8160 | 3008 | TX burst TXOP in us (EDCF, SIFS-spaced frames); 0 = plain DCF. 8160 is the largest TXOP an AP can advertise. Applied immediately in RUN. |
| `hw.bwn.vhttx` | int RW, 0-1 | 1 | VHT rates for aggregated TX when associated as VHT on a 40/80 MHz channel. |
| `hw.bwn.vhtmax` | int RW, 0-9 | 7 | Highest VHT TX MCS on the ladder. MCS 8-9 fail on the BCM4360 board. |
| `hw.bwn.vhtnss` | int RW, 1-2 | 2 | VHT TX streams: 2 adds the two-stream MCSs above one-stream MCS 7 to the ladder. |
| `hw.bwn.htrungs` | int RW | 0 | 1: HT40 MCS 0-7 under the VHT80 ladder (next association). See driver.md, "Rate control". |
| `hw.bwn.tx40` | int RW | 1 | Send HT frames 40 MHz wide on a 40/80 MHz channel. |
| `hw.bwn.sgi` | int RW | 0 | Short GI on TX where the AP supports it. |
| `hw.bwn.sgi_ap` | int RO | | The AP's SGI support from its association response: 1 HT20, 2 HT40, 4 VHT80. |

### Rate control

| Name | Type | Meaning |
|---|---|---|
| `hw.bwn.txratestate` | string RO | The ladder (current entry starred; plain numbers are Mbit/s, `mN` = HT MCS N, `vN[x2]` = VHT MCS N [two streams]) and its counters. |

### Channel and scan

| Name | Type | Default | Meaning |
|---|---|---|---|
| `hw.bwn.forcechan` | int RW | 0 | Tune to this channel and stay there, ignoring net80211; 0 = follow net80211. Applied immediately. If beacons appear on a forced channel that a scan does not find, the radio is fine and the scan is wrong; if nothing appears, the radio cannot hear that channel. |
| `hw.bwn.only5g` | int RW | 0 | Active channel set for the next scan: 1 = 5 GHz only, > 14 = only that channel, 0 = everything. Every scan result reports the same signal, so net80211's AP choice is otherwise the first match. |

### Statistics

All read-only strings.

| Name | Meaning |
|---|---|
| `hw.bwn.intrstats` | Interrupt handler entries, early exits and lost MSIs; last reason and mask (`mask_read` from hardware, `mask` as last written); DMA reasons; TX engine registers; XMITSTAT; ring head/tail/used; RX engine status and index, the driver's RX slot and full-ring underflows. Read through the driver's accessors; a userland MMIO read of IRQ_REASON cannot replace it. |
| `hw.bwn.htstats` | HT association, the AP's MCS set, active RX block-ack TIDs, ADDBA/DELBA/held/old/dup/skip/A-MSDU counters, RX frame types, frames at 40+ MHz, bandwidth, the AP's HT Operation byte, net80211 duplicate and CCMP replay counts. |
| `hw.bwn.ampdustats` | TX block-ack session state, sequence, BARs sent, plus b43's aggregation counters. |
| `hw.bwn.cryptostats` | `hwcrypto` mode, pairwise key location and slot, hardware-decrypted / undecrypted-dropped / per-TID replay drops, net80211 CCMP counters. |
| `hw.bwn.prof` | Cumulative calls and microseconds per path (intr, rx, txs, if_start, encap, queue). TSC-based, converted assuming a 1.6 GHz TSC. |
| `hw.bwn.rxmcs` | HT RX frames by bandwidth and MCS; unicast data received with the Retry bit. |

### RX diagnostics

| Name | Type | Default | Meaning |
|---|---|---|---|
| `hw.bwn.rxdbg` | int RW | 0 | 1: log every received frame before net80211. A write also restarts the 16-frame log (see "RX frame log"). |
| `hw.bwn.bmcloop` | int RW | 0 | wl's `bmc_init` loopback: the BMC loops transmitted frames back into RX, testing the RX chain without RF. A write re-runs the BMC init live (the bit only takes effect through the INITREQ handshake). |

### TX header, DMA and aggregation

| Name | Type | Default | Meaning |
|---|---|---|---|
| `hw.bwn.txstrace` | int RW | 16 | Number of TX status packages to log. |
| `hw.bwn.frameoff` | int RW | 0 | Offset of the 802.11 frame in the TX DMA slot (the microcode's frame pointer); 0 = default 128 (4-byte prefix + 124-byte TX header). |
| `hw.bwn.rateshift` | int RW, -16..16 | 0 | Move the RateInfo[0] block in the AC TX header by N bytes; 0 = as built. |
| `hw.bwn.poke0` .. `poke3` | int RW | -1 | TX header u16 poke: `(byte offset << 16) \| value`; -1 = unused. |
| `hw.bwn.hdrdump` | string RO | "none" | DMA slot head of the last TX frame, as 16-bit words. Captured on every 64th frame unless a probe (`rateshift`, `poke*`) is armed. |
| `hw.bwn.toe` | int RW | 2 | Byte 0 of the 4-byte TX DMA prefix; 2 = wl's value (`wlc_toe_add_hdr`), 0 = zeros. |
| `hw.bwn.frameid` | int RW | 1 | TxFrameID layout: 1 = wl's `(seq << 5) \| fifo`, 0 = b43's `(slot << 3) \| fifo`. Change only while TX is idle. |
| `hw.bwn.txforce` | int RW | 0 | RFSEQ trigger (PHY 0x402) writes around the TX doorbell: 1 = 0x491D after, 2 = rx2tx 0x0001 after, 3 = 0x491D before and after, 0 = off. |
| `hw.bwn.txflush` | int RW | 0 | wl's per-frame tail on the BCM4352/4331/4360 (`wlc_txfifo`): a discarded MACCTL (0x120) read after the doorbell, a PCIe posted-write flush. Costs ~30 us per frame under DMA load. |
| `hw.bwn.wlupmask` | int RW | 0xf | wl up-path register parity writes: 1 = 0xa00 bit 0 cleared at the end of up, 2 = SHM 0x78c-0x790 = MAC address, 4 = reg 0x24 = 0x10000, 8 = reg 0x688 &= 0xfff. Set before `hw.bwn.net80211=1`. See core.md, "wl up-path parity writes". |
| `hw.bwn.wlshm` | int RW | 1 | Apply wl's non-default init SHM writes on the next init (see core.md, "Host flags"). |
| `hw.bwn.mcl` | int RW, -1..0xffff | -1 | Replace the AC TX header's MacTxControlLow; -1 = built-in (wl's STMSDU \| IACK \| 0x800). |
| `hw.bwn.series` | int RW | -1 | OR mask for the series control word's protection field (0x4, 0x8, 0xc); -1 = built-in wl choice, 0 = none. |
| `hw.bwn.aggmclclr` | int RW | 0x0800 | MacTxControlLow bits cleared on aggregated frames. |
| `hw.bwn.aggmclset` | int RW | 0 | MacTxControlLow bits set on aggregated frames. |
| `hw.bwn.aggmpdumax` | int RW | 32 | MPDUs per aggregate (header cache field). |
| `hw.bwn.aggretries` | int RW | 2 | Retransmits of an unacked aggregated MPDU before it is dropped with a BAR. |
| `hw.bwn.aggtrace` | int RW | 24 | Number of aggregate TX statuses to log. |
| `hw.bwn.pawatch` | int RW | 0 | Write N: clear the stats and watch the PA registers during the next N frames' TX. |
| `hw.bwn.pawatch_ms` | int RW, 1-100 | 4 | PA watch spin window per frame, ms. |
| `hw.bwn.pawatch_stats` | string RO | | Accumulated PA watch result for the armed run. |

### PHY and TX power (AC-PHY)

| Name | Type | Default | Meaning |
|---|---|---|---|
| `hw.bwn.txidx` | int RW, 0-127 | 0 | Fixed TX power index; 0 = per bandwidth (90 at 20/40 MHz, 52 at 80 MHz). Applied live. |
| `hw.bwn.crsforce` | int RW | 0 | Write 1-255: force `crs_min_pwr`, applied live (the driver can suspend the MAC when userland cannot); 0 = leave alone. |
| `hw.bwn.txloop` | int RW | 0 | Closed TX power loop. Keep off: with the dead power detector the microcode rails the power index to 0. |
| `hw.bwn.txiq5g` | int RW, -512..511 | -160 | 5 GHz TX IQ compensation coefficient a (table 0x0c, all cores); the working window is -64..-256. Applied live. |
| `hw.bwn.elnagain` | int RW | 11 | External LNA gain in dB when the board data has none; 0 = no eLNA. |
| `hw.bwn.pwrdbg` | int RW | 0 | Write 1: dump the TX power control state (loop registers, per-path PA detector estimate, targets). |

See ac-phy.md for what these measure.

### Notes on the TX probes

- `hw.bwn.pawatch` samples, for each of the next N frames, radio 0x6f/0x26f
  (PA2G_CFG1 of both TX cores; 0x0000 -> 0xff07 when the rx2tx RFSEQ keys the
  PA) right after the doorbell for `pawatch_ms`, plus PHY 0x403
  (RfseqStatus0), 0x402 (RfseqTrigger) and 0x720 (OverrideTxPus0), with the
  ring lock held. A 2 Mbit/s management frame owns the air for ~400 us, so a
  keyed PA cannot escape a 4 ms window. A userland sampler cannot do this: at
  ~2 us per MMIO read, 1e6 reads span ~1 s.
- `hw.bwn.txforce`: 0x491D (rx2tx + updategains + scd_shut_off +
  ocl_wake_on_rifs) is the value the microcode's TX-start chain commits at
  0x3ED; a driver write of it keys the PA directly. A write after the doorbell
  is swallowed while the engine processes the frame.
- `hw.bwn.txflush` is the only per-frame register operation in wl's TX path
  that bwn lacks (SHM 0xa8 is FIFO 4/BCMC only; FIFO suspend/resume and the
  MACCTL wake override belong to mute/quiet/PM state changes). It is off
  because the doorbell is the last write before the status, so no flush is
  needed.
- `hw.bwn.toe` and `hw.bwn.frameid` select wl's or b43's layout of the TSO
  prefix and frame ID (see core.md, "TX header").

## RX frame log

(bwn_b43_rx)

The first 16 received frames after bring-up (and every frame while
`hw.bwn.rxdbg` is set) are logged before net80211 sees them (`BWN_DPRINTF`, so a production kernel
shows them only after `boot -x`).
This tells "the radio does not hear that channel" from "it hears frames and
net80211 discards them"; a scan that finds nothing looks the same either way.

## Boot timing hook

bwn reports bring-up and association milestones through

```c
void bwn_boot_mark(const char *label);
```

`if_bwn_pci.c` defines it as a weak no-op. A platform that times its boot
provides a strong definition elsewhere in the kernel; bwn itself keeps no
timestamps. The hook is called from autoconf, kernel threads and net80211
callbacks (some at IPL_NET), so it must not sleep. Labels:

| Label | When |
|---|---|
| `kernel: bwn attach (autoconf)` | `bwn_pci_attach()` entry. |
| `wifi: bring-up start` | Bring-up thread started (`hw.bwn.net80211=1`). |
| `wifi: firmware and PHY up` | b43 core, firmware and PHY initialized. |
| `wifi: interface attached` | net80211 attach done, `bwn_pci0` exists. |
| `wifi: interface up` | `bwn_if_init()`. |
| `wifi: scan`, `wifi: auth`, `wifi: assoc`, `wifi: associated (RUN)` | net80211 state transitions. |
| `wifi: pairwise key (4-way done)`, `wifi: group key` | Key installed. |
| `wifi: carrier (port open)` | Link raised in a WPA BSS. |

A label may be reported more than once (reassociation); the platform decides
whether to keep the first or the latest.


## Userland tools

`tools/` holds diagnostics used while porting and bringing up the BCM4360.
The C tools are NetBSD userland programs, cross-built with the NetBSD
toolchain:

```sh
x86_64--netbsd-gcc -O2 -static -o d11shm d11shm.c
```

Binaries are not kept in the repository. The register tools map the chip's
BAR0 through `/dev/mem` (run as root, at a securelevel that allows it); BAR0
is the physical address of the device's first memory BAR (`pcictl pci0 dump
-b B -d D`). BAR0 shows whatever core the backplane window maps (see core.md,
"BAR0 windows and core switching"), normally the d11 core once the driver is
up. Tools that do not suspend the MAC race the microcode by design; see
"Locking rules" in driver.md before writing anything with them on a live
interface.

### C tools (NetBSD)

| Tool | Usage | What it does |
|---|---|---|
| `d11shm.c` | `d11shm BAR0 [SECS]` | Reads the microcode's macstat counters (rev 40+ layout at SHM byte 0xE0); with SECS, two snapshots and the deltas. No MAC suspend. |
| `d11txstate.c` | `d11txstate BAR0 [N]` | Read-only snapshot of the TX-side MMIO state: DMA engine 0/1 control, pointer, index and status, IRQ reason/mask, XMITSTAT. |
| `shmdump.c` | `shmdump BAR0 [BYTES]` | Dumps the SHM data bank (routing 1) as "byteoff word" lines. No MAC suspend. |
| `phydump.c` | `phydump BAR0 [FIRST LAST]` | Prints every AC-PHY register in the range as "reg value" lines, for diffing against `wlbox-dump.py phydump` under wl. Skips the table ports 0x00d-0x012. |
| `phytxf.c` | `phytxf BAR0 FIRST LAST SECS [K]` | Reads AC-PHY registers while phydebug shows TXF and again right after, printing "reg txf idle"; shows what the PHY is told to do during a transmission. Needs TX traffic. |
| `phyforce.c` | `phyforce BAR0 NSAMP VAL0 [VAL1 VAL2]` | While phydebug shows TXF, keeps writing TXE0_PHYCTL/1/2 (0x50c/0x514/0x516) and histograms the phydebug values seen. |
| `ctlhist.c` | `ctlhist BAR0` | On each phydebug TXF onset, records TXE0_PHYCTL, the ihr065 window base and phydebug change by change for the first ~48 events. |
| `psmpc.c` | `psmpc BAR0 NSAMP [MASK]`, `psmpc BAR0 NSAMP trace [NWIN]` | Samples the PSM program counter (psmdebug, MMIO 0x154) and histograms it; or run-length encodes phydebug around the first PDBG_TXF onsets. |
| `mmio32.c` | `mmio32 PHYS COUNT` | 32-bit reads from a physical address via `/dev/mem`. |
| `mmio32w.c` | `mmio32w PHYS VALUE` | One 32-bit write to a physical address, then a read back. |
| `pcicfg32.c` | `pcicfg32 BUS DEV FN REG` | 32-bit PCI config read via `/dev/pci0`. |
| `pcicfg32w.c` | `pcicfg32w BUS DEV FN REG VALUE` | 32-bit PCI config write via `/dev/pci0`, then a read back. |
| `tcpburst.c` | `tcpburst -s PORT`, `tcpburst HOST PORT MB [KBSIZE]` | Crude TCP throughput probe: the client streams MB megabytes, the server counts them; both print MB/s. Portable. |

### Other tools

| Tool | What it does |
|---|---|
| `cut-wl-ac-firmware.py` | `cut-wl-ac-firmware.py <wlc_hybrid.o_shipped> <outdir>`: cuts the fifteen AC-PHY firmware blobs and the PHY data tables (`acphy2069.fw`) out of wl 6.30.223.271, the firmware in b43-fwcutter format, and validates every initvals file the way `b43_write_initvals()` walks it. |
| `ucode-bitfields.py` | `ucode-bitfields.py ucode42_disasm.txt`: re-renders a d11 microcode disassembly with the field-encoded opcodes (SRX, ORX, JZX, JNZX, JNEXT, JEXT) decoded. |
| `wlbox-dump.py` | Runs on Linux with Broadcom's hybrid `wl.ko` driving the same BCM4360: dumps PHY registers (`phydump`), SHM/MMIO snapshots (`snap`, `watch SECS`) and phydebug histograms (`pdbg N`) in the same formats as the NetBSD tools, for comparison. |
| `android-monchan.c` | Android (NDK) helper: sets the monitor channel of a Qualcomm phone's wlan0 through private wireless ioctls, for over-the-air captures. |

## Tests

`tests/` holds host-side checks; they need no NetBSD kernel and no hardware.
The Python ones extract C functions from the driver source, wrap them in mocks
and compile them with the host `cc`:

```sh
python3 tests/<name>.py
```

`tests/acphy/run.sh acphy2069.fw` runs the whole AC-PHY code (bring-up, every
channel and bandwidth, several boards, timeouts) against a register-level chip
model under ASan and UBSan, and compares the order and effect of its register
writes with a recorded run. See the comments in `run.sh` and `chip.c`.

| Test | Checks |
|---|---|
| `amt.py` | The MAC filter / AMT writer against the rev 40 address-match object layout. |
| `sprom11.py` | The SPROM rev 11 decoder against descriptor-position fixtures. |
| `txhdr.py` | The AC TX header's MacTxControlLow and series control word against wl's builder. |
| `rate11g.c` | The legacy rate choice (`bwn_rate11g.h`) against the old ladder on made-up links: `cc -o /tmp/r tests/rate11g.c && /tmp/r`. |
| `ratesim.py` | Not an extraction: a Python model of the rate ladder's thresholds that prints goodput and time-at-rate for sample links. |

`capture-signal.py` is a helper, not a test: it compares the radiotap
signal/noise distributions of two pcap captures
(`python3 tools/capture-signal.py before.pcap after.pcap`).
