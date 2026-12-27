// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * Broadcom B43 wireless driver
 * IEEE 802.11ac AC-PHY: noise floor and carrier sense threshold
 *
 * The carrier sense threshold follows the noise the receiver measures while
 * it is off the air.
 */

#include "b43.h"
#include "main.h"
#include "phy_ac.h"
#include "bwn_b43_priv.h"

#define B43_AC_CRS_STEPS		15
#define B43_AC_CRS_DEFAULT		0x36	/* For the knob */

/* Samples per measurement: 2^10 */
#define B43_AC_NOISE_SAMPLES_LOG2	10
/* A change of the average that is worth new thresholds, dB */
#define B43_AC_NOISE_STEP		3

/**************************************************
 * Thresholds
 **************************************************/

/* Cores 1 and 2 are programmed as signed offsets from core 0's threshold. */
static void b43_ac_crs_write(struct b43_wldev *dev, u8 threshold, s8 offset1,
			     s8 offset2)
{
	int i;

	for (i = 0; i < 8; i++)
		b43_ac_phy_field(dev, B43_PHY_AC_CRS_THRESH(i), 0x00ff,
				 threshold);
	for (i = 0; i < 4; i++) {
		const u16 reg = B43_PHY_AC_CRS_OFFSET(i);

		b43_phy_write(dev, B43_PHY_AC_CORE(reg, 1),
			      (u8)offset1 << 8 | (u8)offset1);
		b43_phy_write(dev, B43_PHY_AC_CORE(reg, 2),
			      (u8)offset2 << 8 | (u8)offset2);
	}
}

/*
 * Set the thresholds for the cores' noise levels.
 *
 * XXX The levels are what the ADCs see, and at least 31 on the estimator's
 * scale. With the bias below they all end up at the top of the table, so the
 * threshold is the least sensitive one whatever the noise is.
 */
static void b43_ac_crs_set(struct b43_wldev *dev, enum b43_ac_bw bw,
			   const u8 *level)
{
	static const u8 thresholds[B43_AC_BW_COUNT][B43_AC_CRS_STEPS] = {
		{ 0x2d, 0x30, 0x33, 0x35, 0x36, 0x39, 0x3c, 0x3f,
		  0x42, 0x44, 0x46, 0x48, 0x4b, 0x4e, 0x50 },
		{ 0x2c, 0x2e, 0x30, 0x32, 0x34, 0x36, 0x38, 0x3a,
		  0x3c, 0x3f, 0x42, 0x45, 0x47, 0x4a, 0x4c },
		{ 0x2d, 0x2f, 0x31, 0x33, 0x35, 0x36, 0x37, 0x39,
		  0x3a, 0x3b, 0x3c, 0x3d, 0x3f, 0x41, 0x43 },
	};
	static const u8 bias[B43_AC_BW_COUNT] = { 34, 33, 30 };
	u8 crs[B43_PHY_AC_CORES];
	unsigned int core;

	for (core = 0; core < B43_PHY_AC_CORES; core++)
		crs[core] = thresholds[bw][min(level[core] + bias[bw],
					       B43_AC_CRS_STEPS - 1)];
	b43_ac_crs_write(dev, crs[0], crs[1] - crs[0], crs[2] - crs[0]);
}

/**************************************************
 * Measurement
 **************************************************/

/* Switch the ADCs on by hand for a moment, so that they settle */
static void b43_ac_settle_adcs(struct b43_wldev *dev)
{
	struct b43_ac_afe_state afe[B43_PHY_AC_CORES];
	unsigned int core;

	for (core = 0; core < B43_PHY_AC_CORES; core++)
		b43_ac_afe_save(dev, core, &afe[core]);
	b43_ac_phy_field_all(dev, B43_PHY_AC_AFE_OVR1, B43_PHY_AC_AFE_OVR1_ADC,
			     B43_PHY_AC_AFE_OVR1_ADC);
	b43_ac_phy_field_all(dev, B43_PHY_AC_AFE_OVR2, B43_PHY_AC_AFE_OVR2_ADC,
			     B43_PHY_AC_AFE_OVR2_ADC);
	b43_ac_phy_field_all(dev, B43_PHY_AC_AFE_OVR_EN,
			     B43_PHY_AC_AFE_OVR_EN_ADC |
			     B43_PHY_AC_AFE_OVR_EN_ADC2,
			     B43_PHY_AC_AFE_OVR_EN_ADC |
			     B43_PHY_AC_AFE_OVR_EN_ADC2);
	udelay(1);
	for (core = 0; core < B43_PHY_AC_CORES; core++)
		b43_ac_afe_restore(dev, core, &afe[core]);
	udelay(1);
}

/* 10 * log10 of the accumulated power, within a dB or so */
static u8 b43_ac_power_to_db(u32 power)
{
	u32 mean = power >> B43_AC_NOISE_SAMPLES_LOG2;
	int db = 31;		/* the samples' share */
	int top;

	if (mean < 2)
		return db;
	/* 3 dB per octave, and 2 for the upper half of one */
	top = fls(mean) - 1;
	return db + 3 * top + 2 * ((mean >> (top - 1)) & 1);
}

static u32 b43_ac_read_accumulator(struct b43_wldev *dev, u16 lo, u16 hi,
				   unsigned int core)
{
	u32 high = b43_phy_read(dev, B43_PHY_AC_CORE(hi, core));

	return high << 16 | b43_phy_read(dev, B43_PHY_AC_CORE(lo, core));
}

/* Measure the power at each core's ADCs; false if that did not work */
static bool b43_ac_measure_noise(struct b43_wldev *dev, u8 *level)
{
	unsigned int core;
	u32 power;

	b43_ac_settle_adcs(dev);

	b43_phy_write(dev, B43_PHY_AC_IQEST_SAMPLES,
		      1 << B43_AC_NOISE_SAMPLES_LOG2);
	b43_ac_phy_field(dev, B43_PHY_AC_IQEST_WAIT, 0x00ff, 0x0020);
	b43_ac_phy_clear(dev, B43_PHY_AC_IQEST_CMD, B43_PHY_AC_IQEST_CMD_MODE);
	b43_phy_set(dev, B43_PHY_AC_IQEST_CMD, B43_PHY_AC_IQEST_CMD_START);
	if (!b43_ac_phy_wait_clear(dev, B43_PHY_AC_IQEST_CMD,
				   B43_PHY_AC_IQEST_CMD_START, 1000)) {
		b43err(dev->wl, "Noise measurement timeout\n");
		return false;
	}

	for (core = 0; core < B43_PHY_AC_CORES; core++) {
		power = b43_ac_read_accumulator(dev, B43_PHY_AC_IQEST_I_LO,
						B43_PHY_AC_IQEST_I_HI, core);
		power += b43_ac_read_accumulator(dev, B43_PHY_AC_IQEST_Q_LO,
						 B43_PHY_AC_IQEST_Q_HI, core);
		level[core] = b43_ac_power_to_db(power);
	}
	return true;
}

/* Average of the ring's filled slots, for each core */
static void b43_ac_noise_average(const struct b43_ac_noise *noise, u8 *average)
{
	unsigned int core, i, sum;

	for (core = 0; core < B43_PHY_AC_CORES; core++) {
		sum = 0;
		for (i = 0; i < noise->filled; i++)
			sum += noise->level[i][core];
		average[core] = sum / noise->filled;
	}
}

/*
 * Measure a few times and adjust the thresholds. The first result on a new
 * channel always counts, later ones only if the noise changed.
 */
void b43_ac_noise_track(struct b43_wldev *dev, enum b43_ac_bw bw)
{
	struct b43_ac_noise *noise = &dev->phy.ac->noise;
	u8 average[B43_PHY_AC_CORES];
	bool due = true;
	unsigned int core;
	int i;

	for (i = 0; i < 4; i++) {
		bool changed = due;

		if (!b43_ac_measure_noise(dev, noise->level[noise->next]))
			continue;
		noise->next = (noise->next + 1) % B43_AC_NOISE_HISTORY;
		if (noise->filled < B43_AC_NOISE_HISTORY)
			noise->filled++;
		b43_ac_noise_average(noise, average);

		for (core = 0; core < B43_PHY_AC_CORES; core++) {
			if (!due && abs(average[core] - noise->used[core]) <
				    B43_AC_NOISE_STEP)
				continue;
			noise->used[core] = average[core];
			changed = true;
		}
		if (changed)
			b43_ac_crs_set(dev, bw, average);
		due = false;
	}
}

/* Start with the least sensitive setting until there is a measurement. */
void b43_ac_noise_init(struct b43_wldev *dev, enum b43_ac_bw bw)
{
	static const u8 loud[B43_PHY_AC_CORES] = {
		B43_AC_CRS_STEPS, B43_AC_CRS_STEPS, B43_AC_CRS_STEPS
	};

	memset(&dev->phy.ac->noise, 0, sizeof(dev->phy.ac->noise));
	b43_ac_crs_set(dev, bw, loud);
}

/* Knob: force a threshold, until the next channel change; 0 is the default */
void bwn_b43_crs_apply(struct bwn_b43 *b, uint8_t val)
{
	struct b43_wldev *dev = &b->dev;

	if (!b43_ac_running(dev))
		return;
	b43_mac_suspend(dev);
	b43_ac_crs_write(dev, val ? val : B43_AC_CRS_DEFAULT, val, val);
	b43_mac_enable(dev);
}
