# bwn(4): the NetBSD side

Reference for the NetBSD side (`if_bwn_pci.c`, `bwn_net80211.c`, `bwn_ampdu.c`, `bwn_ht.c`, `bwn_crypto.c`, `bwn_rate.c`, `bwn_debug.c`, `bwnvar.h`, `bwn_priv.h`), `files.bwn` and `install-tree.sh`:
architecture, locking, hardware quirks, required orderings, pitfalls and the
measurements behind the defaults. Function names in parentheses under a
heading are where the topic lives in the code.

## Architecture

### Layering

| Layer | Files | Role |
|---|---|---|
| NetBSD side | `if_bwn_pci.c` | PCI attach, EROM scan, hardware check, SPROM/OTP, BCM4360 power-up, firmware, interrupts, suspend/resume, TX stall reset. |
| | `bwn_net80211.c` | net80211 attach and hooks (newstate, scan, RX hand-off, if_start/init/stop/ioctl, TX completion), production sysctls. |
| | `bwn_ampdu.c` | RX reorder buffer, block-ack action frames, TX A-MPDU sessions. |
| | `bwn_ht.c` | HT/VHT capability IEs, association parsing, channel width, WME. |
| | `bwn_crypto.c` | net80211 key hooks for hardware CCMP, RX key and replay checks. |
| | `bwn_rate.c` | Rate ladder, TX-status feedback, data and management rates. |
| | `bwn_debug.c` | Diagnostic sysctls (`options BWN_DEBUG`). |
| | `bwnvar.h`, `bwn_priv.h` | Softc; shared constants, b43-side knobs and cross-file functions. |
| Boundary | `b43/bwn_b43.h` | The only header the glue includes from the b43 side. NetBSD types only; no Linux compat type crosses it. |
| b43 port | `b43/` | Linux b43 v6.6.151 (`b43_main_glue.c` from `main.c`, the PHY, radio and table files, `b43_ppr.c`) plus native `bwn_*` files: `bwn_b43.c` (builds the b43 structures, firmware, SPROM extraction), `bwn_dma.c` (RX ring, interrupt handler), `bwn_tx.c` (TX ring, TX header, TX status), `bwn_bcma.c` (bcma subset), `bwn_os.c` (NetBSD primitives the shim cannot call). NetBSD/BCM4360 changes to upstream code are marked `bwn:`. |
| Compat | `compat/` | The Linux API subset b43 uses (`compat/bwn_linux.h`, `compat/linux/*`) and a bcma/ssb header subset. bcma register access goes through the PCIe BAR0 windows. |

The b43 knobs that the glue exposes as sysctls are variables in `b43/`; the
glue redeclares them `extern` because their own headers pull in
`linux/kernel.h`, which only files of the `bwn_b43` attribute may include.

### Threads and locks

| Context | Runs | Lock held |
|---|---|---|
| Hardware interrupt | `bwn_intr` -> `bwn_b43_intr` | MPSAFE; holds `b->lock` (struct bwn_b43, a spin mutex at IPL_NET) throughout. Touches only the chip, the DMA rings and the A-MPDU state. |
| Softint (SOFTINT_NET) | `bwn_b43_softint` -> `bwn_b43_rx`, `bwn_b43_tx_done` | Kernel lock. Delivers received frames to net80211 and TX outcomes to rate control. |
| `if_start`, ioctl, newstate, key hooks | net80211 paths | Kernel lock; `if_start` takes `b->lock` per queued frame. |
| sysctl handlers | `bwn_sysctl_*` | Kernel lock. |
| Callouts | scan dwell, lost-MSI watchdog, RX reorder timeout, heal | Kernel lock. |
| Kernel threads | `bwnattach` (bring-up), `bwnresume` (resume re-init) | Kernel lock where they call into net80211; they sleep (firmware upload). |
| Every register accessor | `bcma_read*/write*` in `b43/bwn_bcma.c` | The bus lock `bus->lock`, across the window check, the window switch and the access. |

b43's own mutexes and spinlocks are no-ops in the shim (`spin_lock_irqsave`
only raises to splnet): its control path runs under the kernel lock and the
data path is serialized by `b->lock`.

## Locking rules

- Every register access holds the bus lock. That makes a single access
  atomic with respect to the BAR0 window, nothing more.
- Multi-register sequences are not atomic under the bus lock: SHM access
  (control word, then data), PHY indirect access (address, then data), radio
  indirect access, and the table engine (table/offset, then data). An
  interleaved access from another CPU selects a different address between the
  two halves.
- The interrupt and TX paths hold `b->lock`, so they are serialized with each
  other. Any other path that touches the chip (a sysctl handler, a callout, a
  calibration trigger) must take `b->lock` too, or run with the MAC
  suspended. A periodic SHM reader without it hangs the microcode under TX
  load.
- After suspend has stopped the interface, nothing may touch the chip until
  resume has powered it back up (see "Suspend and resume").

## Attach and bring-up

(bwn_pci_attach, bwn_hw_lookup, bwn_attach_inert, bwn_pci_attach_fw,
bwn_attach_thread)

- Attach maps BAR0, parks the BAR0 window on ChipCommon, scans the EROM and
  looks the chip up in `bwn_hw_supported[]` (chip ID, 802.11 core revision
  bitmap, PHY type). An unlisted chip, a failed BCM4360 power-up or an
  unexpected PHY type leaves the device inert: no sysctls, empty pmf
  handlers.
- The sysctl nodes are created from `config_mountroot()`. Everything past
  identification starts at runtime through `hw.bwn.net80211=1` (or
  `hw.bwn.b43=1` for the core alone in a `BWN_DEBUG` kernel), never during
  autoconf: the EFI loader boots one kernel with no fallback, so a boot-time
  hang would make the machine unbootable, while a runtime failure costs a
  reboot.
- The b43 bring-up and the net80211 attach run in a kthread, never in the
  sysctl handler. The handler holds the sysctl lock, and
  `ieee80211_ifattach()` creates net80211's sysctl nodes, which takes it
  again; attaching from the handler self-deadlocks.
- net80211 attach follows `if_iwi.c`: rates and channels, `if_initialize`,
  `ieee80211_ifattach`, percpuq, `if_register`, then the hook overrides and
  media. The crypto hooks are installed after `ieee80211_ifattach()`, which
  installs net80211's defaults.

### Firmware loading

(bwn_load_fw_blob)

- firmload(9) builds the path as `<prefix>/<drvname>/<imgname>` and uses
  imgname verbatim; it appends no extension. Every blob is named `*.fw`, so
  `bwn_load_fw_blob()` appends `.fw` itself when the basename has no dot (a
  dot in a directory component such as `v1.2/ucode` does not suppress it).
- If `bwn/v4/NAME.fw` is not found it retries the flat layout
  `bwn/NAME.fw`.
- `firmware_open()` fails before the root file system is mounted; the
  firmware is read during the runtime bring-up, which always runs later.

## Backplane access and EROM

(bwn_window_read32, bwn_scan_erom, bwn_identify_phy, bwn_4331_quiesce)

- The bring-up needs the ChipCommon, 802.11 (d11, core 0x812) and PCIe host
  bridge cores from the EROM. The bridge is PCIe gen1 (core 0x820) on the
  BCM43224/BCM4331 and gen2 (0x83c) on the BCM4360; b43 only needs it
  listed, the `bcma_host_pci_*` calls on it are stubs.
- Some boot firmware leaves the BCM4331's 802.11 core enabled with its DMA
  engines running (Linux resets it in `arch/x86/kernel/early-quirks.c`). `bwn_4331_quiesce()` resets the core so
  it stops writing into memory the kernel owns; the b43 bring-up resets it
  again properly.

## BCM43224 handed over with its core off

(bwn_d11_running, bwn_pci_attach, bwn_b43_bringup)

- The firmware can hand the chip over with the 802.11 core in reset and
  unclocked (wrapper ioctl 0x0, reset 0x1). Seen on a MacBookAir5,1 at most
  warm restarts and at some power-button starts; otherwise it comes running
  (ioctl 0x2055, reset 0x0).
- PHY_VER then read as garbage and the next config access never completed:
  the machine froze during autoconf, and not even NMIs got through. So
  `bwn_pci_attach()` asks the core's wrapper first and leaves d11 space alone
  when the core is off; the PHY type comes from the chip ID, and the b43
  bring-up resets and clocks the core as after S3.
- Bus mastering is off then too (PCI command 0x0002): the radio hears frames
  (`rxstart` counts) but RX stays at 0 and TX stalls. `bwn_b43_bringup()` turns
  it on.
- A verbose boot logs the wrapper's state.

## BCM4360 power-up

(bwn_4360_powerup, bwn_pci_attach, bwn_resume_thread)

- EFI hands the BCM4360 over with the d11 core in reset, its clock request
  off, the PMU's HT backplane clock down and the BAR0 window pointing at the
  d11 core. A read of unclocked core space freezes the whole machine, so
  `bwn_pci_attach()` parks the window on ChipCommon before the first BAR0
  read.
- Enabling the core alone is not enough: with reset released and CLK set,
  a d11 read still freezes the machine until CLKCTLST asks for HT. The
  sequence is Linux's `bcma_core_set_clockmode(FAST)` (FORCEHT in ChipCommon
  CLKCTLST 0x1e0, wait for HAVEHT), then `b43_bcma_wireless_core_reset()` for
  the AC-PHY (DAC mode 0x100, then a PHY clock pulse). CLKCTLST is also
  mapped into the PCIe and 802.11 cores; the ChipCommon copy is used because
  it is readable when everything else is down.
- RF LDO: wl powers it down in its "driver down" state (`si_pmu_rfldo()`,
  PMU regcontrol 0 bit 1) and up only inside `wlc_bmac_up`, before the
  chanspec is set. With the LDO off every VCO calibration times out
  ("2069: vcocal never done"). The power-up clears the power-down bit and the
  LDO voltage trim (bits 24:20, value 0 on 4360b0, as `wlc_phy_init_acphy`
  sets it). PMU regcontrol is the ChipCommon indirect pair 0x658/0x65c.
- After a correct power-up PHY_VER reads 0x0000cb01 (AC-PHY rev 1).

## SPROM and OTP

(bwn_sprom_read1)

- Follows Linux `drivers/bcma/sprom.c`. ChipCommon rev >= 31 reports in
  SROM_CONTROL whether an external SPROM is present; otherwise the BCM43224
  has on-chip OTP with the SPROM image in the general-use region OTPL points
  at. Either way it is read as 16-bit words through ChipCommon. Image sizes
  tried: 220 words (rev 4/8), 230 (rev 10), 234 (rev 11), accepted on CRC8.
- BCM4331: the external PA control lines share pins with the SPROM, so they
  are switched off in ChipCommon chipcontrol while the SPROM is read
  (`bcma_sprom_get()`); `bwn_b43_attach()` turns them back on for TX.
- BCM4360 (ChipCommon rev 43): the flat SROM window at 0x800 reads
  0xffffffff, and OTP byte reads through OTPP never set the VALUE flag
  (Linux bcma finds neither). Reading the real image needs wl's SROM/OTP
  command sequences, which are not implemented. The driver synthesizes an
  image: MAC 02:4e:43:60:00:42 (locally administered), SPROM rev 11,
  boardrev 0x1102, boardflags 0, antavail 0x3.

## Interrupts and the lost-MSI watchdog

(bwn_intr_setup, bwn_intr, bwn_intr_watchdog)

- The interrupt is established at runtime, once the MAC has started
  (`bwn_b43_bringup`), not at attach. Before STARTED the handler leaves the
  chip alone, so a level-triggered INTx line (the tested BCM43224 gets INTx, the
  BCM4360 MSI) that the chip already asserts would storm until the heartbeat
  panics, with the CPU caught in `bwn_b43_intr`.
- Only DMA engines 0 (RX) and 1 (TX) run, and only their reasons are read and
  acked. `b43_chip_init()` unmasks all six, so `bwn_b43_dma_init()` masks 2-5
  and clears what they hold: a reason left there keeps the DMA summary bit of
  GEN_IRQ_REASON set, the same storm on INTx (one wasted interrupt with MSI).
- A re-init (`bwn_b43_resume`) drops the status under `b->lock`, so a handler
  past its status check never reads a core that init is resetting.
- Storm guard (`BWN_INTR_STORM`, 100 handler entries in one clock tick): the
  handler masks the chip's interrupts and records GEN_IRQ_REASON and the DMA
  reasons; the watchdog logs them ("interrupt storm: ...", first four times)
  and unmasks. A storm then costs up to `BWN_INTRWD_MS` of RX instead of the
  machine. It found the BCM43224's RX underflow (reason 0x8000, dma0 0x2000).
- It is MPSAFE (`PCI_INTR_MPSAFE`): the handler only touches the chip and
  the DMA rings under `b->lock`, and hands received frames and TX outcomes to
  the kernel-locked softint. The slow register reads therefore never hold the
  kernel lock that `if_start` and net80211 need.
- `bwn_intr()` ignores interrupts until b43 is attached and while suspended.
- A lost MSI stops RX, TX status and with them the link. Every
  `BWN_INTRWD_MS` (250 ms) a callout runs `bwn_b43_intr_watch()`, which runs
  the handler when an interrupt reason is pending with no interrupt to show
  for it (see core.md, "Interrupts"). The callout is stopped while suspended.

## Suspend and resume

(bwn_pci_suspend, bwn_resume_thread, bwn_pci_resume, bwn_reset_restart)

- A resume that fails falls back to the TX-stall recovery (`bwn_reset_restart`):
  a whole-chip reset through the ChipCommon watchdog and a restart, then a PCIe
  secondary bus reset and a restart. Seen once: after a lid close while the
  machine was carried, the PMU refused the HT clock on all three power-up tries
  (clkctl 0x00050042) and the radio stayed dead until reboot. Nothing on this
  path touches d11 space, which a failed power-up can leave unclocked.
- On Gen1 PCIe hosts (the BCM43224), the d11 core's interrupt reaches the
  host only through its bit in config 0x94 (`BCMA_PCI_IRQMASK`, bit 8 + core
  index). b43 sets it on every init through `bcma_host_pci_irq_ctl()`,
  which bwn implements; wl's `si_pci_setup()` does the same, and Gen2 hosts
  skip it.
  - The firmware leaves the bit set at boot, but S3 and chip resets clear
    it: 0x94 read 0x100 after a lid wake.
  - Before the fix, every interrupt after a wake was lost. The 250 ms
    lost-interrupt watchdog served everything: pings sat at a flat 249 ms,
    and `lost` counted up in `hw.bwn.intrstats`.

- Without pmf handlers the machine refuses to suspend ("Devices without
  power management support: bwn_pci0"); inert devices register empty ones.
- Suspend stops the lost-MSI watchdog with `callout_halt()` first: it reads
  the chip from a kernel-locked callout, and a read of the powered-down or not
  yet restored chip stalls with the kernel lock held until the heartbeat
  panics the resumed machine. Resume reschedules it once the chip is back.
- Suspend then takes the interface down the normal way (`bwn_if_stop`,
  net80211 to INIT), so wpa_supplicant and dhcpcd see the link drop. No
  splnet around it: net80211 sends frames and waits.
- From then on nothing may touch the chip. A wpa_supplicant scan after
  suspend (or `drvctl -S`) would make `bwn_newstate` program a powered-down
  radio whose registers read all ones, and a b43 polling loop would spin on
  that with the chip lock held, freezing every CPU. `bwn_b43_quiesce()` blocks
  the b43 side, and `bwn_newstate` and `bwn_if_init` refuse while
  `sc_suspended` is set.
- The PCI layer restores only the first 64 bytes of config space: the BAR0
  window comes back on ChipCommon and the MSI address/data words blank.
  Suspend saves the four MSI capability words; resume writes address and data
  first and the control word (MSI enable) last.
- Out of D3 the chip is as EFI hands it over (d11 in reset, HT clock down,
  RF LDO off), so resume runs `bwn_4360_powerup()` before b43 touches the
  chip.
- Straight out of S3 the PCIe link may still be training and the chip reads
  all ones; a single power-up attempt fails with ENXIO about once in two
  wakes. The resume thread first polls ChipCommon (up to 1 s in 10 ms steps;
  ChipCommon runs on the always-on ALP clock), then tries the power-up up to
  three times, 50 ms apart.
- The b43 re-init (the firmware upload sleeps) runs from the `bwnresume`
  kthread. Init leaves the radio on channel 1, so `sc_curchan` is cleared to
  force a retune on the next state change. The interface is brought back up
  only if it was running at suspend and is still `IFF_UP`.

## Channels

(bwn_attach_net80211)

- Both bands are offered to net80211 and the band follows the channel.
- Channel 12 is left out of both channel lists.
- N/HT chips: 2.4 GHz 1-11, 13, 14 and 5 GHz 36-165 including the DFS band
  52-144. `IEEE80211_CHAN_DFS` is set on 52-144, but this net80211 defines the
  flag and never reads it: there is no channel availability check and no
  radar detection.
- BCM4360: 2.4 GHz plus the 5 GHz channels its AC-PHY tuning covers, UNII-1
  (36-48) and UNII-3 (149-165), no DFS.
- The net80211 channel list is 20 MHz only. A 40/80 MHz network admits a
  20 MHz station on its primary channel; 40/80 MHz operation is negotiated
  and tuned by the driver (`hw.bwn.bw`, HT/VHT capability elements; see
  "HT, VHT and channel width").

## Scanning and state changes

(bwn_newstate, bwn_next_scan)

- `bwn_newstate` follows ath(4): tune to `ic_curchan` on every transition
  except INIT, call net80211's handler, then arm the scan dwell timer.
- The band comes from the channel's `IEEE80211_CHAN_5GHZ` flag, not the
  number. `ic_curchan` can be NULL; the driver then does not retune.
- Dwell: the scan is active and APs answer within a few ms, so
  `BWN_DWELL_MS` is 80 ms (a 22-channel sweep at ath(4)'s 200 ms takes
  4.4 s). DFS channels, offered on the N/HT chips only, get
  `BWN_DWELL_DFS_MS` = 150 ms, long enough to hear a beacon (102.4 ms apart).
- A retune can change the band, and the rate ladder holds band-specific
  rates, so every successful retune resets it; so does (re)association.
- Carrier in a WPA BSS means the port is open, i.e. the pairwise key is
  installed, not RUN (Linux reports it the same way). net80211 raises the link
  at RUN; dhcpcd would start then, and its first REQUEST, sent before the
  4-way handshake completes, is lost, costing 4 s. `bwn_newstate` holds the
  link down at RUN in a privacy BSS (`sc_link_wait`) and `bwn_key_set`
  raises it when the pairwise key is installed (`IEEE80211_FEXT_LINKKEY`).
- The MAC accepts group frames only from the programmed BSSID, so the BSSID
  is programmed in AUTH/ASSOC/RUN and cleared otherwise. At RUN the driver
  also applies short slot, the TXOP, the 40 MHz fallback (`bwn_bw_apply`) and
  stamps the TX block-ack hold-off.

### User scans

(bwn_if_ioctl)

- A user scan (`ieee80211_setupscan`) forces `ic_state` to INIT behind the
  state machine's back: the association is gone but nobody hears of it,
  wpa_supplicant stays COMPLETED and dhcpcd keeps the lease on a dead link.
  `bwn_if_ioctl` reports it the way a real RUN -> INIT would
  (`ieee80211_notify_node_leave`: DISASSOC and link down), so both recover.

## HT, VHT and channel width

(bwn_ht_capie, bwn_vht_capie, bwn_ht_assocreq, bwn_ht_assocresp,
bwn_bcn_htop, bwn_bw_center, bwn_bw_apply)

- Pre-rev-40 cores stay at 20 MHz (`sc_bw` 20, `hw.bwn.bw` refuses more):
  the 40/80 MHz tuning is the AC-PHY's. Advertising 40 MHz (and VHT with it)
  let a 5 GHz AP send the BCM43224 its unicast data at 40/80 MHz, which the
  N-PHY never decoded: associated, keys set, no traffic.
- VHT TX and TX aggregation need the rev 40+ (d11ac) TX header
  (`BWN_VHT_TX()` and the TX block-ack session require `sc_d11ac`).
- HT TX also works on the fw598 header (`bwn_generate_txhdr`), built as
  brcmsmac does for the same layout:
  - HT-SIG in the PLCP and PhyCtl frame type HT, with both cores.
  - PhyCtl1: BW20, CDD for MCS 0-7 or SDM for MCS 8-15, and the
    coding/modulation byte from brcmsmac's mcs_table.
  - The L-SIG length in `mimo_modelen`.
- Measured on the BCM43224 at 5 GHz, channel 149:
  - The ladder settles at MCS 6, or MCS 13 with `hw.bwn.txmcs=17`.
  - Frames are acked and 1400-byte pings see no loss.
  - Uploads reach only 13-15 Mbit/s, against 15-22 at OFDM 54, because
    every frame pays its own preamble and ack without aggregation.
  - Pinning MCS 7, 13 or 15 delivered almost nothing.
- So pre-rev-40 cores default to legacy TX (`sc_txmcs` -1);
  `hw.bwn.txmcs` 16/17 opts in.
- Before the fw598 HT header, an HT rate was refused (EINVAL), the EAPOL
  reply among them, and the 4-way handshake never completed.

- net80211 here has no HT/VHT support; the driver builds the elements
  itself. HT Capabilities is inserted into the (re)association request after
  the rates, before the vendor (WME) and RSN elements. 40 MHz is advertised on
  5 GHz only: wl clears it for a 20 MHz BSS, and the driver never tunes wide
  on 2.4 GHz.
- VHT Capabilities is sent only with `hw.bwn.bw=80` (a VHT AP may otherwise
  send VHT frames at 80 MHz): max MPDU 3895 (the RX slots are 4 KB), A-MPDU
  length exponent 3 (64 KB), SGI80 with the HT SGI flag, no
  LDPC/STBC/beamforming, MCS 0-9 on the HT stream count.
- The wide tune happens before authentication, as wl's join does, from the
  HT/VHT Operation elements of beacons and probe responses cached per BSSID.
  Retuning between association and the AP's first EAPOL frame loses the
  4-way handshake about one time in three. `bwn_bw_apply()` is the fallback
  at RUN when no beacon was seen.

## RX A-MPDU and block ack

(bwn_ba_action, bwn_rxba_input, bwn_rxba_timeout)

- This net80211 drops action frames, so ADDBA requests would go
  unanswered. The driver answers: accept when `hw.bwn.ampdu` is on, the
  station is associated as HT and the core is rev 40+ or an N-PHY one
  (`BWN_HOST_AMPDU()`), otherwise decline with status 37. The microcode sends
  the block acks. On the older cores it takes them from a template whose
  sender address the driver writes (template RAM 0x48, brcmsmac's
  `brcms_c_ampdu_macaddr_upd()`; b43 has no A-MPDU and never does). Without
  it the AP takes no block ack for ours: 77% of received frames carried
  Retry, MCS 0, TCP dead, which looked like microcode that sends none.
  Measured on the BCM43224 (5 GHz HT20, channel 48), download over ssh:
  27 Mbit/s declined, 42 accepted.
- Subframes of an A-MPDU arrive out of order whenever one is retried;
  net80211 would drop the late one as a duplicate (and CCMP as a replay),
  which TCP sees as loss. QoS data frames on a TID with a session go through
  a reorder window (`BWN_BA_WIN` 64). A frame held behind a hole for
  `BWN_BA_TIMEOUT_MS` (30 ms) means the hole is not coming (the AP gave up,
  or its BAR was lost): the window skips to it.
- A run of frames before the window longer than half the window means the AP
  restarted its sequence without a BAR/DELBA; the window follows it.

## TX A-MPDU

(bwn_txba_request, bwn_txba_frame, bwn_txba_stop, bwn_delba_send,
bwn_ampdu_drop, bwn_ba_action)

- Originator side, TID 0 (best effort) only. The first QoS data frame on the
  TID asks the AP for a session (ADDBA request); from the accepted response
  on, the TID's frames carry the driver's own contiguous sequence numbers and
  are aggregated by the MAC. net80211 shares `ni_txseqs[0]` with management
  frames, and any gap would stall the AP's reorder window.
- Stale sessions: a down/up never sends a DELBA, so the AP may still hold a
  session from the previous association. An AP that takes the new ADDBA as an
  update keeps its old reorder window and drops the new sequence numbers,
  EAPOL message 4 among them, as old (1 of 6 down/up cycles gets a link
  without the DELBA). The first request of each association
  (`sc_txba.fresh`) is therefore preceded by an initiator DELBA.
- Window sweep: the DELBA is not enough. The APs keep a station's reorder
  window across reassociations; the new session restarts near sequence 40
  (net80211's counters reset per association), and when that is behind the
  old window every MPDU is old: block-acked (TX status acked, bitmap set) and
  discarded. Pings stayed dead for 60 s after every down/up, on the close AP
  too; only a bulk upload eventually pushes the sequence past the old window.
  A BAR moves the recipient window only forward, so on every accepted ADDBA
  four BARs go out at start + 1024, + 2048, + 3072 and start: from any old
  window one of the first three is ahead of it, and each later one is 1024
  ahead of the last, so the window ends at the session's start.
- In a privacy BSS only protected frames aggregate or start the session; the
  4-way handshake's EAPOL frames (unprotected, TID 0 QoS data) never do, as
  in wl. Neither net80211's "authorized" flag nor the node's unicast key
  distinguishes that point.
- Hold-off after RUN (`BWN_TXBA_HOLDOFF_S`, 3 s): an ADDBA sent ~30 ms after
  RUN, while the AP is still installing keys and opening its own session,
  leaves about half of the reassociations with an AP that block-acks the
  aggregated frames and never forwards them.
- An ADDBA request the AP never answers is repeated after 2000 frames.
- Ending the session hands the TID's sequence numbers back to net80211 from
  where the session left them; the AP's reorder state is there.
- Give-up: after `BWN_TXBA_DEAD` (128) unacked aggregated MPDUs in a row, or
  `BWN_TXBA_DEAD0` (16) for a session that never had an ack, aggregation
  stays off for the rest of the association. An AP can accept the session and
  block-ack none of the aggregates (seen after the station lost power
  mid-session).
- Retransmits: an MPDU the block ack did not cover is requeued (up to
  `hw.bwn.aggretries`) with its header rebuilt one MCS lower per retry, same
  streams (`bwn_tx_retry_rate()`, wl's rate fallback). Copied at its first
  rate, the same MPDUs failed every retry on a far AP and ended as drops, each
  a TCP loss. Rate control hears the outcome under the first rate.
- N-PHY cores (`BWN_HOST_AMPDU()`: rev 17, 20, 22, 23) have no aggregation in
  the MAC. `bwn_tx_kick_host()` collects queued frames of one rate (up to 16
  MPDUs and 4 ms, two aggregates in flight) and `bwn_tx_agg_build()` marks
  them first, middle, last and puts the whole length in the first PLCP, as
  brcmsmac's `brcms_c_ampdu_finalize()`. The TX status comes in two packages
  with the block ack bitmap (`bwn_tx_status_host()`).
- Those cores need brcmsmac's TX FIFO sizes (`bwn_txfifo_fixup()`). The
  initvals leave the best effort FIFO at 14 blocks of 256 bytes, two frames:
  longer aggregates underran on the air (macstat txfunfl, SHM 0xee, counted up
  only with aggregation) and about one MPDU of each arrived; 1 Mbit/s up.
  With 192 blocks: no underruns, 8 MPDUs per aggregate.
- 5 retransmits, as brcmsmac. With 2, some MPDUs were given up; TCP then
  waited, up to its 1 s minimum timeout: 17 Mbit/s up against 24-30.
- When the TX status gives up an aggregated MPDU, `bwn_ampdu_drop()` sends a
  compressed Block Ack Request with start = seq + 1, so the AP releases the
  frames behind it instead of waiting out its timeout. It runs at IPL_NET from
  the TX status path, hence through the management queue.

## Hardware CCMP

(bwn_key_alloc, bwn_key_set, bwn_key_delete, bwn_rx_key_is_hw,
bwn_rx_replay, bwn_b43_rx)

- Core rev 40+ only (`sc_d11ac`). The pre-rev-40 (fw598) TX header has no key
  fields: with a hardware key, the BCM43224 sent frames with a CCMP header
  and no encryption, which the AP acked and discarded (no DHCP after a
  completed handshake). There `hw.bwn.hwcrypto` is 0 and refuses 1, and
  net80211 does CCMP in software.

- `hw.bwn.hwcrypto`: 1 = pairwise key in hardware, 2 = group keys too.
  net80211 asks for a slot per key (`cs_key_alloc`), then sets it; a key whose
  alloc returns 0 falls back to software, which is how group keys stay in
  software at 1. Slots: group key id k -> slot k, the pairwise key -> slot 4
  (bound to the AP in AMT entry 0). A software key clears its slot so the MAC
  leaves those frames alone. Mode 2 drops every group frame.
- Pairwise CCMP in the MAC cuts encapsulation from 43 us to 1.4 us per frame.
- Received hardware-decrypted frames keep their CCMP header and MIC;
  `ccmp_decap` checks the PN and strips both. A key in hardware has no
  software AES state, so a protected frame the MAC did not decrypt must not
  reach `ccmp_decap` (it would pass ciphertext up and advance the replay
  counter); such frames are dropped, as wl does.
- Replay check per TID (802.11-2016 12.5.3.4.4): net80211 keeps one counter
  per key. With two streams and RX reordering, a TID 6 frame overtaking TID 0
  frames held in the reorder window turns all of those into replays (858 in
  one 32 MB download, stalling the TCP stream). `bwn_rx_replay()` keeps a
  counter per TID (`sc_rxpn[17]`, index 16 = non-QoS) and leaves `wk_keyrsc`
  just below the frame's own PN, so `ccmp_decap`'s check passes too.

## WME

(bwn_wme_update, bwn_wme_apply)

- WME is enabled when `hw.bwn.wme` or `hw.bwn.ht` is set (an HT station is a
  QoS station).
- net80211 calls `ic_wme.wme_update` unconditionally whenever the AP's WME
  parameters arrive; with WME negotiated a NULL hook panics at the
  association response, so the driver installs an empty one. The microcode
  keeps its own EDCA defaults; the driver programs only the best-effort FIFO's
  TXOP for frame bursting (`hw.bwn.txop`, see core.md, "Slot time, channel
  width and frame bursting").

## Rate control

(bwn_rate_reset, bwn_rate_build, bwn_rate_feedback, bwn_data_rate,
bwn_sysctl_txrate, bwn_b43_tx_done, bwn_if_start)

- Rates are in b43's units of 500 kb/s; HT/VHT entries carry
  `BWN_RATE_HT`/`BWN_RATE_VHT` flags. The rate is a per-frame argument down
  to the TX header builder, and the SHM rate tables for all eight OFDM rates
  are written once at core init, so changing rate never reprograms the PHY.
- Management frames go at 1 Mbit/s CCK on 2.4 GHz and 6 Mbit/s OFDM on
  5 GHz. A CCK frame queued on 5 GHz never leaves the hardware.
- Fixed choice (no ladder, or `hw.bwn.txrate=-1`): the fastest rate in the
  BSS rate set up to 24 Mbit/s, CCK skipped on 5 GHz, else the management
  rate. It is the ladder's starting point and its fallback.
- The 802.11a OFDM rate table is written out in the glue (`bwn_rate_11a`)
  rather than taken from b43, whose constants are Linux-ABI types.

### Ladder

- Built from what the AP advertised, never above its ceiling. Three shapes:
  - VHT: associated as VHT on a 40/80 MHz tune with `hw.bwn.vhttx`; MCS 0 up
    to min(AP max, `hw.bwn.vhtmax`), plus with `hw.bwn.vhtnss=2` the
    two-stream MCSs faster than the top one-stream rung.
  - HT: MCS 0-7 the AP receives, plus two-stream MCS 12-15 with
    `hw.bwn.txmcs=17` (all faster than MCS 7).
  - Legacy: the 802.11a OFDM rates in the BSS set, by exact table
    membership. CCK ends at 11 Mbit/s (22 units) and OFDM starts at 6 (12), so
    a range test such as "above CCK" would lose the two lowest OFDM rates;
    exact membership also keeps out anything the legacy TX header cannot
    encode.
  A ladder of fewer than two entries is not adapted over.
- VHT frames are always A-MPDUs; a non-aggregated frame at a VHT rung goes out
  at the HT MCS of the same index (at most 7), two-stream VHT as MCS 8-15.
- HT40 rungs (`hw.bwn.htrungs`, default 0): on an 80 MHz channel with HT
  sent 40 MHz wide (`hw.bwn.tx40`), the bottom of the ladder can be HT40
  MCS 0-7, with VHT starting above HT40 MCS 7 (VHT80 MCS 4). At the same
  bitrate the 40 MHz frame has twice the power per subcarrier: on a weak link
  VHT80 works only at MCS 0-2 (~29-88 Mbit/s) while HT40 MCS 7 aggregates go
  through at 135 Mbit/s. Off by default: with HT and VHT aggregates in flight
  together the MAC wedges on such a link (no interrupts, RX dead, the ring
  full through a down/up); the VHT-only ladder does not.
- Start and floor: the ladder starts at the highest entry not faster than
  24 Mbit/s (`BWN_RATE_START`) and only climbs from there. The floor is
  6 Mbit/s (`BWN_RATE_FLOOR`), in the mandatory set.

### Feedback

- Judged by tries per frame, not by delivery. The MAC retries a frame up to
  seven times, so a rate that loses a third of its tries still delivers nearly
  every frame while being several times slower than the next rate down. An
  unacked frame counts as eight tries. Feedback for a rate other than the
  current entry (frames queued before a change) is ignored, which is why the
  rate travels back from the TX ring.
- Windows of `BWN_RATE_WINDOW` = 48 frames. Down one step when a window
  averages 1.5 tries/frame or worse (`BWN_RATE_DOWN_AVG` 24, in 1/16 units);
  up after `BWN_RATE_UP_OK` = 2 consecutive clean windows at 1.19 tries/frame
  or better (`BWN_RATE_UP_AVG` 19). In between: stay, no credit. Thresholds
  count frames, not time.
- An aggregated MPDU reports the transmissions it took (first try plus the
  host's retransmits) when it is finally acked or dropped. Reporting 1 made a
  rate that loses a quarter of its transmissions look clean, so the ladder
  climbed into it and stayed.
- Early step down: once a window's tries exceed what a whole window may hold
  (48 × 1.5 = 72; nine unacked frames), the decision is taken at once. Small
  frames (pings, TCP ACKs) climb a rung that long frames cannot use; the long
  frames then fail, TCP backs off, and a window that waits for 48 frames never
  fills: uploads stalled at the top rung while downloads ran.
- Hysteresis: a step down raises the penalty (max `BWN_RATE_PENALTY_MAX` =
  3), doubling the clean windows needed for the next step up; a step up lowers
  it again.
- Quiet period after a change: `BWN_RATE_QUIET_UP` = 32 frames after a step
  up, `BWN_RATE_QUIET_DOWN` = 16 after a step down. It is longer than the TX
  ring, so a change is never judged by frames already in the hardware. Its
  frames still count into the window, and failures enough for a step down end
  it at once: the period is counted in frames, and after a step up into a rate
  that kills TCP so few frames go out that it would never run out (the ladder
  sat at v4 with `quiet 12` while every upload died).
- Only unicast data completions feed rate control: group-addressed frames are
  never acknowledged, management frames go at the management rate.
- Crypto encapsulation moves the 802.11 header (IV insert), so a header
  pointer taken before it reads the wrong bytes for protected frames;
  `bwn_if_start()` re-derives it after encap.
- `tests/ratesim.py` simulates the ladder's thresholds against per-rate
  success probabilities.

### Legacy rates (11g): by air time

- The HT and VHT ladders go by the rules above. The legacy ladder (the
  BCM4331, which has no HT TX here) is `bwn_rate11g.h` instead: a rate costs
  its air time per try times its tries per frame.
- Why: on a busy 2.4 GHz channel every rate loses the same share to
  collisions. MacBookPro9,2, 50 dB over the noise: 1.4 tries per frame at 6,
  9, 12, 18 and 24 Mbit/s alike, 2.6 at 36, nothing arrives at 54. 1.4 is
  above `BWN_RATE_UP_AVG`, so the ladder sank to 6 Mbit/s and stayed, with
  four times the air time per frame; when interference came (`crsglitch`
  from ~7 to 30-50 a second) a 1 Mbit/s camera upload filled the channel and
  the download beside it stopped. With only short frames to send it can
  climb to rates where every long frame dies.
- No move on a guess: another rate is tried out with eight single long frames
  (500 bytes up), one in 16 to 64, and taken if it costs a tenth less air.
  Tried in turn: the next faster rate; 24 Mbit/s when below it; the next
  slower one from 1.5 tries per frame. At four tries it steps down at once.
- The first version assumed the slower rate to be clean, and let the gap
  between probes grow to 1024: after a burst of interference it stayed at
  6-9 Mbit/s for minutes on a link that carries 24.
- `ifconfig` shows the ladder's rate, but now and then 54: net80211 sets
  `ni_txrate` to the top rate whenever it takes in the AP's rates again.
- `tests/rate11g.c` runs it and the old ladder on made-up links.

### Reset and locking

- The ladder is reset on every retune, on (re)association, on interface stop,
  on HT knob changes and on `hw.bwn.txrate` writes. A reset keeps the entries
  but marks them stale (`sc_rate_valid`); the next data frame rebuilds from
  whichever node is current.
- `bwn_b43_tx_done()` runs from the softint with the kernel lock, so it never
  runs concurrently with `bwn_data_rate()` from `if_start`: the rate state is
  only touched from these two kernel-locked contexts. `hw.bwn.txrate` writes
  take splnet. The TX ring itself is under `b->lock`.
- `hw.bwn.txrate` accepts only 802.11a OFDM rates (others are refused, not
  clamped) and keeps its value across bands. -1 is the fixed choice.

## TX stall recovery

(bwn_heal, bwn_tx_watch, bwn_reset_thread, bwn_chip_reset, bwn_bus_reset, bwn_hw_restart, bwn_if_init, bwn_b43_tx_done, bwn_if_start)

- `IFF_OACTIVE` is cleared in one place, `bwn_b43_tx_done()`, on a TX
  completion. If the ring stalls with frames in it and no completion comes,
  OACTIVE stays set, `bwn_if_start()` returns at its guard on every call and
  nothing more is queued, while net80211 keeps cycling INIT -> SCAN -> AUTH.
  Symptoms: "tx queued" frozen in `hw.bwn.rxstats` while RX advances,
  TXINDEX/TXSTATUS frozen, XMITSTAT all zero.
- `bwn_if_init()` makes this recoverable by `ifconfig down up`:
  `bwn_dma_tx_init()` stops the TX engine, reprograms the ring base before
  re-enabling it and zeroes head/tail/used, then OACTIVE is cleared. Clearing
  OACTIVE without re-arming the engine latches it again on the next frame.
- Dead-ack restart: after some bring-ups (and about 1 in 6 reassociations at
  80 MHz) unicast frames fail all their tries although the AP answers;
  `ifconfig down up` cures it, and the cause is not known.
  `bwn_b43_tx_done()` counts unicast data frames failing in a row and after
  `BWN_HEAL_FAILS` (12) schedules `bwn_heal()` once (stop + init). An ack
  re-arms the one-shot. While a TX block-ack session is on the counter is not
  advanced: the ADDBA response proves the link acks, and a lost aggregate is
  many MPDUs failing at once.
- Format gate (`bwn_tx_kick()`): the microcode stops transmitting when VHT
  aggregates are in flight together with non-VHT frames (BARs, management,
  HT or legacy data). With VHT TX off there were no stalls in 6 reset+upload
  cycles against 5 in 6 with it on. The ring therefore hands the engine
  (TXINDEX) only a run of frames of one kind; a frame of the other kind waits
  until the posted ones have their status (`posted`, `hw_head`, `vht[]` in
  the TX ring). With the gate: no stalls in 6 cycles, VHT on.
- Microcode TX stall: under sustained load (more often with some APs) the
  microcode stops transmitting altogether (TX ring full, no TX statuses; a
  later MAC suspend times out). The format gate above removed the trigger
  seen so far; the watchdog stays as the backstop. Neither the heal path
  nor a down/up recovers it. `bwn_tx_watch()`, called from the interrupt
  watchdog every `BWN_INTRWD_MS`, acts on the BCM4360 only (the restart
  powers only that chip back up) when frames sit on the ring with no TX
  status for `BWN_TXWD_MS` (2 s), at most once per `BWN_TXWD_GAP_MS` (10 s):
  `bwn_reset_request()` starts `bwn_reset_thread()`, which stops the
  interface, quiesces the b43 side and resets the whole chip through the
  ChipCommon watchdog (`bwn_chip_reset()`, as Linux brcmfmac's
  `brcmf_pcie_reset_device()`: ASPM off across the reset, then the PCIe2
  core's config shadow written back on core revs up to 13; MSI words saved
  and restored around it). `bwn_hw_restart()` then runs the resume path:
  power-up, core reset, firmware upload, interface up; net80211 and
  wpa_supplicant reassociate (about 0.35 s plus the reassociation). If the
  restart fails, `bwn_bus_reset()` resets the device through the parent
  bridge's secondary bus reset (as Linux `pci_reset_secondary_bus()`), with
  the config header and MSI words restored, and the restart runs again.
- Older chips (seen on the BCM43224) are not reset: the watchdog logs "TX
  stalled" and "TX goes on after" with the microcode's counters
  (`hw.bwn.radio`). `hw.bwn.btcoex=0` turns Bluetooth coexistence off; whether
  it has a part in those stalls is not known.
- Pitfall: after a stall the microcode comes up with PHY_TXERR (0x800) set
  next to MAC_SUSPENDED in the interrupt reason. b43's microcode wait
  compared the reason for equality with MAC_SUSPENDED and reported "Microcode
  not responding"; `b43_upload_microcode()` tests the bit instead.
- Pitfall: the reset thread sleeps with the chip in reset (the 100 ms reset
  wait, firmware file reads, the microcode wait) and gives up the kernel lock
  while it does; net80211, wpa_supplicant's ioctls and timers run meanwhile.
  Any of them touching registers then (key install or delete, the channel
  width, the TXOP knob) froze or panicked the machine. Every such path checks
  `BWN_CHIP_OFF()` (`sc_suspended`, set for the whole reset) first. S3 resume
  never raced because userland is stopped.
- Ring full in `bwn_if_start()`: the loop stops with the frame still on the
  queue. Dequeuing first and then finding the ring full would drop it (~5% of
  a TCP upload's segments, each a congestion event for the sender).

## Interface stop

(bwn_if_stop)

- `IF_DEQUEUE` and `IFQ_DEQUEUE` are do/while(0) statement macros in this
  tree, so a queue cannot be tested in a while condition. `IF_POLL` peeks the
  head, which makes the management and send queues drainable one at a time.

## Link defaults

(bwn_pci_attach)

Defaults set at attach, and the measurements behind them. Sysctls marked (D)
exist only in a `BWN_DEBUG` kernel; the default applies either way.

| Setting | Default | Reason |
|---|---|---|
| `hw.bwn.wme`, `hw.bwn.ht`, `hw.bwn.ampdu` | 1, 2, 1 | RX A-MPDU raises download on channel 40/48 from 17.5 to 21.5 Mbit/s. Two RX streams raise VHT80 download from ~195 to 228-249 Mbit/s; this needs the per-TID replay counters (see "Hardware CCMP"). |
| `hw.bwn.txmcs` (D) | 16 | Adaptive HT ladder, MCS 0-7. |
| `hw.bwn.txop` (D) | 3008 us | Frame bursting up to 802.11's AC_VI TXOP limit. |
| `hw.bwn.ampdutx` | 0 (N-PHY: 1) | Off on the BCM4360: about once a second the loaded link stood still for up to 300 ms. TX A-MPDU on TID 0: upload on channel 36 MCS 7 from 29 to 44 Mbit/s (~16 MPDUs per aggregate). `sc_txba.fresh` starts true because the AP may remember a session. |
| `hw.bwn.bw` | 80 | VHT80 RX raises download on channel 36 from ~25 to ~100 Mbit/s. Against a 40 MHz AP, HT40 raises upload from 44 to 77-80 Mbit/s. |
| `hw.bwn.vhttx`, `hw.bwn.vhtmax` (D) | 1, 7 | VHT TX up to MCS 7: 89 Mbit/s up against 82.6 Mbit/s for HT40 inside the 80 MHz channel (both at TX index 76). On the BCM4360 board VHT MCS 8 and 9 lose every frame. |
| `hw.bwn.vhtnss` (D) | 2 | Two-stream VHT TX above one-stream MCS 7: 64 MB uploads from 160-165 to 218-239 Mbit/s, the ladder settling at two-stream MCS 7. |
| `hw.bwn.hwcrypto` | 1 | Pairwise CCMP in the MAC (43 us -> 1.4 us encap per frame). Group keys in software: mode 2 drops every group frame. |
| `hw.bwn.txrate` | 0 | Rate adaptation from attach; with no BSS yet only the counters are reset, and the first data frame builds the ladder. |

## Softc layout

(bwnvar.h)

- The `ieee80211com` and the interface are embedded in the softc, as in
  `athnvar.h`, so teardown is one free. `ieee80211com` (no underscore) is
  NetBSD's spelling.
- The interface is a `struct ethercom`, not a bare `ifnet`:
  `ieee80211_ifattach()` -> `ether_ifattach()` treats the ifnet as the head
  of an ethercom and writes the `ec_*` fields past it. With a bare ifnet those
  writes land on the following softc fields (ifconfig shows
  `ec_capabilities=0xffffffffffffffff`).
- `sc_curband5` is tracked separately from `sc_curchan` because 5 GHz is a
  different frequency plan and PHY path, and b43 picks between them from the
  band, not the channel number.
- net80211's own newstate hook is saved in `sc_newstate` so it can be
  chained and restored (as `if_iwi.c` does).
- `sc_rxpn[17]`: per-TID CCMP replay counters for the hardware pairwise key,
  index 16 = non-QoS.

## Build notes

### Include order

- `net/if_media.h` defines `ifm_change_cb_t` and `ifm_stat_cb_t`, the
  argument types of `ieee80211_media_init()` in `ieee80211_var.h`. Included
  after the net80211 headers, gcc parses that prototype with unknown types
  and discards it, the call is reported as an implicit declaration and
  `-Werror` rejects it. The driver follows the `if_iwi.c` include order.

### config(1) declarations

(files.bwn, install-tree.sh)

- PCI entries in `files.*` come in two shapes:

  ```
  device  wm: ether, ifnet, arp, mii      # device defined here, interfaces listed
  attach  wm at pci
  file    dev/pci/if_wm.c     wm

  attach  aac at pci with aac_pci         # only works because device aac
  file    dev/pci/aac_pci.c aac_pci       # is defined elsewhere
  ```

  `bwn_pci` is defined in `files.bwn`, so it needs the first shape:
  `device bwn_pci: ether, ifnet, bwn_b43`.
- `device bwn_pci` with no colon and no interface list is parsed (a
  duplicate declaration is even reported), but the device is never created:
  the source never reaches the kernel's SOURCES and no `if_bwn_pci.o` is
  compiled. The kernel still builds; only a check for the `bwn_pci` symbols
  catches it.
- No device line at all, only `attach bwn_pci at pci`, fails with
  "attaching undefined device `bwn_pci'".
- Declaring is not selecting: config(1) only compiles a `file` whose device
  is instantiated, so the kernel configuration also needs
  `bwn_pci* at pci? dev ? function ?`.
- The b43 port and compat shim form the `bwn_b43` attribute, with their own
  include path (`compat/`, `b43/`), the `CONFIG_B43_*` defines, `-fwrapv`
  and relaxed warnings. The warning flags go in `CPPFLAGS.bwn_b43`, not
  `COPTS`: the compile line is `COPTS CFLAGS CPPFLAGS`, and the kernel's
  `-Werror -Wshadow` in CFLAGS would override anything in COPTS.
- `options BWN_DEBUG` is declared with `defflag opt_bwn.h BWN_DEBUG`.
- `install-tree.sh` copies the comment-free lines of `files.bwn` into
  `files.pci` between `# BEGIN bwn` / `# END bwn` markers; the edit is
  idempotent.

### Module build

- Built into the kernel, config(1) generates the autoconf tables in the
  kernel's own `ioconf.c`; including them in `if_bwn_pci.c` too would
  redefine them. Only a module build (`_MODULE`) includes the tables
  generated from `if_bwn_pci.ioconf`. A loaded PCI driver module cannot be
  unloaded (`modunload` returns "Operation not supported").
