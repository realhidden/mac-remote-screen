// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * Broadcom B43 wireless driver
 * IEEE 802.11ac AC-PHY: the RF sequencer
 *
 * The sequencer switches the radio between receive and transmit. Its table
 * holds the programs it runs, the filter and DAC settings it applies in each
 * mode, and the initial receive gain.
 */

#include "b43.h"
#include "phy_ac.h"

/*
 * A program is a list of up to 16 commands, with the time each one takes in
 * a parallel list. Command 0x1f ends it.
 */
#define B43_AC_SEQ_DURATIONS		0x70	/* from the commands */

/* Where the programs are */
#define B43_AC_SEQ_TX			0x10
#define B43_AC_SEQ_RESET2RX		0x20
#define B43_AC_SEQ_TX_A			0x30
#define B43_AC_SEQ_TX_B			0x40
#define B43_AC_SEQ_TX_C			0x50

/*
 * Filter settings are 32 bits wide and split over two entries. Each core has
 * a bank of them with the receive filters for 20 and 40 MHz in front of the
 * transmit filters of nine modes; the receive filters for 80 MHz are apart.
 */
#define B43_AC_SEQ_FILTER_LO(core, i)	(0x140 + (core) * 0x10 + (i))
#define B43_AC_SEQ_FILTER_HI(core, i)	(0x360 + (core) * 0x10 + (i))
#define B43_AC_SEQ_TXFILT(mode)		(2 + (mode))
#define  B43_AC_SEQ_TX_MODES		9
#define B43_AC_SEQ_RXFILT80_LO(core)	(0x441 + (core) * 2)
#define B43_AC_SEQ_RXFILT80_HI(core)	(0x440 + (core) * 2)

/* PA control words that commands 0xb0-0xb3 apply */
#define B43_AC_PA_WORD_80MHZ		0x30	/* three */
#define B43_AC_PA_WORD_TX		0x33

struct b43_ac_seq_program {
	u16 offset;
	u8 steps;
	u8 cmd[16];
	u8 duration[16];
};

static void b43_ac_seq_load(struct b43_wldev *dev,
			    const struct b43_ac_seq_program *prog)
{
	b43_ac_table_write8(dev, B43_AC_TAB_SEQ, prog->offset, prog->cmd,
			    prog->steps);
	b43_ac_table_write8(dev, B43_AC_TAB_SEQ,
			    prog->offset + B43_AC_SEQ_DURATIONS,
			    prog->duration, prog->steps);
}

/* In a split 32 bit setting, the bits in mask take the value val */
static void b43_ac_seq_filter_field(struct b43_wldev *dev, u16 lo, u16 hi,
				    u32 mask, u32 val)
{
	b43_ac_table_field(dev, B43_AC_TAB_SEQ, lo, mask & 0xffff,
			   val & 0xffff);
	b43_ac_table_field(dev, B43_AC_TAB_SEQ, hi, mask >> 16, val >> 16);
}

/* Put the trims found by the RC calibration into every mode's settings */
static void b43_ac_seq_apply_trims(struct b43_wldev *dev)
{
	/* the DAC buffer's modes: two to an entry, the ninth has its own */
	static const u16 dacbuf_bank[B43_PHY_AC_CORES] = {
		0x3f0, 0x060, 0x0d0
	};
	static const u8 dacbuf_pairs[] = { 0xb, 0xc, 0xe, 0xf };
	/* tighter filters than measured, in 1/256 */
	static const u16 rx_scale[B43_AC_BW_COUNT] = { 221, 215, 215 };
	const struct b43_phy_ac *ac = dev->phy.ac;
	const u32 filter = ac->rc_filter;
	const u16 dacbuf = ac->rc_dacbuf;
	unsigned int core, bw, i;

	for (core = 0; core < B43_PHY_AC_CORES; core++) {
		for (i = 0; i < B43_AC_SEQ_TX_MODES; i++) {
			unsigned int n = B43_AC_SEQ_TXFILT(i);

			b43_ac_seq_filter_field(dev,
						B43_AC_SEQ_FILTER_LO(core, n),
						B43_AC_SEQ_FILTER_HI(core, n),
						0xfffffe00,
						filter << 9 | filter << 17);
		}

		b43_ac_table_field(dev, B43_AC_TAB_SEQ, dacbuf_bank[core] + 0xa,
				   0xf01f, dacbuf);
		for (i = 0; i < ARRAY_SIZE(dacbuf_pairs); i++)
			b43_ac_table_field(dev, B43_AC_TAB_SEQ,
					   dacbuf_bank[core] + dacbuf_pairs[i],
					   0xf7df, dacbuf << 6 | dacbuf);

		for (bw = 0; bw < B43_AC_BW_COUNT; bw++) {
			u16 lo, hi;

			if (bw == B43_AC_BW_80) {
				lo = B43_AC_SEQ_RXFILT80_LO(core);
				hi = B43_AC_SEQ_RXFILT80_HI(core);
			} else {
				lo = B43_AC_SEQ_FILTER_LO(core, bw);
				hi = B43_AC_SEQ_FILTER_HI(core, bw);
			}
			b43_ac_seq_filter_field(dev, lo, hi, 0x01fe3fc0,
					(filter * rx_scale[bw] >> 8) << 6 |
					filter << 17);
		}
	}
}

/* What does not depend on the channel */
void b43_ac_seq_init(struct b43_wldev *dev)
{
	static const struct b43_ac_seq_program reset2rx = {
		B43_AC_SEQ_RESET2RX, 16,
		{ 0x04, 0x03, 0x06, 0x05, 0x02, 0x01, 0x08, 0x2a,
		  0x2b, 0x0f, 0x1f, 0x1f, 0x1f, 0x1f, 0x1f, 0x1f },
		{ 0x0c, 0x02, 0x02, 0x04, 0x04, 0x06, 0x01, 0x04,
		  0x01, 0x02, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01 },
	};
	/* high-pass corners during a gain update */
	static const struct {
		u16 offset, val;
	} hpf[] = {
		{ 0x121, 0x0aaa }, { 0x122, 0x0aaa },
		{ 0x124, 0x0222 }, { 0x125, 0x0222 },
		{ 0x131, 0x0aaa }, { 0x132, 0x0aaa },
		{ 0x137, 0x0222 }, { 0x138, 0x0222 },
	};
	u16 saved = b43_ac_freeze(dev);
	int i;

	b43_ac_seq_apply_trims(dev);
	b43_ac_seq_load(dev, &reset2rx);
	for (i = 0; i < ARRAY_SIZE(hpf); i++)
		b43_ac_table_set(dev, B43_AC_TAB_SEQ, hpf[i].offset,
				 hpf[i].val);
	b43_ac_unfreeze(dev, saved);
}

/*
 * The transmit programs. At 80 MHz they use the PA control words (commands
 * 0xb0-0xb2) where the narrower ones have commands 0x2a and 0x2b.
 */
void b43_ac_seq_set_bandwidth(struct b43_wldev *dev, enum b43_ac_bw bw)
{
	static const struct b43_ac_seq_program tx = {
		B43_AC_SEQ_TX, 16,
		{ 0xb3, 0x04, 0x03, 0x06, 0x05, 0x00, 0x02, 0x01,
		  0x08, 0x2a, 0x0f, 0x00, 0x0f, 0x2b, 0x1f, 0x1f },
		{ 0x01, 0x08, 0x04, 0x02, 0x02, 0x01, 0x03, 0x04,
		  0x06, 0x04, 0x0a, 0x04, 0x02, 0x01, 0x01, 0x01 },
	};
	static const struct b43_ac_seq_program narrow[] = {
		{ B43_AC_SEQ_TX_A, 8,
		  { 0x2a, 0x07, 0x0a, 0x00, 0x08, 0x2b, 0x1f, 0x1f },
		  { 0x01, 0x02, 0x02, 0x02, 0x10, 0x01, 0x01, 0x01 } },
		{ B43_AC_SEQ_TX_B, 8,
		  { 0x2a, 0x07, 0x08, 0x0c, 0x0e, 0x2b, 0x1f, 0x1f },
		  { 0x01, 0x06, 0x12, 0x08, 0x10, 0x01, 0x01, 0x01 } },
		{ B43_AC_SEQ_TX_C, 8,
		  { 0x2a, 0x07, 0x08, 0x0e, 0x2b, 0x1f, 0x1f, 0x1f },
		  { 0x01, 0x06, 0x1e, 0x1c, 0x01, 0x01, 0x01, 0x01 } },
	};
	static const struct b43_ac_seq_program wide[] = {
		{ B43_AC_SEQ_TX_A, 8,
		  { 0x07, 0x0a, 0x00, 0x08, 0xb0, 0xb1, 0x1f, 0x1f },
		  { 0x02, 0x02, 0x02, 0x01, 0x0a, 0x01, 0x01, 0x01 } },
		{ B43_AC_SEQ_TX_B, 8,
		  { 0x07, 0x08, 0x0c, 0x0e, 0xb0, 0xb2, 0x1f, 0x1f },
		  { 0x06, 0x12, 0x08, 0x01, 0x0a, 0x01, 0x01, 0x01 } },
		{ B43_AC_SEQ_TX_C, 8,
		  { 0x07, 0x08, 0x0e, 0xb0, 0xb1, 0x1f, 0x1f, 0x1f },
		  { 0x06, 0x1e, 0x1c, 0x0a, 0x01, 0x01, 0x01, 0x01 } },
	};
	static const u16 pa_tx[B43_AC_BW_COUNT][1][3] = {
		{ { 0xe800, 0x0084, 0x0000 } },
		{ { 0x4800, 0x0084, 0x0000 } },
		{ { 0x0800, 0x0086, 0x0000 } },
	};
	static const u16 pa_wide[3][3] = {
		{ 0x0fd2, 0x0096, 0x0000 },
		{ 0x0fc2, 0x0086, 0x0000 },
		{ 0x0fd2, 0x0086, 0x0000 },
	};
	const struct b43_ac_seq_program *progs =
		bw == B43_AC_BW_80 ? wide : narrow;
	const unsigned int n = B43_AC_SEQ_TXFILT(8);
	unsigned int core, i;

	/* corner codes of the transmit filter, mode 8 */
	for (core = 0; core < B43_PHY_AC_CORES; core++)
		b43_ac_seq_filter_field(dev, B43_AC_SEQ_FILTER_LO(core, n),
					B43_AC_SEQ_FILTER_HI(core, n),
					0xfe0001f8,
					(3 + bw) << 3 | (3 + bw) << 6);

	b43_ac_table_write48(dev, B43_AC_TAB_PA_CTL, B43_AC_PA_WORD_TX,
			     pa_tx[bw], 1);
	if (bw == B43_AC_BW_80)
		b43_ac_table_write48(dev, B43_AC_TAB_PA_CTL,
				     B43_AC_PA_WORD_80MHZ, pa_wide, 3);

	b43_ac_seq_load(dev, &tx);
	for (i = 0; i < ARRAY_SIZE(narrow); i++)
		b43_ac_seq_load(dev, &progs[i]);
}

/* Run programs by hand, with the RX FIFO in reset meanwhile */
static void b43_ac_seq_trigger(struct b43_wldev *dev, u16 programs)
{
	u16 ovr = b43_phy_read(dev, B43_PHY_AC_SEQ_OVR);
	u16 hold = b43_phy_read(dev, B43_PHY_AC_RXHOLD);

	b43_phy_write(dev, B43_PHY_AC_RXHOLD, hold | B43_PHY_AC_RXHOLD_STALL |
					      B43_PHY_AC_RXHOLD_FIFO);
	b43_phy_set(dev, B43_PHY_AC_SEQ_OVR, B43_PHY_AC_SEQ_OVR_CHAINS |
					     B43_PHY_AC_SEQ_OVR_TRIGGER);
	b43_phy_set(dev, B43_PHY_AC_SEQ_TRIGGER, programs);
	b43_ac_phy_wait_clear(dev, B43_PHY_AC_SEQ_STATUS, programs, 20000);

	b43_phy_write(dev, B43_PHY_AC_SEQ_OVR, ovr);
	b43_phy_write(dev, B43_PHY_AC_RXHOLD, hold);
}

/*
 * Boards may have fewer antennas than the chip has chains. Limit the PHY to
 * those that are connected.
 */
void b43_ac_seq_select_chains(struct b43_wldev *dev)
{
	const struct ssb_sprom *sprom = dev->dev->bus_sprom;
	u16 rx = sprom->rxchain & 7, tx = sprom->txchain & 7;
	u16 chains, ovr;

	if (sprom->revision != 11 || !rx || !tx)
		return;

	chains = b43_phy_read(dev, B43_PHY_AC_SEQ_CHAINS);
	ovr = b43_phy_read(dev, B43_PHY_AC_SEQ_OVR);

	b43_ac_phy_field(dev, B43_PHY_AC_RXCHAINS, 0x0007, rx);
	b43_ac_phy_field(dev, B43_PHY_AC_SEQ_CHAINS, 0x7077,
			 0x7000 | rx << 4);
	b43_phy_set(dev, B43_PHY_AC_SEQ_OVR, B43_PHY_AC_SEQ_OVR_CHAINS);
	/* the new set takes effect when the programs run */
	b43_ac_seq_trigger(dev, 0x0001);
	b43_ac_seq_trigger(dev, 0x0002);

	b43_ac_phy_field(dev, B43_PHY_AC_SEQ_CHAINS, 0x7007,
			 (chains & 0x7000) | tx);
	b43_phy_write(dev, B43_PHY_AC_SEQ_OVR, ovr);
}
