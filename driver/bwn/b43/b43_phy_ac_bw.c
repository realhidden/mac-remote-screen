// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * Broadcom B43 wireless driver
 * IEEE 802.11ac AC-PHY: what depends on the channel's bandwidth and frequency
 */

#include "b43.h"
#include "phy_ac.h"

/* The bits in mask take the value for the bandwidth. */
struct b43_ac_bw_field {
	u16 reg, mask;
	u16 val[B43_AC_BW_COUNT];
};

static const struct b43_ac_bw_field b43_ac_bw_fields[] = {
	{ 0x076, 0x0007, { 0x0001, 0x0002, 0x0003 } },
	{ B43_PHY_AC_CLASSCTL, 0x0800, { 0x0800, 0x0000, 0x0000 } },
	{ B43_PHY_AC_SUBBAND, B43_PHY_AC_SUBBAND_UPPER,
	  { B43_PHY_AC_SUBBAND_UPPER, 0x0000, 0x0000 } },
	{ 0x1b5, 0x00ff, { 0x0097, 0x008b, 0x0097 } },
	{ 0x312, 0x00ff, { 0x0013, 0x0013, 0x0009 } },
	{ 0x313, 0xff00, { 0x1300, 0x1300, 0x0900 } },
	/* digital channel filter */
	{ 0x180, 0x001f, { 0x0015, 0x000b, 0x0005 } },
	{ 0x181, 0x07ff, { 0x0146, 0x0181, 0x017a } },
	{ 0x182, 0x07ff, { 0x0088, 0x005a, 0x009e } },
	{ 0x183, 0x07ff, { 0x0146, 0x0181, 0x017a } },
	{ 0x184, 0x07ff, { 0x076e, 0x0793, 0x07ca } },
	{ 0x185, 0x07ff, { 0x01a8, 0x01b7, 0x01b2 } },
	{ 0x186, 0x07ff, { 0x00a3, 0x00c1, 0x00bd } },
	{ 0x187, 0x07ff, { 0x00f4, 0x0102, 0x0114 } },
	{ 0x188, 0x07ff, { 0x00a3, 0x00c1, 0x00bd } },
	{ 0x189, 0x07ff, { 0x0684, 0x06c0, 0x06d6 } },
	{ 0x18a, 0x07ff, { 0x00ad, 0x00a9, 0x00a2 } },
	{ 0x18b, 0x07ff, { 0x00e5, 0x0162, 0x016c } },
	{ 0x18c, 0x07ff, { 0x0068, 0x0042, 0x006f } },
	{ 0x18d, 0x07ff, { 0x00e5, 0x0162, 0x016c } },
	{ 0x18e, 0x07ff, { 0x06be, 0x075c, 0x0793 } },
	{ 0x18f, 0x07ff, { 0x019e, 0x01b3, 0x01b2 } },
	{ 0x190, 0x07ff, { 0x0073, 0x00b1, 0x00b6 } },
	{ 0x191, 0x07ff, { 0x00b2, 0x00ed, 0x00ff } },
	{ 0x192, 0x07ff, { 0x0073, 0x00b1, 0x00b6 } },
	{ 0x193, 0x07ff, { 0x05fe, 0x0692, 0x06b4 } },
	{ 0x194, 0x07ff, { 0x00cc, 0x00af, 0x00a8 } },
	{ 0x197, 0xffff, { 0x0014, 0x001e, 0x001e } },
	{ 0x198, 0xffff, { 0x0010, 0x0014, 0x0014 } },
};

static const struct b43_ac_bw_field b43_ac_bw_fields_5g[] = {
	{ 0x250, 0x00ff, { 0x0019, 0x0032, 0x0032 } },
	{ 0x261, 0x0fff, { 0x0014, 0x0028, 0x0028 } },
	{ 0x262, 0x0fff, { 200, 400, 400 } },
	{ 0x263, 0x0fff, { 0x0019, 0x0032, 0x0032 } },
};

static const struct b43_ac_bw_field b43_ac_bw_fields_core[] = {
	{ 0x6ed, 0x00ff, { 0x000a, 0x0014, 0x0014 } },
	{ 0x6ef, 0xffff, { 0x0e0f, 0x161e, 0x2c3c } },
};

void b43_ac_bw_setup(struct b43_wldev *dev, const struct b43_ac_channel *ch)
{
	/* entries 1-3 and 61-63 of the table: for 20 MHz, and wider */
	static const u8 first[2][3] = { { 8, 6, 4 }, { 0, 0, 0 } };
	static const u8 last[2][3] = { { 4, 6, 8 }, { 0, 0, 0 } };
	const bool wide = ch->bw != B43_AC_BW_20;
	const struct b43_ac_bw_field *f;
	u16 saved = b43_ac_freeze(dev);
	int i;

	for (i = 0; i < ARRAY_SIZE(b43_ac_bw_fields); i++) {
		f = &b43_ac_bw_fields[i];
		b43_ac_phy_field(dev, f->reg, f->mask, f->val[ch->bw]);
	}
	for (i = 0; ch->ghz5 && i < ARRAY_SIZE(b43_ac_bw_fields_5g); i++) {
		f = &b43_ac_bw_fields_5g[i];
		b43_ac_phy_field(dev, f->reg, f->mask, f->val[ch->bw]);
	}
	for (i = 0; i < ARRAY_SIZE(b43_ac_bw_fields_core); i++) {
		f = &b43_ac_bw_fields_core[i];
		b43_ac_phy_field_all(dev, f->reg, f->mask, f->val[ch->bw]);
	}

	b43_ac_table_write8(dev, B43_AC_TAB_MODEM4, 0x01, first[wide], 3);
	b43_ac_table_write8(dev, B43_AC_TAB_MODEM4, 0x3d, last[wide], 3);

	b43_ac_phy_field_all(dev, B43_PHY_AC_AFE_OVR2, B43_PHY_AC_AFE_OVR2_ADC,
			     B43_PHY_AC_AFE_OVR2_ADC);
	b43_ac_phy_field_all(dev, B43_PHY_AC_AFE_OVR_EN,
			     B43_PHY_AC_AFE_OVR_EN_ADC2,
			     B43_PHY_AC_AFE_OVR_EN_ADC2);

	b43_ac_seq_set_bandwidth(dev, ch->bw);
	b43_ac_unfreeze(dev, saved);
}

/* The fraction of num / den in 24 bits, rounded to nearest */
static u32 b43_ac_fraction(u32 num, u32 den)
{
	u64 q = ((u64)(num % den) << 24) + den / 2;

	do_div(q, den);
	return q;
}

static void b43_ac_resampler_setup_rx(struct b43_wldev *dev, u16 base,
				      u16 ctl, u32 step, u16 denom)
{
	b43_phy_write(dev, base + B43_PHY_AC_RESAMP_STEP_LO, step & 0xffff);
	b43_phy_write(dev, base + B43_PHY_AC_RESAMP_STEP_HI, step >> 16);
	b43_phy_write(dev, base + B43_PHY_AC_RESAMP_DENOM, denom);
	b43_phy_write(dev, base + B43_PHY_AC_RESAMP_CTL, ctl);
}

/*
 * The converters' clock is derived from the LO and so follows the channel.
 * Resamplers between them and the modem, which runs at a fixed rate, make up
 * for it. Both need the ratio of the rates: freq * rx_num / rx_den towards
 * the modem and tx_num / (tx_den * freq) from it.
 */
void b43_ac_resampler_setup(struct b43_wldev *dev,
			    const struct b43_ac_channel *ch)
{
	static const struct b43_ac_rates {
		u16 rx_num, rx_den, tx_num, tx_den;
	} rates_2g = { 3, 5120, 2560, 3 },
	  rates_5g = { 1, 3840, 1920, 1 },
	  rates_5g_80 = { 1, 2880, 2880, 1 };
	const struct b43_ac_rates *r = !ch->ghz5 ? &rates_2g :
		ch->bw == B43_AC_BW_80 ? &rates_5g_80 : &rates_5g;
	const u32 freq = ch->tuning->freq;
	u32 step;
	u16 ctl;

	/* stop forcing the converters' clock */
	b43_ac_phy_clear(dev, B43_PHY_AC_CLKCTL, 0x0388);
	b43_ac_phy_field_all(dev, B43_PHY_AC_AFE_OVR2,
			     B43_PHY_AC_AFE_OVR2_CLOCK, 0);
	b43_ac_phy_field_all(dev, B43_PHY_AC_AFE_OVR_EN,
			     B43_PHY_AC_AFE_OVR_EN_CLOCK, 0);

	step = b43_ac_fraction(freq * r->rx_num, r->rx_den);
	ctl = (freq * r->rx_num / r->rx_den) << 7 |
	      (ch->bw == B43_AC_BW_80 ? 0x04 : 0x27);
	b43_ac_resampler_setup_rx(dev, B43_PHY_AC_RX_RESAMP, ctl, step,
				  r->rx_den);
	b43_ac_resampler_setup_rx(dev, B43_PHY_AC_LOOP_RESAMP, ctl, step,
				  r->rx_den);

	step = b43_ac_fraction(r->tx_num, r->tx_den * freq);
	b43_phy_write(dev, B43_PHY_AC_BROADCAST(B43_PHY_AC_TX_RESAMP_STEP_LO),
		      step & 0xffff);
	b43_phy_write(dev, B43_PHY_AC_BROADCAST(B43_PHY_AC_TX_RESAMP_STEP_HI),
		      step >> 16);
	b43_phy_write(dev, B43_PHY_AC_BROADCAST(B43_PHY_AC_TX_RESAMP2_STEP_LO),
		      step & 0xffff);
	b43_phy_write(dev, B43_PHY_AC_BROADCAST(B43_PHY_AC_TX_RESAMP2_STEP_HI),
		      step >> 16);
	/* latch the steps by writing this register back */
	b43_phy_write(dev, B43_PHY_AC_BROADCAST(B43_PHY_AC_TX_RESAMP_LATCH),
		      b43_phy_read(dev, B43_PHY_AC_TX_RESAMP_LATCH));
}
