// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * Broadcom B43 wireless driver
 * IEEE 802.11ac AC-PHY: transmit power and transmitter corrections
 *
 * The TX gain table has 128 entries, from the highest gain to the lowest. The
 * hardware can pick the entry itself from the power detector's reading, but
 * normally the driver sets a fixed one.
 */

#include "b43.h"
#include "main.h"
#include "phy_ac.h"
#include "bwn_b43_priv.h"

/* I/Q correction on 5 GHz */
int bwn_ac_txiq5g_a = -160;

/* Offsets in the calibration table. Each comes twice, 0x10 apart. */
#define B43_AC_IQCAL_IQ_A(core)		(0x60 + (core) * 4)
#define B43_AC_IQCAL_IQ_B(core)		(0x61 + (core) * 4)
#define B43_AC_IQCAL_BB_MULT(core)	(0x63 + (core) * 4)
#define B43_AC_IQCAL_COPY		0x10

/* The gain words the sequencer applies, in its table */
#define B43_AC_SEQ_TX_GAIN(word, core)	(0x100 + (word) * 3 + (core))

static void b43_ac_iqcal_set(struct b43_wldev *dev, u16 offset, u16 val)
{
	b43_ac_table_set(dev, B43_AC_TAB_IQCAL, offset, val);
	b43_ac_table_set(dev, B43_AC_TAB_IQCAL, offset + B43_AC_IQCAL_COPY,
			 val);
}

/**************************************************
 * Power index
 **************************************************/

/* The band's TX gain table: 48 bit entries, low word first */
const u16 (*b43_ac_tx_gain_table(struct b43_wldev *dev, bool ghz5))[3]
{
	return dev->phy.ac->data->table[ghz5 ? B43_AC_DATA_TX_GAIN_5G :
					       B43_AC_DATA_TX_GAIN_2G];
}

/* Apply the user's power index, or the default one for the bandwidth */
static void b43_ac_set_tx_index(struct b43_wldev *dev,
				const struct b43_ac_channel *ch)
{
	u8 index = dev->phy.ac->tx_index;
	const u16 *gain;
	unsigned int core;
	u16 saved;

	if (!index)
		index = ch->bw == B43_AC_BW_80 ? 52 : 90;
	gain = b43_ac_tx_gain_table(dev, ch->ghz5)[index];

	/* bits 0-7 are the baseband multiplier, the others the radio's gain */
	saved = b43_ac_freeze(dev);
	for (core = 0; core < B43_PHY_AC_CORES; core++) {
		b43_ac_table_set(dev, B43_AC_TAB_SEQ,
				 B43_AC_SEQ_TX_GAIN(0, core),
				 gain[0] >> 8 | gain[1] << 8);
		b43_ac_table_set(dev, B43_AC_TAB_SEQ,
				 B43_AC_SEQ_TX_GAIN(1, core),
				 gain[1] >> 8 | gain[2] << 8);
		b43_ac_table_set(dev, B43_AC_TAB_SEQ,
				 B43_AC_SEQ_TX_GAIN(2, core), gain[2] >> 8);
		b43_ac_iqcal_set(dev, B43_AC_IQCAL_BB_MULT(core),
				 gain[0] & 0xff);
	}
	b43_ac_unfreeze(dev, saved);
}

/**************************************************
 * Power detector and control loop
 **************************************************/

/*
 * The output power, in units of 1/4 dBm, for each reading of the detector:
 *
 *	power(i) = (512 * b0 + 32 * b1 * i) / (32768 + a1 * i)
 */
static void b43_ac_write_detector_curve(struct b43_wldev *dev,
					unsigned int core)
{
	struct b43_ac_curve {
		s16 a1, b0, b1;
	};
	static const struct b43_ac_curve typical[B43_PHY_AC_CORES] = {
		{ -183, 4825, -615 },
		{ -172, 4626, -631 },
		{ -173, 4535, -576 },
	};
	const u16 *srom = dev->dev->bus_sprom->core_pwr_info[core].pa_2g;
	struct b43_ac_curve c = { srom[0], srom[1], srom[2] };
	u8 power[B43_AC_TX_GAIN_ENTRIES];
	const int last = ARRAY_SIZE(power) - 1;
	int i;

	/* unprogrammed, or a pole within the range */
	if (!c.a1 || 32768 + c.a1 * last <= 0)
		c = typical[core];

	for (i = 0; i <= last; i++) {
		int den = 32768 + c.a1 * i;
		int p = (c.b0 * 512 + c.b1 * 32 * i + den / 2) / den;

		power[i] = clamp(p, -8, 127);
	}
	b43_ac_table_write8(dev, B43_AC_TAB_CORE(B43_AC_TAB_TX_POWER, core), 0,
			    power, ARRAY_SIZE(power));
}

static void b43_ac_setup_detector(struct b43_wldev *dev)
{
	const struct ssb_sprom *sprom = dev->dev->bus_sprom;
	unsigned int core;

	/* where the board has its detector; the low bit must be set */
	b43_phy_set(dev, B43_PHY_AC_TXPCTL_DET, 0x0001);
	b43_ac_phy_field(dev, B43_PHY_AC_TXPCTL_DET, 0xc000,
			 ((sprom->fem.ghz2.tssipos & 2) | 1) << 14);
	b43_phy_set(dev, B43_PHY_AC_TXPCTL, 0x0500);
	b43_ac_phy_field(dev, B43_PHY_AC_TXPCTL_GAIN, 0x07ff, 0x0496);

	b43_ac_phy_field_all(dev, B43_PHY_AC_TXPCTL_SAMPLING, 0x007f, 0x0014);
	for (core = 0; core < B43_PHY_AC_CORES; core++) {
		s8 target = sprom->core_pwr_info[core].maxpwr_2g;

		b43_ac_phy_field(dev,
				 B43_PHY_AC_CORE(B43_PHY_AC_TXPCTL_TARGET,
						 core),
				 0x00ff, max_t(s8, target, 4));
		b43_ac_write_detector_curve(dev, core);
	}
}

void b43_ac_txpower_setup(struct b43_wldev *dev,
			  const struct b43_ac_channel *ch)
{
	const u16 board = dev->dev->board_type;
	u8 limit = board == 0x117 || board == 0x137 ? 0x14 : 0x18;

	/* from here on the stall logic stays frozen */
	b43_ac_phy_field(dev, B43_PHY_AC_RXHOLD,
			 B43_PHY_AC_RXHOLD_STALL | B43_PHY_AC_RXHOLD_FIFO,
			 B43_PHY_AC_RXHOLD_STALL);

	b43_ac_phy_clear(dev, B43_PHY_AC_TXPCTL, B43_PHY_AC_TXPCTL_LOOP);
	b43_ac_setup_detector(dev);
	b43_ac_set_tx_index(dev, ch);
	b43_phy_write(dev, B43_PHY_AC_BROADCAST(B43_PHY_AC_TXPCTL_LIMIT),
		      0x7f00 | limit);
	/*
	 * The detector of the boards seen so far reads zero, and the closed
	 * loop would turn the gain down to its minimum: leave it open unless
	 * asked to close it.
	 */
	if (bwn_txpwr_loop)
		b43_phy_set(dev, B43_PHY_AC_TXPCTL, B43_PHY_AC_TXPCTL_LOOP);
}

/**************************************************
 * I/Q compensation
 **************************************************/

void b43_ac_tx_iq_setup(struct b43_wldev *dev, bool ghz5)
{
	u16 saved = b43_ac_freeze(dev);
	unsigned int core;

	for (core = 0; core < B43_PHY_AC_CORES; core++) {
		b43_ac_iqcal_set(dev, B43_AC_IQCAL_IQ_A(core),
				 ghz5 ? bwn_ac_txiq5g_a : 0);
		b43_ac_iqcal_set(dev, B43_AC_IQCAL_IQ_B(core), 0);
	}
	b43_ac_unfreeze(dev, saved);
}

/**************************************************
 * Knobs
 **************************************************/

/* Set a fixed power index, 0 for the default; larger means less power */
void bwn_b43_set_txidx(struct bwn_b43 *b, int idx)
{
	struct b43_wldev *dev = &b->dev;
	struct b43_phy_ac *ac = dev->phy.ac;

	if (dev->phy.type != B43_PHYTYPE_AC || !ac)
		return;
	ac->tx_index = clamp(idx, 0, B43_AC_TX_GAIN_ENTRIES - 1);
	if (!b43_ac_running(dev))
		return;
	b43_mac_suspend(dev);
	b43_ac_set_tx_index(dev, &ac->chan);
	b43_mac_enable(dev);
}

void bwn_b43_txiq5g(struct bwn_b43 *b, int a)
{
	struct b43_wldev *dev = &b->dev;

	bwn_ac_txiq5g_a = a;
	if (!b43_ac_running(dev))
		return;
	b43_mac_suspend(dev);
	b43_ac_tx_iq_setup(dev,
			   b43_current_band(dev->wl) == NL80211_BAND_5GHZ);
	b43_mac_enable(dev);
}

void bwn_b43_pwrdbg(struct bwn_b43 *b)
{
	struct b43_wldev *dev = &b->dev;
	unsigned int core;

	if (!b43_ac_running(dev))
		return;

	b43info(dev->wl, "TX power control %04x %04x %04x limit %04x\n",
		b43_phy_read(dev, B43_PHY_AC_TXPCTL),
		b43_phy_read(dev, B43_PHY_AC_TXPCTL_GAIN),
		b43_phy_read(dev, B43_PHY_AC_TXPCTL_DET),
		b43_phy_read(dev,
			     B43_PHY_AC_BROADCAST(B43_PHY_AC_TXPCTL_LIMIT)));
	for (core = 0; core < B43_PHY_AC_CORES; core++)
		b43info(dev->wl,
			"core %u: status %04x sampling %04x idle %04x "
			"target %04x index %04x microcode %04x\n",
			core,
			b43_phy_read(dev,
				B43_PHY_AC_CORE(B43_PHY_AC_TXPCTL_STATUS,
						core)),
			b43_phy_read(dev,
				B43_PHY_AC_CORE(B43_PHY_AC_TXPCTL_SAMPLING,
						core)),
			b43_phy_read(dev,
				B43_PHY_AC_CORE(B43_PHY_AC_TXPCTL_IDLE, core)),
			b43_phy_read(dev,
				B43_PHY_AC_CORE(B43_PHY_AC_TXPCTL_TARGET,
						core)),
			b43_phy_read(dev,
				B43_PHY_AC_CORE(B43_PHY_AC_TXPCTL_IDX, core)),
			b43_phy_read(dev,
				B43_PHY_AC_CORE(B43_PHY_AC_TXPCTL_UCODE_IDX,
						core)));
}
