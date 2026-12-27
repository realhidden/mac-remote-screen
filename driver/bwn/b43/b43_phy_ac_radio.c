// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * Broadcom B43 wireless driver
 * IEEE 802.11ac AC-PHY: the 2069 radio
 *
 * Power, calibration against on-chip and external references, and the
 * synthesizer.
 */

#include "b43.h"
#include "phy_ac.h"

#define B43_2069_ADC_TRIM_A		0x043
#define B43_2069_DACBUF_CTL		0x11d
#define  B43_2069_DACBUF_CTL_HOLD	0x0004	/* Not while calibrating */
#define B43_2069_DAC_CLOCK		0x11c
#define  B43_2069_DAC_CLOCK_INVERT	0x1000
#define B43_2069_ADC_CAL_RESET		0x121
#define  B43_2069_ADC_CAL_RESET_N	0x1000
#define B43_2069_ADC_CAL_CTL		0x122
#define  B43_2069_ADC_CAL_CTL_RUN	0x000f
#define B43_2069_ADC_TRIM_B		0x126
#define  B43_2069_ADC_TRIM_MASK		0x001f
#define B43_2069_ADC_CODE_OVR(n)	(0x127 + (n))	/* n = 1-14 */
#define B43_2069_ADC_CODE(n)		(0x135 + (n))
#define  B43_2069_ADC_CODES		14
#define B43_2069_ADC_CAL_STATUS		0x144
#define  B43_2069_ADC_CAL_STATUS_DONE	0x0003
#define B43_2069_ADC_CODE_OVR_EN	0x15f
#define  B43_2069_ADC_CODE_OVR_EN_ALL	0x0030
#define B43_2069_DACBUF_CAL		0x171
#define  B43_2069_DACBUF_CAL_RUN	0x2000

#define B43_2069_RCAL			0x40b	/* External resistor */
#define  B43_2069_RCAL_RUN		0x0001
#define  B43_2069_RCAL_DONE		0x0008
#define  B43_2069_RCAL_VALUE		0x01f0
#define B43_2069_RESET			0x40c
#define  B43_2069_RESET_N		0x0010
#define B43_2069_RCCAL_CTL		0x410	/* RC time constants */
#define  B43_2069_RCCAL_CTL_POWER	0x0001
#define  B43_2069_RCCAL_CTL_SOURCE	0x1018
#define B43_2069_RCCAL_CFG		0x411
#define  B43_2069_RCCAL_CFG_START	0x0001
#define  B43_2069_RCCAL_CFG_MODE	0xff00
#define B43_2069_RCCAL_REF		0x412
#define B43_2069_RCCAL_STATUS		0x413
#define  B43_2069_RCCAL_STATUS_DONE	0x0010
#define B43_2069_RCCAL_COUNT0		0x414
#define B43_2069_RCCAL_COUNT1		0x415
#define B43_2069_RCCAL_CODES		0x416
#define B43_2069_RCAL_RES		0x548
#define  B43_2069_RCAL_RES_CONNECT	0x0001

#define B43_2069_SYNTH_CAL_RESET	0x8d0
#define  B43_2069_SYNTH_CAL_RESET_N	0x0001
#define B43_2069_VCO_CAL		0x8dc
#define  B43_2069_VCO_CAL_START		0x2000
#define B43_2069_VCO_CAL_CFG		0x8e5
#define  B43_2069_VCO_CAL_CFG_MANUAL	0x4000
#define B43_2069_VCO_RESET		0x8e8
#define  B43_2069_VCO_RESET_N		0x0040
#define B43_2069_CAL_CLOCK		0x8ea
#define  B43_2069_CAL_CLOCK_RCCAL_ADC	0x0080
#define  B43_2069_CAL_CLOCK_RCAL	0x00c0
#define B43_2069_CAL_CLOCK_DIV		0x8ed
#define B43_2069_VCO_STATUS		0x90b
#define  B43_2069_VCO_STATUS_DONE	0x0100
#define B43_2069_SYNTH_OVR1		0x96b
#define B43_2069_SYNTH_OVR2		0x96c

/* What the radio values of a tuning row are for, in the row's order */
static const u16 b43_ac_tuning_regs[B43_AC_TUNING_RADIO_REGS] = {
	0x8e0, 0x8e1, 0x8dd, 0x8dc, 0x8e6, 0x8e7, 0x8c4, 0x8c5, 0x8e5, 0x8eb,
	0x8d6, 0x113, 0x8db, 0x8da, 0x8d7, 0x885, 0x886, 0x887, 0x8d9, 0x8d8,
	0x8c9, 0x8ca, 0x8cc, 0x8c7, 0x8c8, 0x892, 0x894, 0x895, 0x896, 0x897,
	0x899, 0x89a, 0x89b, 0x89c, 0x112, 0x629, 0x65b, 0x65e, 0x668, 0x11a,
	0x11b, 0x719, 0x630, 0x65c, 0x662, 0x66d, 0x893, 0x145, 0x146, 0x723,
};

static void b43_ac_radio_apply(struct b43_wldev *dev,
			       const struct b43_ac_field *f, unsigned int count)
{
	for (; count--; f++)
		b43_ac_radio_field(dev, f->reg, f->mask, f->val);
}

static void b43_ac_radio_field_all(struct b43_wldev *dev, u16 reg, u16 mask,
				   u16 val)
{
	unsigned int core;

	for (core = 0; core < B43_PHY_AC_CORES; core++)
		b43_ac_radio_field(dev, B43_2069_CORE(reg, core), mask, val);
}

/*
 * Wait for all of the bits. It looks only after the first delay: right after
 * a start the done bit of the previous run may still be there.
 */
static bool b43_ac_radio_wait_set(struct b43_wldev *dev, u16 reg, u16 bits,
				  unsigned int delay)
{
	int i;

	for (i = 0; i < 100; i++) {
		udelay(delay);
		if ((b43_radio_read(dev, reg) & bits) == bits)
			return true;
	}
	return false;
}

/**************************************************
 * Power
 **************************************************/

/* Start-up values, for radio revisions that have some */
static void b43_ac_radio_load_defaults(struct b43_wldev *dev)
{
	const struct b43_ac_data *data = dev->phy.ac->data;
	enum b43_ac_data_id id;
	const u16 *pair;
	u32 i;

	switch (dev->phy.radio_rev) {
	case 3:
		id = B43_AC_DATA_RADIO_INIT_R3;
		break;
	case 4:
	case 8:
		id = B43_AC_DATA_RADIO_INIT_R4;
		break;
	default:
		return;
	}
	if (!data)
		return;

	pair = data->table[id];
	for (i = 0; i < data->count[id]; i += 2)
		b43_radio_write(dev, pair[i], pair[i + 1]);

	/* the host, not the radio's own logic, controls the synthesizer */
	b43_radio_set(dev, B43_2069_SYNTH_OVR1, 0xd804);
	b43_radio_set(dev, B43_2069_SYNTH_OVR2, 0x0800);
}

/* The shared parts of the radio are controlled by core 0's registers. */
void b43_ac_radio_power_on(struct b43_wldev *dev)
{
	u16 cmd = b43_phy_read(dev, B43_PHY_AC_RFCTL_CMD) & 0xfc38;
	u16 tx = b43_phy_read(dev, B43_PHY_AC_TX_OVR);

	/* everything off, under manual control */
	b43_phy_write(dev, 0x415, 0);
	b43_phy_write(dev, 0x40e, 0);
	b43_phy_write(dev, 0x40c, 0x2000);
	b43_phy_write(dev, B43_PHY_AC_RFCTL_CMD, cmd);
	b43_phy_write(dev, B43_PHY_AC_SYNTH_OVR, 0);
	b43_phy_write(dev, B43_PHY_AC_SYNTH_OVR_EN,
		      B43_PHY_AC_SYNTH_OVR_POWER | B43_PHY_AC_SYNTH_OVR_RESETS);
	b43_phy_write(dev, B43_PHY_AC_TX_OVR, tx & 0x7e7f);
	b43_phy_set(dev, B43_PHY_AC_TX_OVR_EN, B43_PHY_AC_TX_OVR_LO_RESET |
					       B43_PHY_AC_TX_OVR_LO_POWER);

	b43_phy_write(dev, B43_PHY_AC_RFCTL_CMD,
		      cmd | B43_PHY_AC_RFCTL_CMD_REGRST);
	udelay(1);
	b43_phy_write(dev, B43_PHY_AC_RFCTL_CMD, cmd);

	b43_ac_radio_load_defaults(dev);

	b43_ac_radio_clear(dev, B43_2069_RESET, B43_2069_RESET_N);
	b43_phy_write(dev, B43_PHY_AC_RFCTL_CMD,
		      cmd | B43_PHY_AC_RFCTL_CMD_POWER |
		      B43_PHY_AC_RFCTL_CMD_RESET);
	udelay(100);
	b43_radio_set(dev, B43_2069_RESET, B43_2069_RESET_N);

	/* synthesizer and LO generator: power first, then out of reset */
	b43_phy_write(dev, B43_PHY_AC_SYNTH_OVR,
		      B43_PHY_AC_SYNTH_OVR_POWER | B43_PHY_AC_SYNTH_OVR_RESETS);
	b43_phy_write(dev, B43_PHY_AC_RFCTL_CMD,
		      cmd | B43_PHY_AC_RFCTL_CMD_POWER);
	b43_phy_write(dev, B43_PHY_AC_TX_OVR, tx | B43_PHY_AC_TX_OVR_LO_POWER |
					      B43_PHY_AC_TX_OVR_LO_RESET);
	udelay(100);
	b43_phy_write(dev, B43_PHY_AC_SYNTH_OVR, B43_PHY_AC_SYNTH_OVR_POWER);
	b43_phy_write(dev, B43_PHY_AC_TX_OVR,
		      tx & (u16)~B43_PHY_AC_TX_OVR_LO_RESET);
}

void b43_ac_radio_power_off(struct b43_wldev *dev)
{
	/* converters */
	b43_phy_write(dev, B43_PHY_AC_AFE_OVR1, 0);
	b43_phy_write(dev, B43_PHY_AC_AFE_OVR2, 0);
	b43_phy_write(dev, B43_PHY_AC_AFE_OVR_EN, 0x1fff);
	/* receiver */
	b43_phy_write(dev, B43_PHY_AC_RX_OVR, 0x0040);
	b43_phy_write(dev, B43_PHY_AC_RX_OVR_EN, 0xffbf);
	/* transmitter */
	b43_phy_write(dev, B43_PHY_AC_TX_OVR, 0);
	b43_phy_write(dev, B43_PHY_AC_TX_OVR_EN, 0x03ff);

	b43_ac_phy_clear(dev, B43_PHY_AC_RFCTL_CMD, B43_PHY_AC_RFCTL_CMD_POWER);
	b43_phy_write(dev, B43_PHY_AC_SYNTH_OVR, 0);
	b43_phy_write(dev, B43_PHY_AC_SYNTH_OVR_EN, 0x0001);
}

/**************************************************
 * Calibration after power-on
 **************************************************/

/*
 * The radio trims its bias currents against an external resistor. It keeps
 * and uses the result itself.
 */
static void b43_ac_radio_calibrate_r(struct b43_wldev *dev)
{
	u16 result;

	b43_radio_set(dev, B43_2069_CAL_CLOCK, B43_2069_CAL_CLOCK_RCAL);
	b43_ac_radio_clear(dev, B43_2069_CAL_CLOCK_DIV, 0x1e00);

	b43_radio_set(dev, B43_2069_RCAL_RES, B43_2069_RCAL_RES_CONNECT);
	b43_radio_write(dev, 0x549, 0);
	b43_radio_write(dev, 0x54a, 0);
	b43_radio_write(dev, 0x54b, 0);
	b43_radio_write(dev, 0x54c, 0);

	b43_ac_radio_clear(dev, B43_2069_RCAL, B43_2069_RCAL_RUN);
	udelay(1);
	b43_radio_set(dev, B43_2069_RCAL, B43_2069_RCAL_RUN);

	if (!b43_ac_radio_wait_set(dev, B43_2069_RCAL, B43_2069_RCAL_DONE, 10))
		b43err(dev->wl, "Radio resistor calibration timeout\n");
	result = b43_radio_read(dev, B43_2069_RCAL) & B43_2069_RCAL_VALUE;
	b43dbg(dev->wl, "Radio resistor calibration: %u\n", result >> 5);

	b43_ac_radio_clear(dev, B43_2069_RCAL_RES, B43_2069_RCAL_RES_CONNECT);
	b43_ac_radio_clear(dev, B43_2069_CAL_CLOCK, B43_2069_CAL_CLOCK_RCAL);
	b43_ac_radio_clear(dev, B43_2069_RCAL, B43_2069_RCAL_RUN);
}

/* One measurement of the RC engine; false if it did not finish */
static bool b43_ac_radio_rc_measure(struct b43_wldev *dev)
{
	bool done;

	/* the engine needs a power cycle before each run */
	b43_ac_radio_clear(dev, B43_2069_RCCAL_CTL, B43_2069_RCCAL_CTL_POWER);
	udelay(1);
	b43_radio_set(dev, B43_2069_RCCAL_CTL, B43_2069_RCCAL_CTL_POWER);
	udelay(35);

	b43_radio_set(dev, B43_2069_RCCAL_CFG, B43_2069_RCCAL_CFG_START);
	done = b43_ac_radio_wait_set(dev, B43_2069_RCCAL_STATUS,
				     B43_2069_RCCAL_STATUS_DONE, 100);
	b43_ac_radio_clear(dev, B43_2069_RCCAL_CFG, B43_2069_RCCAL_CFG_START);

	if (!done)
		b43err(dev->wl, "Radio RC calibration timeout\n");
	return done;
}

enum b43_ac_rc_pass {
	B43_AC_RC_FILTERS,
	B43_AC_RC_ADC,
	B43_AC_RC_DACBUF,
	B43_AC_RC_PASSES
};

static void b43_ac_radio_rc_result(struct b43_wldev *dev,
				   enum b43_ac_rc_pass pass)
{
	struct b43_phy_ac *ac = dev->phy.ac;
	u16 count, codes;

	if (pass == B43_AC_RC_FILTERS) {
		count = b43_radio_read(dev, B43_2069_RCCAL_COUNT1);
		count -= b43_radio_read(dev, B43_2069_RCCAL_COUNT0);
		ac->rc_filter = (193 * count) >> 8;
		return;
	}

	/* one code for the ADC in the low five bits, one for the DAC above */
	codes = b43_radio_read(dev, B43_2069_RCCAL_CODES);
	if (pass == B43_AC_RC_ADC) {
		b43_ac_radio_field_all(dev, B43_2069_ADC_TRIM_A,
				       B43_2069_ADC_TRIM_MASK, codes & 0x1f);
		b43_ac_radio_field_all(dev, B43_2069_ADC_TRIM_B,
				       B43_2069_ADC_TRIM_MASK, codes & 0x1f);
	} else {
		ac->rc_dacbuf = (codes >> 5) & 0x1f;
		b43_ac_radio_field_all(dev, B43_2069_DACBUF_CAL,
				       B43_2069_DACBUF_CAL_RUN, 0);
	}
}

/*
 * RC time constants vary from chip to chip; measure them to trim the filters,
 * the ADC and the DAC buffer. A measurement that times out has no usable
 * result and leaves the trims alone.
 */
static void b43_ac_radio_calibrate_rc(struct b43_wldev *dev)
{
	static const struct {
		u16 source, mode, ref;
	} setup[B43_AC_RC_PASSES] = {
		[B43_AC_RC_FILTERS]	= { 0x1000, 0x1c00, 0x14a },
		[B43_AC_RC_ADC]		= { 0x0010, 0x7000, 0x101 },
		[B43_AC_RC_DACBUF]	= { 0x0008, 0x4000, 0x11a },
	};
	int pass;

	b43_radio_set(dev, B43_2069_CAL_CLOCK, B43_2069_CAL_CLOCK_RCCAL_ADC);
	b43_ac_radio_field(dev, B43_2069_CAL_CLOCK_DIV, 0x0600, 0x0400);

	for (pass = 0; pass < B43_AC_RC_PASSES; pass++) {
		b43_ac_radio_field(dev, B43_2069_RCCAL_CTL,
				   B43_2069_RCCAL_CTL_SOURCE,
				   setup[pass].source);
		b43_ac_radio_field(dev, B43_2069_RCCAL_CFG,
				   B43_2069_RCCAL_CFG_MODE, setup[pass].mode);
		b43_radio_write(dev, B43_2069_RCCAL_REF, setup[pass].ref);
		if (pass == B43_AC_RC_DACBUF) {
			b43_ac_radio_field_all(dev, B43_2069_DACBUF_CTL,
					       B43_2069_DACBUF_CTL_HOLD, 0);
			b43_ac_radio_field_all(dev, B43_2069_DACBUF_CAL,
					       B43_2069_DACBUF_CAL_RUN,
					       B43_2069_DACBUF_CAL_RUN);
		}

		if (b43_ac_radio_rc_measure(dev))
			b43_ac_radio_rc_result(dev, pass);
		b43_ac_radio_clear(dev, B43_2069_RCCAL_CTL,
				   B43_2069_RCCAL_CTL_POWER);
	}

	b43_ac_radio_clear(dev, B43_2069_CAL_CLOCK,
			   B43_2069_CAL_CLOCK_RCCAL_ADC);
}

void b43_ac_radio_calibrate(struct b43_wldev *dev)
{
	b43_ac_radio_calibrate_r(dev);
	b43_ac_radio_calibrate_rc(dev);
}

/**************************************************
 * Tuning
 **************************************************/

/* Corrections on top of the tuning table */
static void b43_ac_radio_fix_tuning(struct b43_wldev *dev,
				    const struct b43_ac_channel *ch)
{
	/* unequal ADC clock settings keep the clocks' spurs apart */
	static const struct b43_ac_field rev3[] = {
		{ 0x323, 0xffff, 0x03e9 },
		{ 0x523, 0xffff, 0x03e9 },
		{ 0x892, 0xff00, 0xa000 },
	};
	static const struct b43_ac_field rev4[] = {
		{ 0x723, 0xffff, 0x83e0 },
	};
	/* a spur 500 kHz off the center */
	static const struct b43_ac_field channel4[] = {
		{ 0x8d6, 0xffff, 0x0ce4 },
		{ 0x8ec, 0x0070, 0x0050 },
	};
	/* narrower loop filter */
	static const struct b43_ac_field band5g[] = {
		{ 0x8c9, 0xffff, 0x0002 },
		{ 0x8ca, 0xffff, 0x0002 },
		{ 0x8cc, 0xffff, 0xff02 },
		{ 0x8c7, 0xffff, 0xffff },
		{ 0x8c8, 0xffff, 0xffff },
	};

	if (dev->phy.radio_rev == 3)
		b43_ac_radio_apply(dev, rev3, ARRAY_SIZE(rev3));
	else
		b43_ac_radio_apply(dev, rev4, ARRAY_SIZE(rev4));
	if (ch->tuning->channel == 4)
		b43_ac_radio_apply(dev, channel4, ARRAY_SIZE(channel4));
	if (ch->ghz5)
		b43_ac_radio_apply(dev, band5g, ARRAY_SIZE(band5g));

	b43_ac_radio_field(dev, 0x645, 0x7000, 0x7000);
	b43_ac_radio_field_all(dev, B43_2069_DAC_CLOCK,
			       B43_2069_DAC_CLOCK_INVERT,
			       B43_2069_DAC_CLOCK_INVERT);
}

/*
 * Program the synthesizer and start its VCO calibration, which runs on its
 * own; b43_ac_radio_wait_vco() waits for it.
 */
void b43_ac_radio_tune(struct b43_wldev *dev, const struct b43_ac_channel *ch,
		       bool reset_lo)
{
	int i;

	if (reset_lo) {
		b43_phy_set(dev, B43_PHY_AC_TX_OVR, B43_PHY_AC_TX_OVR_LO_RESET);
		udelay(1);
		b43_ac_phy_clear(dev, B43_PHY_AC_TX_OVR,
				 B43_PHY_AC_TX_OVR_LO_RESET);
	}

	for (i = 0; i < B43_AC_TUNING_RADIO_REGS; i++)
		b43_radio_write(dev, b43_ac_tuning_regs[i],
				ch->tuning->radio[i]);
	b43_ac_radio_fix_tuning(dev, ch);

	b43_ac_radio_clear(dev, B43_2069_VCO_CAL_CFG,
			   B43_2069_VCO_CAL_CFG_MANUAL);
	b43_ac_radio_clear(dev, B43_2069_SYNTH_CAL_RESET,
			   B43_2069_SYNTH_CAL_RESET_N);
	b43_ac_radio_clear(dev, B43_2069_VCO_RESET, B43_2069_VCO_RESET_N);
	b43_ac_radio_clear(dev, B43_2069_VCO_CAL, B43_2069_VCO_CAL_START);
	udelay(10);
	b43_radio_set(dev, B43_2069_SYNTH_CAL_RESET,
		      B43_2069_SYNTH_CAL_RESET_N);
	b43_radio_set(dev, B43_2069_VCO_RESET, B43_2069_VCO_RESET_N);
	udelay(1);
	b43_radio_set(dev, B43_2069_VCO_CAL, B43_2069_VCO_CAL_START);
}

void b43_ac_radio_wait_vco(struct b43_wldev *dev)
{
	if (!b43_ac_radio_wait_set(dev, B43_2069_VCO_STATUS,
				   B43_2069_VCO_STATUS_DONE, 10))
		b43err(dev->wl, "Radio VCO calibration timeout\n");
}

/* Revision 3 measures the ADC codes inverted: feed back the complement. */
static void b43_ac_radio_invert_adc_codes(struct b43_wldev *dev)
{
	unsigned int core, n;
	u16 code;

	b43_ac_radio_field_all(dev, B43_2069_ADC_CODE_OVR_EN,
			       B43_2069_ADC_CODE_OVR_EN_ALL,
			       B43_2069_ADC_CODE_OVR_EN_ALL);
	for (core = 0; core < B43_PHY_AC_CORES; core++) {
		for (n = 1; n <= B43_2069_ADC_CODES; n++) {
			code = b43_radio_read(dev,
				B43_2069_CORE(B43_2069_ADC_CODE(n), core));
			b43_radio_write(dev,
				B43_2069_CORE(B43_2069_ADC_CODE_OVR(n), core),
				(u16)~code);
		}
	}
}

/* The ADCs need a calibration whenever their clock, the bandwidth, changes. */
void b43_ac_radio_adc_cal(struct b43_wldev *dev)
{
	struct b43_ac_afe_state afe[B43_PHY_AC_CORES];
	unsigned int core;
	u16 ctl;

	b43_radio_set(dev, B43_2069_CAL_CLOCK, B43_2069_CAL_CLOCK_RCCAL_ADC);

	for (core = 0; core < B43_PHY_AC_CORES; core++)
		b43_ac_afe_save(dev, core, &afe[core]);
	b43_ac_phy_field_all(dev, B43_PHY_AC_AFE_OVR1, B43_PHY_AC_AFE_OVR1_ADC,
			     B43_PHY_AC_AFE_OVR1_ADC);
	b43_ac_phy_field_all(dev, B43_PHY_AC_AFE_OVR_EN,
			     B43_PHY_AC_AFE_OVR_EN_ADC,
			     B43_PHY_AC_AFE_OVR_EN_ADC);
	b43_ac_radio_field_all(dev, B43_2069_ADC_CAL_RESET,
			       B43_2069_ADC_CAL_RESET_N, 0);
	udelay(100);

	for (core = 0; core < B43_PHY_AC_CORES; core++) {
		u16 ctl_reg = B43_2069_CORE(B43_2069_ADC_CAL_CTL, core);

		b43_radio_set(dev, B43_2069_CORE(B43_2069_ADC_CAL_RESET, core),
			      B43_2069_ADC_CAL_RESET_N);
		ctl = b43_radio_read(dev, ctl_reg);
		b43_radio_write(dev, ctl_reg, ctl | B43_2069_ADC_CAL_CTL_RUN);
		if (!b43_ac_radio_wait_set(dev,
				B43_2069_CORE(B43_2069_ADC_CAL_STATUS, core),
				B43_2069_ADC_CAL_STATUS_DONE, 10))
			b43err(dev->wl, "Core %u ADC calibration timeout\n",
			       core);
		b43_radio_write(dev, ctl_reg,
				ctl & (u16)~B43_2069_ADC_CAL_CTL_RUN);
		b43_ac_afe_restore(dev, core, &afe[core]);
	}

	if (dev->phy.radio_rev == 3)
		b43_ac_radio_invert_adc_codes(dev);

	b43_ac_radio_clear(dev, B43_2069_CAL_CLOCK,
			   B43_2069_CAL_CLOCK_RCCAL_ADC);
}
