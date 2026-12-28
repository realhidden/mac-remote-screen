# bwn(4): the b43 core

Reference for the b43 port's core files: `b43/bwn_*.c`,
`b43/b43_main_glue.c` and `compat/`. Covers the backplane, firmware, buffer
manager, DMA, TX/RX, interrupts and hardware keys. Register offsets are byte
offsets unless stated. "wl" is Broadcom's hybrid wl driver 6.30.223.271, the
build the BCM4360's `ucode42`/`ac1initvals42` come from; corerev is the
802.11 (d11) core revision (42 on the BCM4360).

## BAR0 windows and core switching

(bwn_bcma_switch_core, bcma_read*/write*, bwn_b43_attach, bwn_b43_resume,
bwn_b43_irq_stats)

- BAR0 shows one core at a time. Window 1 (PCI config 0x80) maps the core's
  registers at BAR0+0; window 2 maps its agent (wrapper) registers at
  BAR0+0x1000.
- Window 2's config offset is 0xAC on a gen1 PCIe host core and 0x70 on a
  gen2 host core (core id 0x83c, the BCM4360). `bwn_b43_attach()` selects
  `BCMA_PCIE2_BAR0_WIN2` when the PCIe core is 0x83c. Writing 0xAC on a gen2
  host does nothing; it only appears to work while EFI's setting of 0x70
  still points at the d11 wrapper. After S3 resets 0x70, the IOST read in
  `bwn_dma_rx_init()` finds "no 64-bit DMA engine".
- Config writes are slow, so the mapped core is cached in
  `bus->mapped_core`. Anything else that moves the window must clear it.
  After resume the windows point at ChipCommon again, so `bwn_b43_resume()`
  clears the cache.
- Every accessor holds `bus->lock` across the window check, the switch and
  the access, because the MPSAFE interrupt may run on another CPU. Sequences
  of accesses are not atomic under it (see driver.md, "Locking rules").
- A userland mmap of BAR0 cannot read live chip state reliably: it reads
  whatever core the window maps at that instant, and 0xffffffff from an
  unclocked core. `hw.bwn.intrstats` reads through the driver's accessors
  instead. Its `mask_read` (hardware) and `mask` (the driver's last write) can
  differ.

## Firmware and SPROM

(bwn_b43_request_fw, bcma_sprom_extract_r8, bcma_sprom_extract_r11,
bwn_b43_attach)

- Firmware mapping (files under `/libdata/firmware/bwn/v4`):
  - N-PHY, core rev 16-19 or 23: `ucode16_mimo`, `n0initvals16`,
    `n0bsinitvals16`.
  - HT-PHY, core rev 29 (BCM4331): `ucode29_mimo`, `ht0initvals29`,
    `ht0bsinitvals29`.
  - AC-PHY, core rev 40-46: `ucodeNN` plus the initvals pair wl carries for
    that rev. The `acN` prefix does not track the rev: 40 = ac0, 41 = ac2,
    42 = ac1, 43 = ac3, 46 = ac6.
  - Core rev >= 11 needs no PCM.
- SPROM rev 11 (wl `srom_var_init` descriptors) has different MAC, FEM and
  per-core calibration locations than rev 8; `bcma_sprom_extract_r11()`
  handles it, and the rev 8 extractor never runs on it.
- BCM4331: Linux `bcma_pmu_workarounds()` enables the external PA lines in
  CHIPCTL; they share pins with the SPROM.

## Buffer manager (BMC) init

(bwn_bmc_init, called from b43_upload_microcode; bwn_b43_bmc_reinit,
bwn_b43_start)

- `bwn_bmc_init()` is wl's `wlc_bmac_bmc_init()` for corerev 42
  (`bmc_params_42`): no RX queues in the buffer manager, the old TX
  flow-control scheme, full_thresh 11, TX FIFO minbufs 32 each, 512-byte
  buffers, template FIFO 7 = 21 KB = 42 buffers.
- For corerev >= 40 the TX/RX FIFOs are managed by the BMC; wl runs this in
  `wlc_bmac_up`'s FIFO init instead of `wlc_corerev_fifofixup()`.
- Without BMC init the DMA engines fetch descriptors but no frame crosses a
  FIFO: both engines sit on descriptor 0 (TX frames queue and none is sent;
  ~50 RX descriptor-underflow interrupts/s).
- Register offsets (wl `d11.h`): machwcap 0x15c, XmtFIFOFullThreshold 0x520,
  PsmMSDUAccess 0x530, MSDUEntryBufCnt/StartIdx/EndIdx 0x532/0x534/0x536,
  BMCCTL 0x540, BMCConfig 0x542, BMCCmd 0x548, BMCMaxBuffers 0x54a,
  BMCMinBuffers 0x54c, BMCAllocCtl 0x54e, BMCDescrLen 0x550.
- Buffer count: `(machwcap >> 1) & 0xffc`, i.e. the TXFSZ field times four
  (1536 on the BCM4360).
- BMCCTL: wl calls `wlc_bmac_bmc_init(wlc_hw, 0, 1, 0, 1)`: INITREQ (bit 0)
  plus TX buffer size code 1 = 512 B at `BMCCTL_TXBUFSIZE_SHIFT` (2). INITREQ
  alone leaves the BMC on its default 256 B buffers while the count and
  template table assume 512 B.
- `hw.bwn.bmcloop=1` adds LOOPBACK (bit 1, wl's first `bmc_init` argument):
  TX frames are looped back into RX, which tests the whole RX delivery chain
  without RF. The sysctl re-runs the BMC init through `bwn_b43_bmc_reinit()`,
  because the bit only takes effect through the INITREQ handshake.
- wl's `wlc_coreinit()` continues after `wlc_bmac_bmc_init()` with writes
  b43 has no equivalent for, done at the end of `bwn_bmc_init()`:
  M_MBURST_SIZE (SHM 0x80) = 8 (frameburst cap), M_MAX_ANTCNT (0x5c) = 10,
  intrcvlazy (0x100) = `WLC_INTRCVLAZY_DEFAULT` = IRL_FC(1) (one RX
  interrupt per frame; b43 never programs it), TSF CFP_REP/CFP_START, clear
  MI_GP1, M_MACHW_VER (SHM 0x16) = core rev (the microcode's own rev gate),
  ifs_aifsn (0x69c) = EDCF_AIFSN_MIN. The rest of that tail (M_MACHW_CAP,
  SRL/LRL, SFBL/LFBL, INFRA opmode) `b43_wireless_core_init()` writes later
  in its own order.
- The BMC is up before the PSM starts (as in wl); `bwn_b43_start()` posts the
  RX ring before starting the core.

## wl up-path parity writes

(bwn_wl_uparity_bmac, bwn_wl_uparity_up; `hw.bwn.wlupmask`, default 0xf)

wl's `wlc_bmac_init`, `wlc_up` and `wlc_bmac_attach` for corerev 42 contain
exactly four register writes b43 lacks. The attach path has no MMIO beyond
the machwcap read (0x15c); the initvals applier is a plain offset/size/value
table walker; the only other IHR writes (0x133-0x135) are in the runtime RRM
CCA-measure path.

| Mask bit | Write | Notes |
|---|---|---|
| 0x1 | MMIO 0xa00 bit 0 cleared at the very end of `wlc_up` (corerev > 39) | wl's only access to this register. The pre-clear bit is saved and gates per-frame `wlc_toe_add_hdr`, so after wl's up the hardware TOE path is armed. Done in `bwn_wl_uparity_up()` as the last write of `bwn_b43_start()`, matching wl's order. |
| 0x2 | SHM 0x78c/0x78e/0x790 = the MAC address, three little-endian words (corerev > 39) | An engine-side copy of the local address (wl's source is `wlc_pub+8`). |
| 0x4 | MMIO 0x24 = 0x10000 | wl writes only bit 16, the last write of its 0x188/0x18c/0x128 block; b43's `chip_init` writes the legacy DMA0 mask 0x1FC00. Self-clearing on rev 42. |
| 0x8 | MMIO 0x688 &= 0xfff | wl clears the top nibble for corerev > 15. |

- `bwn_wl_uparity_bmac()` runs after `bwn_b43_wireless_core_init()` rather
  than in `bwn_bmc_init()`: `b43_chip_init()` writes its 0x24 mask after
  `bwn_bmc_init()`, and wl's value has to land on top.
- With all four on, the engine runs per-frame gain-class RFSEQ sequences and
  SHM word 0x867 (byte 0x10ce) increments three times per bring-up.
- Not needed for rev 42: EDCRS (rev < 40), the BCM4331 ePA control,
  corereset's IHR 0x49 (rev 33), and 0x6a8 (both drivers write it; bwn keeps
  b43's 0xE74 BCMA value).

## Host flags

(b43_wireless_core_init, the block gated by `hw.bwn.wlshm` for corerev >= 40)

- wl's `wlc_bmac_init()` writes that differ from the microcode defaults:
  SHM 0x80 comes up 6, wl writes 8; HOSTF2 (0x60) comes up with only bit 4,
  wl's init sets bit 0 and clears bit 1. Everything else wl's init writes
  (0x16 corerev, 0x44/0x46, 0x5c, the MACHW pair, PHYTYPE/PHYVER) b43 already
  matches.
- The block also sets HOSTF1 |= 0x8, HOSTF3 |= 0x100, HOSTF4 |= 0x881, which
  do not match wl (see "Known code issues"). wl's mhf index k maps to SHM
  {0x5e, 0x60, 0x62, 0x78, 0xd4}[k] (the same as b43's HOSTF1..HOSTF5), and
  wl's init/up union on this board is:
  - HOSTF1 |= 0x100 (EDCF; `_wme` default -1, set in `wlc_up`);
  - HOSTF2 |= 0x8 (conditional, `wlc_up`);
  - HOSTF3 |= 0x1 (plus bit 1 depending on antsel);
  - HOSTF5 |= 0x881 (0x800 from `bmac_init`, 0x1 for the BCM4360,
    0x80 conditional).
- Applying HOSTF1 0x118 and HOSTF5 0x881 at runtime has no measurable effect.
  The union applied at init time together with EDCF parameters is untested.
- These writes are made at init, before the first frame, because the
  microcode may snapshot SHM state and miss later writes.

## TX core masks

(b43_txcore_shm_write, bwn_b43_wireless_core_start, b43_wireless_core_init,
b43_security_init)

- wl's `wlc_stf_txcore_shmem_write()` table: five SHM words from byte 0x5d4
  (word 0x2ea for corerev >= 40), one per rate class (CCK, legacy OFDM,
  nsts 1..3), each the set of TX cores. bwn uses the SPROM txchain & 7,
  default 0x3 (two chains).
- The microcode's TX path stages TXE0_PHYCTL[13:6] (the TX core/antenna mask;
  0x00c4 during TXF) from this table through the ihr065 indirect window
  (ucode42 0xf6a-0xf6d, behind the 0x3b5 pre-commit call), re-reading it for
  every frame.
- The words power up 0, which tells the PHY to transmit on no core: rx2tx
  never runs, PDBG_TXA (phydebug bit 1) never rises, the PA stays off and no
  frame is acked. The symptom is frames queued and none acked. With 0x0003,
  TXE0_PHYCTL reads 0x00c4/0x00c5 (wl's TXF signature), TXA asserts, the PA
  keys and frames are acked.
- The microcode builds its own default table over 0x5d6..0x5de (0x10, 0x20,
  ...) during its init, so a write at chip-init time, before the first MAC
  enable, is lost (0x5d4 reads 0 afterwards). `bwn_b43_wireless_core_start()`
  therefore enables the MAC, suspends it (the suspend ack means the
  microcode's init is done), writes the table and re-enables. The init-time
  write in `b43_wireless_core_init()` is overwritten.
- Since the microcode re-reads the table per frame, writing SHM 0x5d4 at
  runtime (0 / 0x0003) turns TX off and on immediately.
- After the masks wl writes its BT-coex word 0x5de (default 0) on the
  BCM4360 and BCM4331.
- The old b43 key layout (0x5D4 index block, cleared through 0x43c) overlaps
  this table on corerev >= 40. wl writes 0x43c only below rev 40 (and uses it
  for something else from rev 43), so `b43_security_init()` calls
  `bwn_ac_keys_init()` instead of the b43 clear.

## DMA rings

(bwn_dma_rx_init, bwn_dma_tx_init, bwn_dma_index, bwn_dma_rx_post,
bwn_tx_post)

- One RX ring on engine 0, one TX ring on engine 1 (AC_BE, the ring b43 uses
  with QoS off). Descriptor memory is 8 KiB aligned (address-bit-12
  erratum).
- The older 13-bit engines (core rev < 40: BCM43224, BCM4331) keep b43's
  order and index: enable, ring base, then the RX index one past the end
  (every descriptor free). Given the rev 40+ order and the last-slot index,
  the BCM43224 never had a free RX descriptor: RX underflowed for good and,
  with nothing acking it, the interrupt stormed until the heartbeat
  panicked.
- RX index: one slot short of the consumer on every core. b43 writes the
  consumer slot to the 13-bit engines. After a full lap the engine stops with
  its descriptor on exactly that slot, so draining the ring and writing the
  same index again shows it no free descriptor: RX dead for good and an
  endless underflow interrupt storm (dma0 reason 0x2000, RX status IDLEWAIT
  with descriptor == index). Seen on the BCM43224 with RX A-MPDU, a lap a
  second at 40 Mbit/s; stepping the index back by one from userland revived
  it, as b43's `b43_dma_handle_rx_overflow()` does. Only until the first
  `bwn_dma_rx_post()` can a lap still be full; `bwn_dma_rx` drains it.
  `hw.bwn.intrstats` shows the RX status, index and consumer slot.
- RX interrupts: with A-MPDUs one per 8 frames or half a millisecond
  (intrcvlazy, 0x100: frames << 24 | clocks) instead of one per frame.
- The interrupt storm guard counts only handler entries that bring no frame.
  Counting all, 100 in a tick of 10 ms, it tripped on an A-MPDU download and
  masked the chip until the next watchdog pass: 52-77 Mbit/s with 250 ms
  gaps, against 93.
- Rev 40+: ring base before enable. wl's `_dma_rxinit()`/`_dma_txinit()` run
  `_dma_ddtable_init()` (addrlow/addrhigh) and only then set the enable bit.
  The rev 40+ engines prefetch descriptors as soon as they are enabled, so
  enabling first fetches from the reset-state base 0:
  - RX: descriptor protocol error as soon as the MAC starts (dma0 reason
    0x1000, engine STOPPED at cd 0x400).
  - TX: the ring never drains (no completions, the only interrupt a TBTT
    indication).
  - The BCM4331 hides the ordering because it does not prefetch until the
    index write.
- Index register value (`bwn_dma_index()`): the 13-bit DMA64 engines of the
  BCM4331 and older take the byte offset into the ring; the rev 40+ engines
  compare 16 bits of the descriptor address, so the ring base's low bits are
  added (wl/brcmsmac: ptrbase + offset). With a plain offset the engine's
  current descriptor (TX 0xe000, RX 0xa000) never matches the index (0x3f0,
  0): TX never sends and RX reports descriptor underflow.
- RX index: the initial index is the last slot (wl never points past
  nrxd - 1). The rev 40+ RX engines stop where the index equals their current
  descriptor, so `bwn_dma_rx_post()` writes the slot before `r->cur` (wl's
  `rxout`, one short of the consumer). Writing `r->cur` leaves the engine in
  IDLEWAIT with zero free descriptors. The 13-bit engines take the next slot
  to consume (as in b43).
- RX frame offset: wl `hwrxoff` = 40 for corerev >= 40 (`WL_HWRXOFF_AC`), 38
  before. b43's FW598 constant is the pre-AC 38.
- DMA parity is disabled on BCMA (as `b43_dma_init()` does); with parity on,
  the descriptor fetch fails with a PCI descriptor error.
- Control register values for the BCM4360 on PCI (wl `dma64_txinit()` +
  `wlc_bmac_dma_param_set()`):
  - TX (MR_2, PC_16, PT_8, BL_1024): outstanding reads `1 << 6`, burst length
    `6 << 18`, prefetch control `3 << 21`, prefetch threshold `3 << 24`. With
    these 0 the microcode reads a zero TX header.
  - RX (PC_16, PT_8, BL_128): `3 << 18 | 3 << 21 | 3 << 24`.
- `bwn_dma_*_init()` allocate only when not yet ready, so a re-init (resume,
  `bwn_if_init`) keeps the rings.

## TX header

(bwn_generate_txhdr for fw598, bwn_generate_txhdr_ac, bwn_ac_series_ctl,
bwn_tx_queue, bwn_txfid_seq_shift)

- corerev >= 40 uses wl's `d11actxh_t` (124 bytes), built like
  `wlc_d11ac_hdrs()`. With b43's fw598 header the rev 42 microcode returns
  every status with frame ID 0 and suppresses most as "bad channel"
  (suppress code 4), because it reads TxFrameID at offset 12 and Chanspec at
  6.
- Slot layout (rev >= 40): `[4-byte TSOInfo][124-byte d11actxh][802.11
  frame]`. The engine strips the prefix: the chip's copy in buffer RAM
  starts at MCH/chanspec. Without the prefix the microcode reads chanspec
  from Tstamp (0), giving BADCH suppression, and the frame ID from junk,
  giving 0.
- TSOInfo: byte 0 bit 0 clear selects the 4-byte prefix (wl
  `wlc_tso_hdr_length`). DMA buffers are not zeroed, so stale data could
  select a 16-byte header; the prefix is cleared for every frame. wl's
  `wlc_toe_add_hdr` stores 0x02 in byte 0 for corerev > 39 (`hw.bwn.toe`,
  default 2). Byte 2 bit 1 is the A-MPDU epoch.
- MacTxControlLow as wl builds it: base 0x200 only for QoS data
  (fc & 0xfc == 0x88) and beacon-class management (0x80); STMSDU 0x4000 on the
  first series; IACK 0x80 on ackable frames; 0x800 for every non-control
  frame; 0x8400 only on the QoS-data A-MPDU path. Management frames get
  0x4880 unicast, 0x4800 broadcast. 0x800 is left off control frames: the
  microcode's sequence number would land past the 20-byte BAR.
- HWSEQ (0x0001) on every frame gives txphyerr == txallfrm. wl sets it only
  on one conditional sub-path; bwn leaves it off and net80211 (or the TX
  block-ack session) assigns the sequence.
- Chanspec: the operating chanspec as in M_CURCHANNEL (center channel,
  bandwidth and sideband for 40/80 MHz), for every frame. PhyCtl1 bits 2:0
  are the frame's primary subband: sideband >> (frame bandwidth code - 1)
  (wl `txctl1_calc`).
- Series control word (RateInfo[0]+16, header byte 0x24), from wl's series
  loop: `nibble << 8 | flags | 0x20`.
  - nibble = `rate_info[rate] & 0xf` from wl's constant rate table (one byte per
    500 kb/s rate; bit 7 marks OFDM), the PLCP rate code's low nibble. For HT
    the CTS rate (24 Mbit/s OFDM) is used.
  - bit 0 = OFDM (the CCK set {2, 4, 0xb, 0x16} gives 0).
  - bit 4 = `rate_info[rate] >= 0` as a signed byte and rate != 1 Mbit/s:
    CCK except 1 Mbit/s.
  - bit 3 (CTS-to-self, OFDM) or bit 2 (RTS, CCK): wl sets one only when the
    frame needs protection (ERP protection on 2.4 GHz). CTS-to-self ahead of
    every OFDM frame costs ~60 us of air per frame. `hw.bwn.series` forces the
    protection bits.
  - 0x20 = last series.
  - In ucode42 the nibble feeds the TX-duration arithmetic (0x0626..0x062c)
    and the low bits the TX-parameter accumulator (0x0622..0x0624).
- TxFrameID: wl = `((seq << 5) & 0x7fe0) | (fifo & 7)` at header +0xc; bits
  3-4 and 15 are reserved and always 0. b43's `(slot << 3) | fifo` sets bit 3
  for any slot >= 1. The engine parses the frame ID while staging the frame.
  Encoder (`bwn_tx_queue()`, `bwn_tx_requeue()`) and decoder
  (`bwn_tx_status()`) both use `bwn_txfid_seq_shift()`, so `hw.bwn.frameid`
  may only be changed while TX is idle.
- Hardware CCMP: header byte 0x64 = BssIdEncAlg (algorithm 5 << 4), 0x65 =
  key index (slot). The host builds the CCMP header; the MAC appends the
  8-byte MIC, so the PLCP length includes it.
- A-MPDU (wl hardware-aggregation send, mode 3): MCL AMPDU (0x0040),
  PrimeMpduMax/FallbackMpduMax (0x66/0x67), AmpduDur (0x68: 0x1520 | MPDU
  density), BAWin - 1 (0x6a). `hw.bwn.aggmclclr` (default 0x0800) clears wl's
  ASEQ bit (microcode-assigned sequence) because the session's sequence is
  the host's. The TSO prefix's epoch bit flips whenever the aggregate's
  parameters (rate, chanspec) change, so the MAC does not mix them.
- VHT: wl sets MacTxControlHigh 0x4 for VHT, and its AQM send clears it on
  aggregated frames. With 0x4 set on aggregated frames the MAC sends every VHT
  MPDU as its own PPDU.
- 5 GHz bit (fw598 header): set from `b43_current_band()`. A `!phy->gmode`
  test does not work: gmode means "2.4 GHz-only part" on BCM4318-era chips,
  and dual-band N-PHYs report it true, so the bit would never be set.

## TX rates

(bwn_ht_txrate, bwn_tx_sgi, bwn_generate_txhdr_ac)

- Short GI is off by default (`hw.bwn.sgi`). The AP acks it, but VHT80 MCS 7
  uploads are no faster (median ~150 Mbit/s either way), and 3 runs in 9 fall
  to ~70 Mbit/s with SGI, none without.
- `hw.bwn.tx40` (default 1): HT frames go out 40 MHz wide on a 40/80 MHz
  channel (wl sends HT at 40 MHz to a 40-capable peer).

## TX power

(`hw.bwn.txloop`, bwn_txpwr_loop)

- wl's closed TX power loop is off. The PA detector reads zero, so with the
  loop on the microcode rails PwrIdx to 0 on every frame (SHM
  0x649/0x849/0xa49 all 0x0000), and rates of 36 Mbit/s and up stop reaching
  the AP on both bands (24 Mbit/s clean, 36/48 100% lost). With the loop off
  the fixed power index applies (see ac-phy.md, "Transmit
  power").

## TX status

(bwn_tx_status, bwn_tx_status_agg, bwn_tx_requeue)

- corerev >= 40 (wl `wlc_bmac_txstatus`): two packages of four words, both
  read from 0x170-0x17c. ACK is 0x8000 (or implied when more than one frame
  was consumed), suppression is bits 7:4, 0x0004 marks an intermediate
  status. Total tries: s5 bits 23:16 (the second package repeats s3's low
  byte for acked frames and carries the count alone for failed ones, where
  s3/s4 read 0; s3 bits 23:16 are a constant 1).
- wl's pre-40 poll of 0x170 for a third package would consume the next
  status on rev 42.
- A-MPDU status (wl `wlc_ampdu_dotxstatus`): s1 bits 14:8 = MPDUs consumed
  from the FIFO; the second package's s6/s7 are the block-ack bitmap (bit i
  = i-th MPDU); s2's low half is the first MPDU's sequence. Unacked MPDUs are
  copied to the ring head with the Retry bit and a new frame ID (same
  sequence and PN; CCMP masks Retry out of the AAD), up to `bwn_agg_retries`
  times (`hw.bwn.aggretries`, default 2), then dropped with a BAR
  (`bwn_ampdu_drop`).
- The status's rate is read from the slot the cookie names before the
  retirement walk. If the tail were ever ahead of the status, the walk would
  drain the ring without a match and lose rate control's only input.

## Interrupts

(bwn_b43_intr, bwn_b43_intr1, bwn_b43_intr_watch, bwn_b43_softint)

- The interrupt is MSI (edge triggered). A reason raised while the handler
  holds the mask at 0 does not always produce a new message when the mask is
  restored, and then none comes again (RX, TX status and the ring all stop,
  reason 0x20008000 pending under a full mask). The handler loops (up to 4
  passes) while anything unmasked is pending, and `bwn_b43_intr_watch()`
  (called from the driver's watchdog callout) runs the handler when an
  unmasked reason is pending with no interrupt since its last look
  (`irq_lost`).
- Only DMA engines 0 and 1 are read. Each register read is a PCIe round trip
  of several microseconds under DMA load; the other four engines would be 8
  of ~16 accesses per interrupt.
- Locking: the hardware interrupt is MPSAFE and holds `b->lock` (spin, at
  IPL_NET) throughout; it covers both rings, the A-MPDU state and the
  RX/TX-outcome hand-off. Received frames and TX outcomes go to net80211 from
  a SOFTINT_NET handler that runs with the kernel lock. b43's own mutexes and
  spinlocks (`compat/bwn_linux.h`) are no-ops.

## RX path

(bwn_rx_frame)

- One contiguous mbuf per frame, never a chain. net80211's beacon parser
  computes the frame end as `mtod(m) + m->m_len` (not `m_pkthdr.len`), so a
  chained mbuf truncates the frame. `m_copyback()` chains anything over MHLEN
  (256 on amd64), and every 5 GHz beacon is longer (e.g. 415 bytes): the IE
  loop would read past the end and drop the beacon with "ie too short".
  2.4 GHz beacons (~238 bytes) fit, so the symptom of a chained mbuf is "5 GHz
  scanning finds nothing", which looks like a radio problem.
- MCLGET provides 2048 bytes; the RX slot is 4096.
- `m_devget()` is not used: it sets and dereferences the receive interface,
  which only the NetBSD side has.
- RX metadata rides to the softint in `m_pkthdr.csum_data`: flags 31:24
  (`BWN_RXF_*`), channel 23:16, RSSI 15:0.

## Hardware keys and address match

(bwn_ac_key_set, bwn_ac_keys_init, b43_amt_write, b43_macfilter_set,
bwn_b43_set_bssid)

- corerev >= 40 (wl `wlc_key_hw_init*`): 54 key slots of 16 bytes at KTP
  (SHM word pointer 0x56); a SECKINDXALGO word per slot at SHM 0x5e0
  (`slot << 4 | algo`, CCMP = 5); a pairwise key's peer is bound in AMT
  entry slot - 4 with attributes 0x8004 (valid, match A2). Group keys use
  slot = key id with no AMT entry. wl's order: unbind the AMT entry,
  index/algo word, key bytes, bind last.
- AMT (wl `wlc_bmac_write_amt`): object selector 4, eight-byte entries (six
  MAC bytes + 16-bit attributes); b43's RCMTA offsets are already 32-bit word
  indices. A valid update keeps other users' attribute flags (as wl does);
  clearing an entry clears attributes and address.
- MAC filter on corerev >= 40 (wl `set_mac`/`set_bssid`): SELF = AMT 63
  (attributes 0x8008), BSSID = AMT 62 (0x8002 STA, 0x8006 AP). The legacy
  0x420/0x422 interface is not used.
- The hardware accepts group data frames only from the programmed BSSID:
  without `bwn_b43_set_bssid()` a station receives unicast but no broadcast
  (no ARP, no mDNS).

## Slot time, channel width and frame bursting

(b43_set_slot_time, bwn_b43_set_slot, bwn_b43_set_burst, bwn_b43_ifs_bw,
bwn_b43_set_channel_bw, b43_bcma_phy_reset)

- Slot time on corerev >= 40 follows wl's
  `wlc_bmac_update_slot_timing()`: IFS_SLOT (510 + slot) and M_DOT11_SLOT
  (SHM 0x10) together, on either band. b43 skips 5 GHz, which leaves the
  initvals' 2.4 GHz long slot (0x212); the 20 us backoff slots cost ~20% of
  upload throughput on channel 40 (15 vs 18-19 Mbit/s).
- `bwn_b43_set_slot()` follows wl's rule (`brcms_b_bsinit`): 5 GHz always
  short; 2.4 GHz short only when the BSS allows it.
- Frame bursting (wl frameburst): EDCF on (`B43_HF_EDCF`) and the FIFO's
  queue-info block at M_EDCF_QINFO 0x240 + fifo * 0x20 (txop, cwmin, cwmax,
  cwcur, aifs, bslots, reggap, status, as `wlc_edcf_acp_apply` writes it) gets
  a TXOP, so the microcode sends queued frames SIFS-spaced. AIFSN 2 = DCF's
  DIFS; bslots come from 0x65a (TSF random & cwcur). The initvals leave EDCF
  off and every FIFO at CWmin 31 / TXOP 0. Measured on channel 40 MCS 5:
  upload 19 -> 25 Mbit/s with a 3008 us TXOP. All TX uses FIFO 1 (AC_BE).
- `bwn_b43_ifs_bw()` (wl `wlc_bmac_ifsctl_edcrs_set`, AC-PHY) selects the
  20 MHz subbands the MAC's CRS/ED logic watches. 0x6c6 is the primary/all
  mask (0x0303 at 40 MHz, 0x0f0f at 80 MHz); 0x6c8's low nibble the secondary
  subbands. bwn does not write them at 20 MHz, so the values found before the
  first wide switch are saved and restored. PHY 0x42 bit 15 is wl's scrambler
  dynamic-bandwidth enable for wide channels.
- A 40/80 MHz switch moves the core's PHY clock, so like wl
  (`wlc_do_chanswitch`) it is done with the MAC suspended.
- The BCMA IOCTL PHY bandwidth is a field, not a flag (0x80 | 0x40 would be
  80 MHz). `b43_bcma_phy_reset()` resets it to 20 MHz; the AC chanspec code
  moves it for 40/80.

## Suspend and resume

(bwn_b43_quiesce, bwn_b43_resume)

- `bwn_b43_quiesce()` masks GEN_IRQ_MASK and drops the core status to
  INITIALIZED, so the interrupt path, the watchdog and TX stop touching
  registers.
- Any read of the chip in D3 hangs the machine, so every periodic chip
  reader is stopped before the chip powers down (see driver.md, "Suspend and
  resume").
- Linux runs `b43_wireless_core_exit()` between two inits; in bwn exit is a
  stub and the DMA rings are kept, so resume marks the core UNINIT, clears
  the cached BAR0 mapping and runs init and start again.

## Deviations from Linux b43


- `b43_upload_microcode()` waits for the MAC_SUSPENDED bit of the interrupt
  reason, not for the reason to equal it: after a TX stall reset PHY_TXERR is
  set as well.
- corerev >= 40 uses wl's 802.11ac TX header, BMC init, TX/RX DMA control
  values, ring-base-before-enable ordering and address-based DMA indices (see
  "TX header", "Buffer manager (BMC) init", "DMA rings").
- `B43_DEFAULT_LONG_RETRY_LIMIT` is 6 (wl `wlc_attach`); b43 uses 4.
- Slot time is programmed on 5 GHz too (see "Slot time, channel width and
  frame bursting").
- Hardware CCMP and AMT address match follow wl's corerev >= 40 layout (see
  "Hardware keys and address match").
- The TX core masks are written after the microcode's init (see "TX core
  masks"), and the wl init/up writes b43 lacks are added (see "wl up-path
  parity writes", "Host flags").
- `b43_wireless_core_exit()` is a stub; `b43_controller_restart()` only
  logs; `b43_imcfglo_timeouts_workaround()` is empty (SSB-only, 4311/4312).
- DMA engines and QoS are set up by `bwn_b43_dma_init()`; band tables are
  net80211's (only `b43_setup_bands()`' PHY flags are kept).
- The fw598 TX header's 5 GHz bit comes from the current band, not
  `phy->gmode`.
- `b43/b43_main_glue.c` is the bring-up subset of `main.c` in upstream order,
  maintained by hand; NetBSD and BCM4360 changes are marked `bwn:`.

## Known code issues

- Host flags (`b43_wireless_core_init()`, corerev >= 40, `hw.bwn.wlshm`):
  the block sets HOSTF1 |= 0x8, HOSTF3 |= 0x100 and HOSTF4 |= 0x881, which
  do not match wl's `wlc_bmac_mhf()` init/up union (HOSTF1 |= 0x100,
  HOSTF2 |= 0x8, HOSTF3 |= 0x1, HOSTF5 |= 0x881). See "Host flags".
