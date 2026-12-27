# bwn(4): the BCM4360 AC-PHY and its 2069 radio

What the hardware needs, in terms of registers, tables, values and timing. `b43/b43_phy_ac*.c` implements this document: it was written first, from a study of a working driver, and the code was then written from it. See "Origin and licensing" in the README.

| File | Sections |
|---|---|
| `b43_phy_ac.c` | 3, 4, 9-11, 13: the PHY operations, receiver on/off, initialization, the order of a channel change |
| `b43_phy_ac_tables.c` | 2: table access, the data file |
| `b43_phy_ac_radio.c` | 5-8: radio power, calibrations, synthesizer |
| `b43_phy_ac_seq.c` | 12, 18 (programs), 20: the RF sequencer |
| `b43_phy_ac_rxgain.c` | 14: receive gain and clip detectors |
| `b43_phy_ac_txpower.c` | 15, 17: transmit power and I/Q compensation |
| `b43_phy_ac_noise.c` | 16: noise floor and carrier sense |
| `b43_phy_ac_bw.c` | 18, 19: bandwidth-dependent settings, resampler |

## 1. Conventions

- `P[r]` is PHY register r, `R[r]` radio register r, `T[id][off]` an entry of PHY table `id`, `M[o]` a 16-bit register of the 802.11 core's own MMIO space. All numbers with `0x`, and all register numbers, are hexadecimal.
- `P[r] bits m = v` is a read-modify-write: the bits in mask m take the value v (already shifted into place), the others are preserved. "Set/clear bits m" likewise.
- The chip has three chains ("cores"), c = 0, 1, 2. Per-core PHY registers in 0x600-0xbff repeat every 0x200: `P[r+c]` means `P[r + c*0x200]`. Per-core radio registers are `R[r+c]` = `R[r | c<<9]`. "All cores" = the same operation on the three of them.
- Radio pages: 0x000/0x200/0x400 = core 0/1/2, 0x600 = write to all three cores at once, 0x800 = the synthesizer (PLL).
- `delay n` is n microseconds, busy-waiting. A delay is a minimum the hardware needs between what is before and what is after it.
- w = 0, 1, 2 for a 20, 40, 80 MHz channel. Lists written {a, b, c} per bandwidth are indexed by w.
- "5 GHz" always means: the channel being tuned is above 14. Do not derive it from anything else while tuning.
- Division and remainder on signed values are C's (truncate toward zero) unless said otherwise. dB values are signed bytes.
- Within a step, writes with no delay between them may come in any order, unless the text says "then" or describes a pulse, an enable or a trigger.

## 2. Tables

PHY tables are reached through three kinds of register: `P[00d]` = table id, `P[00e]` = entry offset, then data. The offset advances by itself after each entry, so a run of entries needs the id and offset only once.

| entry width | data access |
|---|---|
| 8 or 16 bit | one access to `P[00f]` |
| 32 bit | high half to `P[010]`, then low half to `P[00f]` (the low half commits) |
| 48 bit | three consecutive accesses to `P[011]`, low word first |

Reading works the same way (48 bit: three reads of `P[011]`). Select the data register (`B43_MMIO_PHY_CONTROL`) again for every entry; only within the three words of a 48-bit entry must it not be selected again. Writing many entries with a single selection has not been tried on hardware.

Tables used here: 1, 2, 3, 4, 5: modem tables. 7: the RF sequencer (programs and per-mode filter settings). 0a: antenna switch patterns. 0b: RX gain limits. 0c: calibration coefficients and baseband multipliers. 14: PA control words. 20: TX gain per power index. 40+20c: power-detector curve. 41+20c, 42+20c, 47+20c, 48+20c (decimal 65, 66, 71, 72, +32 per core): TX predistortion and IQ/LO look-up. 44+20c, 45+20c (decimal 68, 69, +32 per core): RX gain values and gain codes.

### 2.1 Data file

Large tables are not in the driver. They are in a file, `acphy2069.fw`, loaded like firmware and made by `tools/cut-wl-ac-firmware.py`. All fields are big-endian:

    header   u8 't', u8 version (1), u8 pad[2], u32 number of records
    record   char name[8] (NUL padded), u32 count, u32 width in bytes (1, 2 or 4),
             count elements of `width` bytes, then padding to a multiple of 4 bytes

| name | width | count | use |
|---|---|---|---|
| mcs | 2 | 128 | T[1] |
| txevm | 1 | 38 | T[2] |
| phtrack | 4 | 22 | T[5] |
| papdeps | 4 | 64 | T[47+20c] (71 decimal), same for every core |
| papdscl | 4 | 64 | T[48+20c] (72 decimal), same for every core |
| gain2g, gain5g | 2 | 384 | T[20] per band: 128 entries of 48 bits, low word first |
| chan3, chan4 | 2 | 4466 | channel tuning, 77 rows of 58 words (section 8); chan3 for radio revision 3, chan4 for 4 and 8 |
| pref3, pref4 | 2 | even | radio start-up values: (register, value) pairs, same split |

The loader rejects a file with a wrong magic, version, size or count, or without all of the tables, and ignores unknown names.

## 3. Driver interface

The PHY operations (`b43_phyops_ac`) are called in this order: `allocate` once; then for each (re)initialization `b43_ac_tables_load`, `prepare_structs`, `software_rfkill(false)`, `init`; then `switch_channel` any number of times; `software_rfkill(true)` to power down; finally `free`. Re-initialization also happens without the user's doing, after a transmitter stall and on resume, so `prepare_structs` keeps the tables and the user's TX power index.

- `software_rfkill(false)`: sections 5.1, 6 and 7. `software_rfkill(true)`: section 5.2.
- `init`: supports radio id 0x2069 with revision 3, 4 or 8. Section 9, then tunes channel 11 at 20 MHz as the *first tune* (section 10).
- `switch_channel`: section 10, then 17.

Only revision 4 has been used on hardware.

The knobs (see debugging.md): `bwn_ac_elna_gain` (section 14), `bwn_ac_txiq5g_a` and `bwn_b43_txiq5g()` (17), `bwn_b43_set_txidx()` (15.3), `bwn_b43_crs_apply()` (16.3, with both core offsets also set to the value), `bwn_b43_pwrdbg()` and `bwn_txpwr_loop` (15.4). They suspend the MAC themselves; the operations above run with it suspended.

A poll that times out is logged and the sequence goes on, unless the text says otherwise.

## 4. Shared primitives

**Stall freeze.** `P[19e]` bit 0x2 set holds the receiver's internal stall logic. Table accesses and the sequences marked (frozen) need it set. Save the bit, set it, restore it afterwards. The brackets nest.

**FIFO hold.** `P[19e]` bit 0x1 set holds the RX sample FIFO in reset.

**CCA reset.** `M[492]` = 6 (forces the gated clocks on); `P[001]` set bit 0x4000; delay 1; clear it; `M[492]` = 2; delay 2. `M[492]` is `B43_MMIO_PSM_PHY_HDR`.

**Receiver off.** `P[140]` bits 7 = 4; clear bit 0x10 in `P[2ed]`, `P[2f1]`, `P[2f5]`, `P[2f9]` (carrier sense enables); `P[339]` = 0 (energy detect); all cores: `P[6d4+c]` set bit 0x4000 (clip detector off). Then a CCA reset.

**Receiver on.** `P[140]` bits 7 = 7 on 2.4 GHz, 6 on 5 GHz (there is no CCK there); set the four carrier sense enables; `P[339]` = 1; all cores clear bit 0x4000 of `P[6d4+c]`.

**RF sequencer trigger(b).** (frozen) Save `P[400]` and `P[19e]`. Set FIFO hold; `P[400]` set bits 3; then set bit b in `P[402]`; then wait until bit b of `P[403]` reads 0, checking every 10 us for at most 20000 checks (no error message needed). Then restore `P[400]` and `P[19e]`.

## 5. Radio power

### 5.1 On

Read cmd = `P[408]` & 0xfc38 and tx = `P[728]` first. Then, in this order:

1. Everything off: `P[415]` = 0, `P[40e]` = 0, `P[40c]` = 0x2000, `P[408]` = cmd, `P[417]` = 0, `P[416]` = 0x000d, `P[728]` = tx & 0x7e7f, `P[720]` set bits 0x180.
2. Reset the radio's register interface: `P[408]` = cmd | 1; delay 1; `P[408]` = cmd.
3. Load the radio start-up values (pref3/pref4) in file order. Then force the synthesizer's software overrides on: `R[96b]` set bits 0xd804, `R[96c]` set bit 0x800.
4. Radio reset pulse with the radio powered: `R[40c]` clear bit 0x10; `P[408]` = cmd | 6; delay 100; `R[40c]` set bit 0x10.
5. Synthesizer and LO generator up: `P[417]` = 0x000d, `P[408]` = cmd | 2, `P[728]` = tx | 0x180; delay 100.
6. Release their resets: `P[417]` = 4, `P[728]` = tx & 0xfeff.

### 5.2 Off

Core 0's registers control the shared parts. ADC/DAC: `P[739]` = 0, `P[73a]` = 0, `P[725]` = 0x1fff. Receiver: `P[729]` = 0x40, `P[721]` = 0xffbf. Transmitter: `P[728]` = 0, `P[720]` = 0x3ff. Then the radio itself: `P[408]` clear bit 2, `P[417]` = 0, `P[416]` = 1.

## 6. Resistor calibration

The radio trims itself against an external resistor; the driver starts it and waits.

1. Clocks: `R[8ea]` set bits 0xc0; `R[8ed]` clear bits 0x1e00.
2. Connect the resistor: `R[548]` set bit 1; `R[549]`, `R[54a]`, `R[54b]`, `R[54c]` = 0.
3. Start: `R[40b]` clear bit 1; delay 1; set bit 1.
4. Wait for `R[40b]` bit 8: at most 100 times (delay 10, check).
5. The result is in `R[40b]` bits 0x1f0; half of that 5-bit number is worth logging. The hardware uses it on its own.
6. Off again: `R[548]` clear bit 1; `R[8ea]` clear bits 0xc0; `R[40b]` clear bit 1.

## 7. RC calibration

One engine measures RC time constants in three passes. The results are kept: F (filter trim, 8 bits) and D (DAC buffer trim, 5 bits), both 0 until measured.

Before: `R[8ea]` set bit 0x80; `R[8ed]` bits 0x600 = 0x400.

| pass | `R[410]` bits 0x1018 | `R[411]` bits 0xff00 | `R[412]` |
|---|---|---|---|
| 1 filters | 0x1000 | 0x1c00 | 0x14a |
| 2 ADC | 0x0010 | 0x7000 | 0x101 |
| 3 DAC buffer | 0x0008 | 0x4000 | 0x11a |

Each pass: program the row. In pass 3 only, all cores: `R[11d+c]` clear bit 4, `R[171+c]` set bit 0x2000. Then power-cycle the engine: `R[410]` clear bit 1; delay 1; set bit 1; delay 35. Start: `R[411]` set bit 1. Wait for `R[413]` bit 0x10: at most 100 times (delay 100, check). `R[411]` clear bit 1. Use the result, then power off: `R[410]` clear bit 1.

Results, only if the pass finished (after a timeout nothing is stored or written; the values would be garbage):

- 1: F = low 8 bits of (193 * (`R[415]` - `R[414]`)) >> 8.
- 2: a = `R[416]` & 0x1f; all cores: `R[126+c]` bits 0x1f = a, `R[043+c]` bits 0x1f = a.
- 3: D = (`R[416]` >> 5) & 0x1f; all cores: `R[171+c]` clear bit 0x2000.

After: `R[8ea]` clear bit 0x80.

## 8. Synthesizer and tuning

### 8.1 Tuning row

A row of chan3/chan4 is 58 words: channel number, center frequency in MHz, 50 radio register values, 6 PHY register values. The 50 values go, in this order, to

    8e0 8e1 8dd 8dc 8e6 8e7 8c4 8c5 8e5 8eb 8d6 113 8db 8da 8d7 885 886 887 8d9 8d8
    8c9 8ca 8cc 8c7 8c8 892 894 895 896 897 899 89a 89b 89c 112 629 65b 65e 668 11a
    11b 719 630 65c 662 66d 893 145 146 723

and the last six to `P[371]`-`P[376]` (written later, section 10). Rows are looked up by *center* channel.

### 8.2 Tune the radio

1. On the first tune and whenever the band or the bandwidth changed, reset the LO generator: `P[728]` set bit 0x100; delay 1; clear it.
2. Write the row's 50 registers.
3. Corrections on top of the row:
   - radio revision 3: `R[323]` and `R[523]` = 0x3e9 (different ADC clock settings per core avoid spurs), `R[892]` bits 0xff00 = 0xa000.
   - channel 4 on 2.4 GHz (a 500 kHz spur): `R[8d6]` = 0xce4, `R[8ec]` bits 0x70 = 0x50.
   - always: `R[645]` bits 0x7000 = 0x7000.
   - 5 GHz (narrower loop filter): `R[8c9]` = 2, `R[8ca]` = 2, `R[8cc]` = 0xff02, `R[8c7]` = `R[8c8]` = 0xffff.
   - radio revision 4 and 8: `R[723]` = 0x83e0.
   - all cores: `R[11c+c]` set bit 0x1000 (DAC clock polarity).
4. Start the VCO calibration: `R[8e5]` clear bit 0x4000; `R[8d0]` clear bit 1; `R[8e8]` clear bit 0x40; `R[8dc]` clear bit 0x2000; delay 10; `R[8d0]` set bit 1; `R[8e8]` set bit 0x40; delay 1; then `R[8dc]` set bit 0x2000.

It runs on its own; section 10 says where to wait for it. **Wait:** at most 100 times (delay 10, check `R[90b]` bit 0x100).

### 8.3 ADC calibration

Needed after a bandwidth change.

1. `R[8ea]` set bit 0x80. All cores: save `P[739+c]`, `P[73a+c]`, `P[725+c]`; `P[739+c]` set bit 0x80; `P[725+c]` set bit 4; `R[121+c]` clear bit 0x1000. Then delay 100.
2. Core by core: `R[121+c]` set bit 0x1000; a = `R[122+c]`; `R[122+c]` = a | 0xf; wait until bits 1 and 2 of `R[144+c]` are both set, at most 100 times (delay 10, check); `R[122+c]` = a & 0xfff0; restore the three PHY registers.
3. `R[8ea]` clear bit 0x80.
4. Radio revision 3 only: its codes come out inverted. `R[8ea]` set bit 0x80; all cores: `R[15f+c]` set bits 0x30, then for n = 1..14 `R[(127+n)+c]` = bitwise NOT of `R[(135+n)+c]` (n added to the hexadecimal base); `R[8ea]` clear bit 0x80.

## 9. PHY power-on state

1. `P[410]` = 0x77.
2. All cores: `P[73e+c]`, `P[722+c]`, `P[723+c]`, `P[724+c]`, `P[726+c]`, `P[727+c]`, `P[750+c]` = 0 (no manual overrides); `P[728+c]` = 0x80, `P[720+c]` = 0x180; `P[729+c]` = 0, `P[721+c]` = 0x5000.
3. ADC overload detector held in reset: v = `P[73a]` | 0x100 (core 0's value) goes to `P[73a+c]` of all cores; `P[725+c]` = 0x400 on all cores.
4. Modem tables, from offset 0: T[1] = mcs; T[2] = txevm (8 bit); T[4] = 256 zeros (8 bit); T[3] = 256 zeros (32 bit); T[5] = phtrack; all cores: T[41+20c] = 128 zeros (32 bit), T[42+20c] = 128 zeros (16 bit), T[47+20c] = papdeps, T[48+20c] = papdscl.
5. All cores: `P[645+c]` = 0x25c (idle power-detector reading).

## 10. Tuning a channel: the order of things

Input: the primary 20 MHz channel. If `phy.chanspec` describes that channel (same band bits, `b43_chspec_primary()` equal), its bandwidth, center and sideband are used; otherwise it is a 20 MHz channel and the chanspec becomes channel | `B43_CHSPEC_BW_20` | (5 GHz: `B43_CHSPEC_5G`). The low byte of a chanspec is the center channel.

Check before touching anything: the center must have a tuning row, and an 80 MHz center must be one of 42, 58, 106, 122, 138, 155. Otherwise -EINVAL, with all state unchanged. Then store the channel and chanspec in `dev->phy` (TX headers use them) and remember band and bandwidth. *Bandwidth changed* is also true on the first tune. *Band changed* compares with the previous band, which is 2.4 GHz at first.

1. Save `P[19e]` bits 3; set the stall freeze and the FIFO hold; delay 2.
2. The core's PHY clock: bits `B43_BCMA_IOCTL_PHY_BW` of the agent register `BCMA_IOCTL` (`bcma_aread32`/`bcma_awrite32` on `dev->dev->bdev`) = the 20/40/80 MHz value. Only if it differs: write it and delay 2.
3. `P[003]` bit 0x100 = 1 on 5 GHz, 0 on 2.4 GHz.
4. Receiver off (section 4).
5. Tune the radio (8.2).
6. Restore the two saved bits of `P[19e]`.
7. First tune only: sections 11, 12, 13.
8. T[20] = gain2g or gain5g.
9. Bandwidth-dependent programming (18), `P[371]`-`P[376]` from the tuning row, resampler (19).
10. Position of the primary channel, s = `B43_CHSPEC_SB()`: `P[30f]` bits 0xc000 = (s & 3) << 14 at 40/80 MHz, 0 at 20 MHz. At 40 MHz also `P[164]` bit 0x10 = 1 if s is not 0, else 0.
11. Interference detection. On 5 GHz, and on 2.4 GHz only when the band changed (the reset values are right otherwise): `P[31c]`-`P[31f]` = 5 GHz: 0x100 at 80 MHz, else 0xbf; 2.4 GHz: 0xff. `P[2e4]` bits 0x3f00 = 0x800 on 5 GHz, 0xf00 on 2.4 GHz. `P[1ec]` = 0x9c40 on 5 GHz, 2 on 2.4 GHz.
12. RX gain (14).
13. If the bandwidth changed: CCA reset; delay 1; ADC calibration (8.3).
14. TX power (15).
15. Wait for the VCO calibration (8.2).
16. CCA reset.
17. Noise and carrier sense (16).
18. Chains (20).
19. Receiver on (section 4).

## 11. PHY settings after reset

`P[19e]`: set bits 0x1c0 (undo the radio's I/Q swap) and 0x200, bits 0x3c = 0x10. `P[3c4]` = 0x668. `P[1f2]` = 200 decimal. `P[026]` = 146 decimal and `P[025]` = 48 decimal (TX frame delays). `P[40f]` clear bit 0x200. Clear bit 0x20 in `P[2f1]`, `P[2ed]`, `P[2f9]`, `P[2f5]`. Low byte of `P[2ef]`, `P[2eb]`, `P[2f7]`, `P[2f3]` = 85 decimal (correlation peak thresholds). `P[400]` = 0. `P[1ca]` clear bit 0x1000. `P[072]` set bit 4. `P[1b0]` clear bit 0x20. `P[1b1]` set bit 0x1000. `P[1b6]` clear bit 0x8000. All cores `P[690+c]` set bits 0x600. `P[1e6]` = 48 decimal. `P[358]` = 0xc07f, `P[359]` = `P[35a]` = 0x64. Then a CCA reset.

## 12. Sequencer table: trims and basic programs

### 12.1 Layout of T[7]

The RF sequencer runs programs of 16 steps. A program at offset b has its commands at b.. and the duration of each step at b + 0x70.. . Command 0x1f ends a program. Other parts of the table hold filter settings per mode, as 32-bit values split over two 16-bit entries (low half, high half), and gain words.

### 12.2 Trims from the RC calibration

(frozen) F and D are from section 7.

- **TX filter**, for every core and mode m = 0..8: low half at {142, 152, 162}[c] + m, high half at {362, 372, 382}[c] + m. Keep bits 0-8, bits 9-16 = F, bits 17-24 = F, higher bits 0.
- **DAC buffer**, every core: entries at {3f0, 060, 0d0}[c] + {b, b, c, c, e, e, f, f, a}[m], m = 0..8, each holding a 5-bit field at bit {0, 6, 0, 6, 0, 6, 0, 6, 0}[m]. Field = D; bits 12-15 of the entry = 0.
- **RX filter**, every core and bandwidth: 20 MHz low {140, 150, 160}[c], high {360, 370, 380}[c]; 40 MHz one higher each; 80 MHz low {441, 443, 445}[c], high {440, 442, 444}[c]. Bits 6-13 = F * k >> 8 with k = 221, 215, 215 decimal for 20, 40, 80 MHz (slightly tighter filters than measured); bits 17-24 = F; the rest is kept.

### 12.3 Programs

- Reset to receive, offset 20: commands 04 03 06 05 02 01 08 2a 2b 0f 1f..., durations 0c 02 02 04 04 06 01 04 01 02 01... (fill: command 1f, duration 1).
- High-pass corners during a gain update: T[7][121], [122], [131], [132] = 0xaaa; [124], [125], [137], [138] = 0x222.

## 13. Antenna switch

Only if the PHY revision is 1 and the SROM (`dev->dev->bus_sprom`) has revision 11, femctrl 2 and (boardflags3 & 0x107) == 1. Otherwise leave everything alone.

(frozen) T[0a] (8 bit) holds three groups of 32 switch patterns, at 0, 0x20, 0x40. The first and third: all 0 except [2] = [6] = [18] = [22] = 4, [9] = 1, [25] = 2 (decimal indices). The second:

    00 00 30 20 00 00 30 20 00 80 00 00 00 00 00 00
    40 40 46 42 40 40 46 42 40 41 40 40 40 40 40 40

Then hand the switch pins to the PHY: `P[40a]` set bit 0x100; `P[414]` = 0x555; ChipCommon `BCMA_CC_CHIPCTL` set bit 8; `P[418]` bits 0x3c = 0x10; `P[40a]` set bit 0x200; ChipCommon `BCMA_CC_GPIOOUT` clear bits 0xa0; `BCMA_CC_GPIOOUTEN` set bits 0xa0; `bcma_chipco_gpio_control(cc, 0xa0, 0)`; and if boardflags bit 1 (Bluetooth shares the antenna) is set, `BCMA_CC_CHIPCTL` set bit 0x01000000. cc is `&dev->dev->bdev->bus->drv_cc`.

## 14. Receive gain

Stages in signal order, with the number of settings and the offset of the stage in the gain table T[44+20c] (dB) and the code table T[45+20c] (both 8 bit):

| stage | settings | offset (decimal) |
|---|---|---|
| 0 external LNA | 2 | 0 |
| 1 LNA 1 | 6 | 8 |
| 2 LNA 2 | 7 | 16 |
| 3 mixer | 10 | 32 |
| 4 filter 1 | 8 | 96 |
| 5 filter 2 | 8 | 112 |

### 14.1 Board data

Applies per core when the SROM revision is 11: raw = `rxcal2g[c]` on 2.4 GHz; on 5 GHz `rxcal5gl[c]`, but from primary channel 100 up `rxcal5gh[c]` unless that is 0 or 0xff. Unusable if raw is 0xff or the core is not in `rxchain`. The board has an external LNA if boardflags bit 0x1000 (2.4 GHz) or 0x10000000 (5 GHz) is set.

- eLNA gain e = 2 * (raw & 7) + 6 dB if usable and the LNA exists, else 0. Without an SROM of revision 11: `bwn_ac_elna_gain` if positive, else 0.
- Antenna switch loss t = 2 * ((raw >> 3) & 15) + 8 dB if usable, else 0 (also without SROM data).

### 14.2 Gain tables

(frozen, and with `P[16c]` bit 0x40 set meanwhile: gain clock on. Restore it.)

- LNA 1 gains, dB: 2.4 GHz -10 -1 6 12 18 25; 5 GHz -7 -2 4 10 16 23. Code = index. Setting 0 is not usable: it repeats setting 1, gain and code.
- LNA 2 gains: 2.4 GHz -12 -8 -4 -1 2 5 9; 5 GHz -11 -8 -5 -2 2 5 9. Code = index. Setting 0 repeats 1. If core 0's e > 0, setting 6 repeats 5.
- Mixer: all ten settings equal. 2.4 GHz: 3 dB, code 2. 5 GHz: 7 dB, code 2 with an external LNA (the boardflags bit), else 16 dB, code 5.
- External LNA: both settings = e, code 0. Only the gain table is written.
- Filters 1 and 2: the hardware's tables are right. Read gains and codes back once and keep them for 14.3.
- T[0b] (8 bit), offsets 8-14 and 16-22 (decimal): 0 0 0 3 3 3 3.
- All cores: `P[73b+c]` = 0x18 on 2.4 GHz, 0x2c on 5 GHz; `P[726+c]` = 0xc.
- All cores: `P[6f9+c]` bits 0x7f7f = (t + 2) << 8 | 2.

### 14.3 Choosing settings for a target gain

Distribute a target (dB) over the stages from the antenna inwards, always giving a stage the most it can take:

- remaining = target, applied = 0. For each stage i = 0..5: the stage may use at most remaining minus the sum of setting 0's gain of all later stages, and applied plus its gain must not exceed the cap for that stage: 43 43 43 52 52 100 on 2.4 GHz, 47 47 47 52 52 100 on 5 GHz.
- Take the highest setting that fits. If none fits, the highest setting whose code equals setting 0's code. (Such settings are always acceptable, also when searching from the top.) Subtract its gain from remaining, add it to applied.
- Before stage 4, if remaining % 3 == 2, add 1 to remaining; then limit it to 30.

The result is the code of the chosen setting per stage, and the achieved gain (applied).

### 14.4 Gain words

Per core (all of 14.4 and 14.5 frozen), for five targets:

| target dB | use | registers A, B |
|---|---|---|
| 69 | initial gain | `P[6dc+c]`, `P[6dd+c]` |
| 48 | high clip gain | `P[6de+c]`, `P[6df+c]` |
| 35 | medium | `P[6e0+c]`, `P[6e1+c]` |
| 20 | low | `P[6e2+c]`, `P[6e3+c]` |
| 27 | second clip | `P[6e4+c]`, `P[6e5+c]` |

A = mixer << 7 | LNA2 << 4 | LNA1 << 1. B = filter2 << 8 | filter1 << 4 | 4. The initial gain also goes to the sequencer: T[7][f9 + c] = filter2 << 13 | filter1 << 10 | mixer << 6 | LNA2 << 3 | LNA1.

### 14.5 Clip detectors

Let Gh, Gm, Gl be the achieved high, medium and low gains and z = {25, 22, 19} per bandwidth. The detector should trip halfway between where the lower gain becomes usable and where the higher one overloads (dBm at the antenna):

    overload(G) = min(-16 - e, 23 - G)        usable(G) = -(G + z)
    narrow = between(usable(Gm), overload(Gh))     wide = between(usable(Gl), overload(Gm))

At 20 MHz between(u, o) = (u + o) >> 1, an arithmetic shift. At 40 and 80 MHz between(u, o) = -((39 * -o + 26 * -u) >> 6).

**Narrow-band detector.** Level at its input, in 0.1 dB: 10 * (narrow + the initial gain's stages 0 to 4). Eight settings, thresholds -40 + {0, 35, 60, 80, 95, 120, 140, 156}. Take the nearest, the higher one on a tie. Setting -> range {0, 0, 1, 1, 1, 1, 2, 2}, reference {1, 0, 1, 2, 0, 3, 1, 0}. `P[6ee+c]` bits 3 = range. The reference goes to `R[045+c]`: range 0 bit 0x80, range 1 bits 0x300, range 2 bit 0x40; only the field of the chosen range is written.

**Wide-band detector.** It sits after LNA 1. Level in 0.1 dB: 10 * (wide + e - (gain of LNA 1 setting 5 - gain of LNA 1 at the initial gain)). Twelve settings in three ranges:

    d  = 0 19 35 49 60 70 80 88 95 102 109 115
    h  = 0 19 35 49 60 70 80 92 105 120 130 140  (2.4 GHz)
         0 19 35 49 60 70 80 96 113 130 155 180  (5 GHz)
    range 0: -340 + d      range 1: -280 + d      range 2: -220 + h

Range 2 if the level is above range 1's last threshold, range 0 if it is below range 1's first, else range 1. Within the range the nearest setting n, the higher one on a tie; below or above all thresholds the first or last. `P[6ee+c]` bits 0xc = range << 2. Bits 0xf0 of `R[02c+c]` (2.4 GHz) or `R[033+c]` (5 GHz) = (n + 4) << 4.

## 15. Transmit power

### 15.1 Set-up

- `P[19e]` bits 3 = 2. This is not a bracket: from here on the stall freeze stays set.
- `P[072]` bit 1 set; bits 0xc000 = (tssipos & 2 | 1) << 14, tssipos = `bus_sprom->fem.ghz2.tssipos`.
- `P[070]`: clear bit 0x8000, set bits 0x500.
- `P[071]`: bits 0x7ff = 0x496.
- All cores: `P[644+c]` bits 0x7f = 0x14; `P[646+c]` bits 0xff = the larger of 4 and `core_pwr_info[c].maxpwr_2g` read as a signed byte.

### 15.2 Power-detector curve

T[40+20c], 128 entries (16 bit) per core, from the SROM's three signed 16-bit coefficients a = `pa_2g[0]`, b = `pa_2g[1]`, d = `pa_2g[2]` of `core_pwr_info[c]`:

    den(i) = 32768 + a * i,   p(i) = (b * 512 + d * 32 * i + den(i) / 2) / den(i)

limited to -8..127 and stored as an unsigned byte (no sign extension). If a is 0 or den(127) <= 0 the SROM data is unusable; use (-183, 4825, -615), (-172, 4626, -631), (-173, 4535, -576) for core 0, 1, 2.

### 15.3 Power index

Index = the user's (if > 0), else 52 at 80 MHz and 90 at 20 and 40 MHz (decimal). For every core, (frozen): read the 48-bit entry g = T[20][index]. T[7][100 + c] = g bits 8-23, T[7][103 + c] = g bits 24-39, T[7][106 + c] = g bits 40-47, and T[0c][63 + 4c] = T[0c][73 + 4c] = g bits 0-7.

The default indexes are measurements, on one board (a lower index is more power):

- 20 and 40 MHz: 90 keeps the power amplifier linear for 64-QAM.
- 80 MHz spreads the same power over four times the subcarriers. Close to an AP, 76, 60 and 52 all run two-stream MCS 7 without loss (about 240 Mbit/s), 44 starts to lose frames and at 28 nothing gets through. Far from one, with one stream, 76 only gets MCS 0 and 1 through, 60 is marginal at MCS 2, and 52 runs MCS 2 without loss and MCS 3 marginally.
- The per-rate power offset in the TX header has no effect with the loop off, so one index serves every rate.

### 15.4 Control loop

`P[070]` clear bits 0xe000 (loop off). `P[1641]` = 0x7f00 | v, where v = 0x14 for board types (`dev->dev->board_type`) 0x117 and 0x137, else 0x18 (registers from 0x1600 write all three cores at once). Then, only if `bwn_txpwr_loop` is nonzero, `P[070]` set bits 0xe000. It is normally off: the power detector of known boards reads zero, and the loop would drive the gain to its minimum.

For `bwn_b43_pwrdbg`: `P[070]`, `P[071]`, `P[072]`, `P[1641]`; per core `P[640+c]` status, `P[644+c]`, `P[645+c]` idle reading, `P[646+c]` target, `P[647+c]` index the microcode used, `P[649+c]` current index.

## 16. Noise floor and carrier sense threshold

### 16.1 Measuring

The I/Q estimator accumulates the power of n = 0x400 samples per core.

1. Settle the ADCs: all cores, save and then set bit 0x80 of `P[739+c]`, bit 0x80 of `P[73a+c]` and bits 0x204 of `P[725+c]`; delay 1; restore all; delay 1.
2. `P[272]` = n; `P[271]` bits 0xff = 0x20; `P[270]` clear bit 2, then set bit 1 (start).
3. Wait until `P[270]` bit 1 reads 0, checking every 10 us, at most 1000 times. If it never does, this measurement does not exist: change nothing.
4. Per core, sum = I power + Q power (32-bit, may wrap): I = `P[6c3+c]` << 16 | `P[6c2+c]`, Q = `P[6c5+c]` << 16 | `P[6c4+c]`. v = sum >> 10. Level L = 31 + 3 * k + 2 * (bit k - 1 of v), k being the position of v's highest set bit; L = 31 for v < 2. This is 10 log10 within a dB or so.

### 16.2 Tracking

Keep the last four levels per core in a ring that survives channel changes, and the average that was last put to use.

- First tune: empty the ring, then program the default: index 14 of the table below for every core.
- Every tune (the first included), then: mark the threshold as due, and measure four times. After each successful measurement store it in the ring (slots are filled in order 0, 1, 2, 3, 0...), average the filled slots per core (truncating), and if the threshold is due or any core's average moved by 3 or more from the one it last used, program the thresholds from all averages. A core whose average moved by 3 or more, or all of them when due, takes its new average as the last used one. Programming the thresholds clears "due".

### 16.3 Programming

Index per core = average + {34, 33, 30}[w] (decimal), limited to 0..14. Threshold:

    20 MHz  2d 30 33 35 36 39 3c 3f 42 44 46 48 4b 4e 50
    40 MHz  2c 2e 30 32 34 36 38 3a 3c 3f 42 45 47 4a 4c
    80 MHz  2d 2f 31 33 35 36 37 39 3a 3b 3c 3d 3f 41 43

*Known problem:* levels are at least 31, so with these offsets the index is always 14 and the threshold never follows the noise. It is the least sensitive setting, and the one all measurements of this driver were made with.

Core 0's threshold goes to the low byte of `P[321]`, `P[324]`, `P[327]`, `P[32a]`, `P[32d]`, `P[330]`, `P[333]`, `P[336]`. Cores 1 and 2 are programmed as signed offsets from core 0: both bytes of `P[910]`-`P[913]` (core 1) and `P[b10]`-`P[b13]` (core 2).

## 17. Transmit I/Q compensation

(frozen) All cores: T[0c][60 + 4c] = T[0c][70 + 4c] = a and T[0c][61 + 4c] = T[0c][71 + 4c] = 0, with a = 0 on 2.4 GHz and a = `bwn_ac_txiq5g_a` as a 16-bit value on 5 GHz.

The default is a fixed value that stands in for a transmit I/Q calibration, which the driver does not do. Measured on channel 40: with a = 0, MCS 7 loses every frame at any power and MCS 6 is marginal; -64 to -256 runs everything up to MCS 7 without loss at power indexes 60 to 90; -384 and below stops transmission. On 2.4 GHz a = 0 is clean.

## 18. Bandwidth-dependent programming

(All of it frozen.)

1. `P[076]` bits 7 = w + 1. `P[140]` bit 0x800 and `P[164]` bit 0x10: set at 20 MHz, else clear. `P[1b5]` bits 0xff = {97, 8b, 97}. `P[312]` bits 0xff = {13, 13, 09}; `P[313]` bits 0xff00 = the same value << 8.
2. Digital channel filter, `P[180]` (bits 0x1f) and `P[181]`-`P[194]` (bits 0x7ff), values per register for 20/40/80 MHz:

       180 015 00b 005   181 146 181 17a   182 088 05a 09e   183 146 181 17a   184 76e 793 7ca
       185 1a8 1b7 1b2   186 0a3 0c1 0bd   187 0f4 102 114   188 0a3 0c1 0bd   189 684 6c0 6d6
       18a 0ad 0a9 0a2   18b 0e5 162 16c   18c 068 042 06f   18d 0e5 162 16c   18e 6be 75c 793
       18f 19e 1b3 1b2   190 073 0b1 0b6   191 0b2 0ed 0ff   192 073 0b1 0b6   193 5fe 692 6b4
       194 0cc 0af 0a8

3. 5 GHz only, {20 MHz, 40 and 80 MHz}: `P[250]` bits 0xff = {19, 32}, `P[261]` bits 0xfff = {14, 28}, `P[262]` bits 0xfff = {200, 400 decimal}, `P[263]` bits 0xfff = {19, 32}.
4. All cores: `P[6ed+c]` bits 0xff = 0x0a at 20 MHz, else 0x14. `P[6ef+c]` = {0e0f, 161e, 2c3c}.
5. TX filter of mode 8 (the 12.2 entries with m = 8), every core: bits 3-5 and bits 6-8 = 3 + w each, bits 25 and up = 0, the rest kept.
6. T[4] (8 bit): [1..3] = 8 6 4 and [3d..3f] = 4 6 8 at 20 MHz, all 0 at 40 and 80 MHz.
7. All cores: `P[73a+c]` set bit 0x80, `P[725+c]` set bit 0x200.
8. PA control words T[14] (48 bit, low word first): [33] = {e800 0084 0000, 4800 0084 0000, 0800 0086 0000}. At 80 MHz also [30] = 0fd2 0096 0000, [31] = 0fc2 0086 0000, [32] = 0fd2 0086 0000.
9. Transmit programs of the sequencer (layout in 12.1; the first has 16 steps, the others 8):

       offset 10  cmd b3 04 03 06 05 00 02 01 08 2a 0f 00 0f 2b 1f 1f   dur 01 08 04 02 02 01 03 04 06 04 0a 04 02 01 01 01
       20 and 40 MHz:
       offset 30  cmd 2a 07 0a 00 08 2b 1f 1f   dur 01 02 02 02 10 01 01 01
       offset 40  cmd 2a 07 08 0c 0e 2b 1f 1f   dur 01 06 12 08 10 01 01 01
       offset 50  cmd 2a 07 08 0e 2b 1f 1f 1f   dur 01 06 1e 1c 01 01 01 01
       80 MHz (the PA words of step 8 instead of 2a/2b):
       offset 30  cmd 07 0a 00 08 b0 b1 1f 1f   dur 02 02 02 01 0a 01 01 01
       offset 40  cmd 07 08 0c 0e b0 b2 1f 1f   dur 06 12 08 01 0a 01 01 01
       offset 50  cmd 07 08 0e b0 b1 1f 1f 1f   dur 06 1e 1c 0a 01 01 01 01

10. `P[197]` = 0x14 at 20 MHz, else 0x1e. `P[198]` = 0x10 at 20 MHz, else 0x14.

## 19. Sample rate conversion

The converters' clock comes from the LO, so it follows the channel, and a resampler turns it into the modem's fixed rate. It needs both ratios for the center frequency f (MHz, from the tuning row).

First release the fixed-clock overrides: `P[410]` clear bits 0x388; all cores: `P[73a+c]` clear bits 0x1f, `P[725+c]` clear bits 0xe0.

With N = 5120 on 2.4 GHz, 3840 on 5 GHz at 20 and 40 MHz, 2880 at 80 MHz, and m = 3 on 2.4 GHz, 1 on 5 GHz:

- RX ratio x = m * f / N. Its fraction in 24 bits, rounded to nearest, is the phase step; its integer part goes into the control word, which is (integer part) << 7 | (0x27 at 20 and 40 MHz, 4 at 80 MHz).
- TX phase step = 2^24 * K / f, rounded to nearest, with K = 2560/3 on 2.4 GHz, 1920 on 5 GHz at 20 and 40 MHz, 2880 at 80 MHz.

RX: `P[19a]` = phase step low 16 bits, `P[19b]` = high bits, `P[19c]` = N, `P[199]` = control word. The loopback path has the same values in `P[1a1]`, `P[1a2]`, `P[1a3]`, `P[1a0]`. TX (registers that write all cores): `P[1603]` and `P[1607]` = phase step low 16 bits, `P[1602]` and `P[1606]` = high bits; then latch it by writing `P[1601]` with the value read from `P[601]`.

Example: channel 36, 20 MHz, f = 5180: RX phase step 0x595555, TX phase step 0x5ee356. No floating point in the kernel.

## 20. Chains

The board may have fewer chains than the chip. Only if the SROM revision is 11 and rx = `rxchain` & 7 and tx = `txchain` & 7 are both nonzero:

1. Save `P[401]` and `P[400]`.
2. `P[160]` bits 7 = rx; `P[401]` bits 0x7077 = 0x7000 | rx << 4; `P[400]` set bit 1.
3. Sequencer trigger(1), then trigger(2) (section 4), so the new sets take effect.
4. `P[401]` bits 7 = tx and bits 0x7000 as saved. `P[400]` as saved.
