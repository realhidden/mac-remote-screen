// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * Broadcom B43 wireless driver
 * IEEE 802.11ac AC-PHY: receive gain
 *
 * The receiver starts a frame with the initial gain and steps down when a
 * clip detector says that the signal is too strong for it. The driver tells
 * the hardware what each gain stage can do, picks the settings of the stages
 * for the five gains the hardware steps through, and sets the levels at which
 * the detectors trip.
 *
 * Gains are in dB and levels in dBm, at the antenna connector unless noted.
 */

#include "b43.h"
#include "phy_ac.h"
#include "bwn_b43_priv.h"

/* Gain control radio registers of core 0 */
#define B43_2069_WB_DET_2G		0x02c	/* Wide-band detector level */
#define B43_2069_WB_DET_5G		0x033
#define  B43_2069_WB_DET_LEVEL		0x00f0
#define B43_2069_NB_DET			0x045	/* Narrow-band reference */

/* For boards without usable SROM data: the external LNA's gain in dB */
int bwn_ac_elna_gain = 11;

/* The stages, from the antenna inwards */
enum b43_ac_rx_stage {
	B43_AC_RX_ELNA,			/* on the board */
	B43_AC_RX_LNA1,
	B43_AC_RX_LNA2,
	B43_AC_RX_MIXER,
	B43_AC_RX_FILTER1,
	B43_AC_RX_FILTER2,
};

static const struct {
	u8 settings;
	u8 offset;			/* in the gain and the code table */
} b43_ac_rx_layout[B43_AC_RX_STAGES] = {
	[B43_AC_RX_ELNA]	= {  2,   0 },
	[B43_AC_RX_LNA1]	= {  6,   8 },
	[B43_AC_RX_LNA2]	= {  7,  16 },
	[B43_AC_RX_MIXER]	= { 10,  32 },
	[B43_AC_RX_FILTER1]	= {  8,  96 },
	[B43_AC_RX_FILTER2]	= {  8, 112 },
};

#define B43_AC_LNA1_MAX			5	/* highest setting */
#define B43_AC_LNA2_MAX			6

/* A choice of settings for a target gain */
struct b43_ac_rx_gain {
	u8 code[B43_AC_RX_STAGES];
	s8 gain[B43_AC_RX_STAGES];
	int total;
};

/* What is between the antenna and the chip */
struct b43_ac_front_end {
	int elna_gain;
	int switch_loss;
};

/* The gains the hardware uses, in the order of their registers */
enum b43_ac_gain_use {
	B43_AC_GAIN_INITIAL,
	B43_AC_GAIN_HIGH,
	B43_AC_GAIN_MEDIUM,
	B43_AC_GAIN_LOW,
	B43_AC_GAIN_CLIP2,
	B43_AC_GAIN_USES
};

/**************************************************
 * Gain stages
 **************************************************/

static bool b43_ac_has_elna(struct b43_wldev *dev, bool ghz5)
{
	return dev->dev->bus_sprom->boardflags &
	       (ghz5 ? 0x10000000 : 0x00001000);
}

static struct b43_ac_front_end
b43_ac_get_front_end(struct b43_wldev *dev, const struct b43_ac_channel *ch,
		     unsigned int core)
{
	const struct ssb_sprom *sprom = dev->dev->bus_sprom;
	struct b43_ac_front_end fe = { 0, 0 };
	u8 raw;

	if (sprom->revision != 11) {
		fe.elna_gain = max(bwn_ac_elna_gain, 0);
		return fe;
	}

	if (!ch->ghz5) {
		raw = sprom->rxcal2g[core];
	} else {
		raw = sprom->rxcal5gl[core];
		if (ch->primary >= 100 && sprom->rxcal5gh[core] != 0 &&
		    sprom->rxcal5gh[core] != 0xff)
			raw = sprom->rxcal5gh[core];
	}
	if (raw == 0xff || !(sprom->rxchain & BIT(core)))
		return fe;

	if (b43_ac_has_elna(dev, ch->ghz5))
		fe.elna_gain = 2 * (raw & 7) + 6;
	fe.switch_loss = 2 * ((raw >> 3) & 15) + 8;
	return fe;
}

static void b43_ac_set_stage(struct b43_ac_rx_stages *st,
			     enum b43_ac_rx_stage stage, int setting, s8 gain,
			     u8 code)
{
	st->gain[stage][setting] = gain;
	st->code[stage][setting] = code;
}

static void b43_ac_repeat_setting(struct b43_ac_rx_stages *st,
				  enum b43_ac_rx_stage stage, int setting,
				  int of)
{
	b43_ac_set_stage(st, stage, setting, st->gain[stage][of],
			 st->code[stage][of]);
}

static void b43_ac_fill_stages(struct b43_ac_rx_stages *st, bool ghz5,
			       int elna_gain, bool has_elna, bool limit_lna2)
{
	static const s8 lna1[2][B43_AC_LNA1_MAX + 1] = {
		{ -10, -1, 6, 12, 18, 25 },
		{ -7, -2, 4, 10, 16, 23 },
	};
	static const s8 lna2[2][B43_AC_LNA2_MAX + 1] = {
		{ -12, -8, -4, -1, 2, 5, 9 },
		{ -11, -8, -5, -2, 2, 5, 9 },
	};
	int i;

	for (i = 0; i < b43_ac_rx_layout[B43_AC_RX_ELNA].settings; i++)
		b43_ac_set_stage(st, B43_AC_RX_ELNA, i, elna_gain, 0);

	/* the lowest setting of the LNAs is not usable */
	for (i = 0; i <= B43_AC_LNA1_MAX; i++)
		b43_ac_set_stage(st, B43_AC_RX_LNA1, i, lna1[ghz5][i], i);
	b43_ac_repeat_setting(st, B43_AC_RX_LNA1, 0, 1);

	for (i = 0; i <= B43_AC_LNA2_MAX; i++)
		b43_ac_set_stage(st, B43_AC_RX_LNA2, i, lna2[ghz5][i], i);
	b43_ac_repeat_setting(st, B43_AC_RX_LNA2, 0, 1);
	if (limit_lna2)
		b43_ac_repeat_setting(st, B43_AC_RX_LNA2, B43_AC_LNA2_MAX,
				      B43_AC_LNA2_MAX - 1);

	/* one mixer gain only */
	for (i = 0; i < b43_ac_rx_layout[B43_AC_RX_MIXER].settings; i++) {
		if (!ghz5)
			b43_ac_set_stage(st, B43_AC_RX_MIXER, i, 3, 2);
		else if (has_elna)
			b43_ac_set_stage(st, B43_AC_RX_MIXER, i, 7, 2);
		else
			b43_ac_set_stage(st, B43_AC_RX_MIXER, i, 16, 5);
	}
}

/* The filters' tables in the hardware are right: use them, don't set them. */
static void b43_ac_read_filter_stages(struct b43_wldev *dev)
{
	struct b43_phy_ac *ac = dev->phy.ac;
	unsigned int core, stage;

	if (ac->rx_filters_known)
		return;
	for (core = 0; core < B43_PHY_AC_CORES; core++) {
		struct b43_ac_rx_stages *st = &ac->rx_stages[core];

		for (stage = B43_AC_RX_FILTER1; stage <= B43_AC_RX_FILTER2;
		     stage++) {
			b43_ac_table_read8(dev,
				B43_AC_TAB_CORE(B43_AC_TAB_RX_GAIN, core),
				b43_ac_rx_layout[stage].offset,
				(u8 *)st->gain[stage],
				b43_ac_rx_layout[stage].settings);
			b43_ac_table_read8(dev,
				B43_AC_TAB_CORE(B43_AC_TAB_RX_GAIN_CODE, core),
				b43_ac_rx_layout[stage].offset, st->code[stage],
				b43_ac_rx_layout[stage].settings);
		}
	}
	ac->rx_filters_known = true;
}

static void b43_ac_write_stages(struct b43_wldev *dev, unsigned int core)
{
	const struct b43_ac_rx_stages *st = &dev->phy.ac->rx_stages[core];
	unsigned int stage;

	for (stage = B43_AC_RX_ELNA; stage <= B43_AC_RX_MIXER; stage++) {
		b43_ac_table_write8(dev,
				B43_AC_TAB_CORE(B43_AC_TAB_RX_GAIN, core),
				b43_ac_rx_layout[stage].offset,
				(const u8 *)st->gain[stage],
				b43_ac_rx_layout[stage].settings);
		if (stage == B43_AC_RX_ELNA)	/* has no code */
			continue;
		b43_ac_table_write8(dev,
				B43_AC_TAB_CORE(B43_AC_TAB_RX_GAIN_CODE, core),
				b43_ac_rx_layout[stage].offset, st->code[stage],
				b43_ac_rx_layout[stage].settings);
	}
}

static void b43_ac_setup_stages(struct b43_wldev *dev,
				const struct b43_ac_channel *ch,
				const struct b43_ac_front_end *fe)
{
	static const u8 limits[] = { 0, 0, 0, 3, 3, 3, 3 };
	const bool has_elna = b43_ac_has_elna(dev, ch->ghz5);
	struct b43_phy_ac *ac = dev->phy.ac;
	unsigned int core;
	u16 clock;

	/* the gain tables need their clock on */
	clock = b43_phy_read(dev, B43_PHY_AC_GAINCLK);
	b43_phy_write(dev, B43_PHY_AC_GAINCLK, clock | B43_PHY_AC_GAINCLK_ON);

	b43_ac_read_filter_stages(dev);
	for (core = 0; core < B43_PHY_AC_CORES; core++) {
		b43_ac_fill_stages(&ac->rx_stages[core], ch->ghz5,
				   fe[core].elna_gain, has_elna,
				   fe[0].elna_gain > 0);
		b43_ac_write_stages(dev, core);
	}
	b43_ac_table_write8(dev, B43_AC_TAB_GAIN_LIMIT, 8, limits,
			    ARRAY_SIZE(limits));
	b43_ac_table_write8(dev, B43_AC_TAB_GAIN_LIMIT, 16, limits,
			    ARRAY_SIZE(limits));

	b43_phy_write(dev, B43_PHY_AC_GAINCLK, clock);

	b43_ac_phy_write_all(dev, B43_PHY_AC_RXBIAS_OVR,
			     ch->ghz5 ? 0x002c : 0x0018);
	b43_ac_phy_write_all(dev, B43_PHY_AC_RXBIAS_OVR_EN, 0x000c);
}

/**************************************************
 * Choice of settings
 **************************************************/

/*
 * Distribute a target gain over the stages. For the best noise figure the
 * stages near the antenna get as much as they can take, within what the
 * stages behind them need at least and what the ones so far may add up to.
 */
static struct b43_ac_rx_gain
b43_ac_choose_gain(const struct b43_ac_rx_stages *st, bool ghz5, int target)
{
	static const u8 caps[2][B43_AC_RX_STAGES] = {
		{ 43, 43, 43, 52, 52, 100 },
		{ 47, 47, 47, 52, 52, 100 },
	};
	struct b43_ac_rx_gain res = { .total = 0 };
	int remaining = target;
	int i, k;

	for (i = 0; i < B43_AC_RX_STAGES; i++) {
		int most;

		/* round to the filters' 3 dB steps, within their range */
		if (i == B43_AC_RX_FILTER1) {
			if (remaining % 3 == 2)
				remaining++;
			remaining = min(remaining, 30);
		}

		most = remaining;
		for (k = i + 1; k < B43_AC_RX_STAGES; k++)
			most -= st->gain[k][0];
		most = min(most, caps[ghz5][i] - res.total);

		/* settings that are the same as the lowest one always do */
		k = b43_ac_rx_layout[i].settings - 1;
		while (st->gain[i][k] > most && st->code[i][k] != st->code[i][0])
			k--;

		res.code[i] = st->code[i][k];
		res.gain[i] = st->gain[i][k];
		res.total += res.gain[i];
		remaining -= res.gain[i];
	}
	return res;
}

static void b43_ac_write_gain(struct b43_wldev *dev, unsigned int core,
			      enum b43_ac_gain_use use,
			      const struct b43_ac_rx_gain *g)
{
	const u16 reg = B43_PHY_AC_CORE(B43_PHY_AC_GAINWORD(use), core);
	const u8 *code = g->code;

	b43_phy_write(dev, reg, code[B43_AC_RX_MIXER] << 7 |
				code[B43_AC_RX_LNA2] << 4 |
				code[B43_AC_RX_LNA1] << 1);
	b43_phy_write(dev, reg + 1, code[B43_AC_RX_FILTER2] << 8 |
				    code[B43_AC_RX_FILTER1] << 4 | 0x0004);

	/* the initial gain is also the sequencer's to set */
	if (use == B43_AC_GAIN_INITIAL)
		b43_ac_table_set(dev, B43_AC_TAB_SEQ, 0xf9 + core,
				 code[B43_AC_RX_FILTER2] << 13 |
				 code[B43_AC_RX_FILTER1] << 10 |
				 code[B43_AC_RX_MIXER] << 6 |
				 code[B43_AC_RX_LNA2] << 3 |
				 code[B43_AC_RX_LNA1]);
}

/**************************************************
 * Clip detectors
 **************************************************/

/*
 * The level at which to switch from one gain to the next lower one: between
 * where the lower one becomes usable and where the higher one overloads. The
 * wider channels have less room between the two and favor the latter.
 */
static int b43_ac_switch_level(enum b43_ac_bw bw, int elna_gain, int higher,
			       int lower)
{
	static const u8 sensitivity[B43_AC_BW_COUNT] = { 25, 22, 19 };
	int usable = -(lower + sensitivity[bw]);
	int overload = min(-16 - elna_gain, 23 - higher);

	if (bw == B43_AC_BW_20)
		return (usable + overload) >> 1;
	return -((39 * -overload + 26 * -usable) >> 6);
}

/* Index of the ascending threshold next to level, the higher one on a tie */
static int b43_ac_nearest(const u8 *thresholds, int count, int level)
{
	int i, best = 0;

	for (i = 1; i < count; i++) {
		if (abs(level - thresholds[i]) <= abs(level - thresholds[best]))
			best = i;
	}
	return best;
}

/* The narrow-band detector is behind filter 1. Levels are in 0.1 dB. */
static void b43_ac_set_nb_detector(struct b43_wldev *dev, unsigned int core,
				   int level)
{
	static const u8 thresholds[] = { 0, 35, 60, 80, 95, 120, 140, 156 };
	static const struct {
		u8 range, ref;
	} settings[ARRAY_SIZE(thresholds)] = {
		{ 0, 1 }, { 0, 0 }, { 1, 1 }, { 1, 2 },
		{ 1, 0 }, { 1, 3 }, { 2, 1 }, { 2, 0 },
	};
	/* each range has its own reference */
	static const struct {
		u8 shift;
		u16 mask;
	} refs[] = { { 7, 0x0080 }, { 8, 0x0300 }, { 6, 0x0040 } };
	int n = b43_ac_nearest(thresholds, ARRAY_SIZE(thresholds), level + 40);
	int range = settings[n].range;

	b43_ac_phy_field(dev, B43_PHY_AC_CORE(B43_PHY_AC_CLIP_RANGE, core),
			 B43_PHY_AC_CLIP_RANGE_NB, range);
	b43_ac_radio_field(dev, B43_2069_CORE(B43_2069_NB_DET, core),
			   refs[range].mask,
			   settings[n].ref << refs[range].shift);
}

/* The wide-band detector is behind LNA 1. Levels are in 0.1 dB. */
static void b43_ac_set_wb_detector(struct b43_wldev *dev, unsigned int core,
				   bool ghz5, int level)
{
	enum { STEPS = 12 };
	static const u8 low[STEPS] = {
		0, 19, 35, 49, 60, 70, 80, 88, 95, 102, 109, 115
	};
	static const u8 high[2][STEPS] = {
		{ 0, 19, 35, 49, 60, 70, 80, 92, 105, 120, 130, 140 },
		{ 0, 19, 35, 49, 60, 70, 80, 96, 113, 130, 155, 180 },
	};
	const u16 reg = ghz5 ? B43_2069_WB_DET_5G : B43_2069_WB_DET_2G;
	int range, n;

	/* use the middle range if it can do it */
	if (level < -280) {
		range = 0;
		n = b43_ac_nearest(low, STEPS, level + 340);
	} else if (level <= -280 + low[STEPS - 1]) {
		range = 1;
		n = b43_ac_nearest(low, STEPS, level + 280);
	} else {
		range = 2;
		n = b43_ac_nearest(high[ghz5], STEPS, level + 220);
	}

	b43_ac_phy_field(dev, B43_PHY_AC_CORE(B43_PHY_AC_CLIP_RANGE, core),
			 B43_PHY_AC_CLIP_RANGE_WB, range << 2);
	b43_ac_radio_field(dev, B43_2069_CORE(reg, core),
			   B43_2069_WB_DET_LEVEL, (n + 4) << 4);
}

static void b43_ac_set_clip_detectors(struct b43_wldev *dev,
				      const struct b43_ac_channel *ch,
				      unsigned int core, int elna_gain,
				      const struct b43_ac_rx_gain *gains)
{
	const struct b43_ac_rx_stages *st = &dev->phy.ac->rx_stages[core];
	const struct b43_ac_rx_gain *initial = &gains[B43_AC_GAIN_INITIAL];
	int narrow, wide, i;

	narrow = b43_ac_switch_level(ch->bw, elna_gain,
				     gains[B43_AC_GAIN_HIGH].total,
				     gains[B43_AC_GAIN_MEDIUM].total);
	for (i = B43_AC_RX_ELNA; i <= B43_AC_RX_FILTER1; i++)
		narrow += initial->gain[i];
	b43_ac_set_nb_detector(dev, core, 10 * narrow);

	wide = b43_ac_switch_level(ch->bw, elna_gain,
				   gains[B43_AC_GAIN_MEDIUM].total,
				   gains[B43_AC_GAIN_LOW].total);
	wide += elna_gain - (st->gain[B43_AC_RX_LNA1][B43_AC_LNA1_MAX] -
			     initial->gain[B43_AC_RX_LNA1]);
	b43_ac_set_wb_detector(dev, core, ch->ghz5, 10 * wide);
}

void b43_ac_rxgain_setup(struct b43_wldev *dev, const struct b43_ac_channel *ch)
{
	static const u8 targets[B43_AC_GAIN_USES] = {
		[B43_AC_GAIN_INITIAL]	= 69,
		[B43_AC_GAIN_HIGH]	= 48,
		[B43_AC_GAIN_MEDIUM]	= 35,
		[B43_AC_GAIN_LOW]	= 20,
		[B43_AC_GAIN_CLIP2]	= 27,
	};
	struct b43_ac_front_end fe[B43_PHY_AC_CORES];
	struct b43_ac_rx_gain gains[B43_AC_GAIN_USES];
	unsigned int core, use;
	u16 saved = b43_ac_freeze(dev);

	for (core = 0; core < B43_PHY_AC_CORES; core++)
		fe[core] = b43_ac_get_front_end(dev, ch, core);
	b43_ac_setup_stages(dev, ch, fe);

	for (core = 0; core < B43_PHY_AC_CORES; core++) {
		/* the loss in front of the receiver */
		b43_ac_phy_field(dev,
				 B43_PHY_AC_CORE(B43_PHY_AC_SWITCH_LOSS, core),
				 0x7f7f, (fe[core].switch_loss + 2) << 8 | 2);

		for (use = 0; use < B43_AC_GAIN_USES; use++) {
			gains[use] = b43_ac_choose_gain(
					&dev->phy.ac->rx_stages[core],
					ch->ghz5, targets[use]);
			b43_ac_write_gain(dev, core, use, &gains[use]);
		}
		b43_ac_set_clip_detectors(dev, ch, core, fe[core].elna_gain,
					  gains);
	}

	b43_ac_unfreeze(dev, saved);
}
