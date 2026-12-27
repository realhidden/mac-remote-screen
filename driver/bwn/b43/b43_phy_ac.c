// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * Broadcom B43 wireless driver
 * IEEE 802.11ac AC-PHY support
 *
 * Copyright (c) 2015 Rafał Miłecki <zajec5@gmail.com>
 *
 * PHY life cycle and the order of a channel change. The blocks it drives are
 * in b43_phy_ac_*.c: the radio, the RF sequencer, the receiver's gain and
 * carrier sense, the transmitter's power, and the PHY tables.
 */

#include "b43.h"
#include "main.h"
#include "phy_ac.h"

/**************************************************
 * Register access
 **************************************************/

void b43_ac_phy_apply(struct b43_wldev *dev, const struct b43_ac_field *f,
		      unsigned int count)
{
	for (; count--; f++)
		b43_ac_phy_field(dev, f->reg, f->mask, f->val);
}

void b43_ac_phy_write_all(struct b43_wldev *dev, u16 reg, u16 val)
{
	unsigned int core;

	for (core = 0; core < B43_PHY_AC_CORES; core++)
		b43_phy_write(dev, B43_PHY_AC_CORE(reg, core), val);
}

void b43_ac_phy_field_all(struct b43_wldev *dev, u16 reg, u16 mask, u16 val)
{
	unsigned int core;

	for (core = 0; core < B43_PHY_AC_CORES; core++)
		b43_ac_phy_field(dev, B43_PHY_AC_CORE(reg, core), mask, val);
}

/* Wait for self-clearing bits, checking them every 10 us */
bool b43_ac_phy_wait_clear(struct b43_wldev *dev, u16 reg, u16 bits,
			   unsigned int tries)
{
	while (tries--) {
		udelay(10);
		if (!(b43_phy_read(dev, reg) & bits))
			return true;
	}
	return false;
}

/*
 * Freeze the receiver's stall logic, which would otherwise interfere with
 * table accesses and a few other sequences. The brackets nest: pass the
 * returned value to b43_ac_unfreeze().
 */
u16 b43_ac_freeze(struct b43_wldev *dev)
{
	u16 hold = b43_phy_read(dev, B43_PHY_AC_RXHOLD);

	b43_phy_write(dev, B43_PHY_AC_RXHOLD,
		      hold | B43_PHY_AC_RXHOLD_STALL);
	return hold & B43_PHY_AC_RXHOLD_STALL;
}

void b43_ac_unfreeze(struct b43_wldev *dev, u16 saved)
{
	b43_ac_phy_field(dev, B43_PHY_AC_RXHOLD, B43_PHY_AC_RXHOLD_STALL,
			 saved);
}

/* For the knobs, which can be turned at any time and whatever the PHY is */
bool b43_ac_running(struct b43_wldev *dev)
{
	const struct b43_phy_ac *ac = dev->phy.ac;

	return dev->phy.type == B43_PHYTYPE_AC && ac && ac->radio_on &&
	       ac->tuned;
}

/* For sequences that take manual control of a core's converters for a while */
void b43_ac_afe_save(struct b43_wldev *dev, unsigned int core,
		     struct b43_ac_afe_state *afe)
{
	afe->ovr1 = b43_phy_read(dev,
				 B43_PHY_AC_CORE(B43_PHY_AC_AFE_OVR1, core));
	afe->ovr2 = b43_phy_read(dev,
				 B43_PHY_AC_CORE(B43_PHY_AC_AFE_OVR2, core));
	afe->enable = b43_phy_read(dev,
				B43_PHY_AC_CORE(B43_PHY_AC_AFE_OVR_EN, core));
}

void b43_ac_afe_restore(struct b43_wldev *dev, unsigned int core,
			const struct b43_ac_afe_state *afe)
{
	b43_phy_write(dev, B43_PHY_AC_CORE(B43_PHY_AC_AFE_OVR_EN, core),
		      afe->enable);
	b43_phy_write(dev, B43_PHY_AC_CORE(B43_PHY_AC_AFE_OVR1, core),
		      afe->ovr1);
	b43_phy_write(dev, B43_PHY_AC_CORE(B43_PHY_AC_AFE_OVR2, core),
		      afe->ovr2);
}

/**************************************************
 * Receiver on/off
 **************************************************/

static void b43_ac_reset_cca(struct b43_wldev *dev)
{
	/* the reset only gets through with the gated PHY clocks forced on */
	b43_write16(dev, B43_MMIO_PSM_PHY_HDR, 0x0006);
	b43_phy_set(dev, B43_PHY_AC_BBCFG, B43_PHY_AC_BBCFG_RSTCCA);
	udelay(1);
	b43_ac_phy_clear(dev, B43_PHY_AC_BBCFG, B43_PHY_AC_BBCFG_RSTCCA);
	b43_write16(dev, B43_MMIO_PSM_PHY_HDR, 0x0002);
	udelay(2);
}

static void b43_ac_set_carrier_sense(struct b43_wldev *dev, bool on)
{
	int i;

	for (i = 0; i < B43_PHY_AC_CRS_DETECTORS; i++)
		b43_ac_phy_field(dev, B43_PHY_AC_CRS_CTL(i),
				 B43_PHY_AC_CRS_CTL_EN,
				 on ? B43_PHY_AC_CRS_CTL_EN : 0);
	b43_phy_write(dev, B43_PHY_AC_ENERGY_DETECT, on);
	b43_ac_phy_field_all(dev, B43_PHY_AC_C1_CLIP, B43_PHY_AC_C1_CLIP_DIS,
			     on ? 0 : B43_PHY_AC_C1_CLIP_DIS);
}

static void b43_ac_receiver_off(struct b43_wldev *dev)
{
	b43_ac_phy_field(dev, B43_PHY_AC_CLASSCTL,
			 B43_PHY_AC_CLASSCTL_CCKEN |
			 B43_PHY_AC_CLASSCTL_OFDMEN |
			 B43_PHY_AC_CLASSCTL_WAITEDEN,
			 B43_PHY_AC_CLASSCTL_WAITEDEN);
	b43_ac_set_carrier_sense(dev, false);
	b43_ac_reset_cca(dev);
}

static void b43_ac_receiver_on(struct b43_wldev *dev, bool ghz5)
{
	u16 cck = ghz5 ? 0 : B43_PHY_AC_CLASSCTL_CCKEN;

	b43_ac_phy_field(dev, B43_PHY_AC_CLASSCTL,
			 B43_PHY_AC_CLASSCTL_CCKEN |
			 B43_PHY_AC_CLASSCTL_OFDMEN |
			 B43_PHY_AC_CLASSCTL_WAITEDEN,
			 cck | B43_PHY_AC_CLASSCTL_OFDMEN |
			 B43_PHY_AC_CLASSCTL_WAITEDEN);
	b43_ac_set_carrier_sense(dev, true);
}

/**************************************************
 * Initialization
 **************************************************/

static void b43_ac_init_registers(struct b43_wldev *dev)
{
	/* the enables of all manual overrides not set below */
	static const u16 override_enables[] = {
		0x73e, 0x722, 0x723, 0x724, B43_PHY_AC_RXBIAS_OVR_EN, 0x727,
		0x750,
	};
	u16 afe;
	int i;

	b43_phy_write(dev, B43_PHY_AC_CLKCTL, 0x0077);

	for (i = 0; i < ARRAY_SIZE(override_enables); i++)
		b43_ac_phy_write_all(dev, override_enables[i], 0);

	/* keep the LO generator powered, the rest is up to the sequencer */
	b43_ac_phy_write_all(dev, B43_PHY_AC_TX_OVR,
			     B43_PHY_AC_TX_OVR_LO_POWER);
	b43_ac_phy_write_all(dev, B43_PHY_AC_TX_OVR_EN,
			     B43_PHY_AC_TX_OVR_LO_POWER |
			     B43_PHY_AC_TX_OVR_LO_RESET);
	b43_ac_phy_write_all(dev, B43_PHY_AC_RX_OVR, 0);
	b43_ac_phy_write_all(dev, B43_PHY_AC_RX_OVR_EN, 0x5000);

	/* the ADC overload detectors are not used: hold them in reset */
	afe = b43_phy_read(dev, B43_PHY_AC_AFE_OVR2);
	b43_ac_phy_write_all(dev, B43_PHY_AC_AFE_OVR2,
			     afe | B43_PHY_AC_AFE_OVR2_OVERLOAD_RST);
	b43_ac_phy_write_all(dev, B43_PHY_AC_AFE_OVR_EN,
			     B43_PHY_AC_AFE_OVR_EN_OVERLOAD);

	b43_ac_phy_write_all(dev, B43_PHY_AC_TXPCTL_IDLE, 0x025c);
}

static void b43_ac_init_tables(struct b43_wldev *dev)
{
	const struct b43_ac_data *data = dev->phy.ac->data;
	u16 saved = b43_ac_freeze(dev);
	unsigned int core;

	b43_ac_table_write16(dev, B43_AC_TAB_MCS, 0,
			     data->table[B43_AC_DATA_MCS],
			     data->count[B43_AC_DATA_MCS]);
	b43_ac_table_write8(dev, B43_AC_TAB_TX_EVM, 0,
			    data->table[B43_AC_DATA_TX_EVM],
			    data->count[B43_AC_DATA_TX_EVM]);
	b43_ac_table_write32(dev, B43_AC_TAB_PHASE_TRACK, 0,
			     data->table[B43_AC_DATA_PHASE_TRACK],
			     data->count[B43_AC_DATA_PHASE_TRACK]);
	b43_ac_table_zero16(dev, B43_AC_TAB_MODEM4, 256);
	b43_ac_table_zero32(dev, B43_AC_TAB_MODEM3, 256);

	for (core = 0; core < B43_PHY_AC_CORES; core++) {
		b43_ac_table_zero32(dev,
				    B43_AC_TAB_CORE(B43_AC_TAB_TX_IQ, core),
				    128);
		b43_ac_table_zero16(dev,
				    B43_AC_TAB_CORE(B43_AC_TAB_TX_LO, core),
				    128);
		b43_ac_table_write32(dev,
				B43_AC_TAB_CORE(B43_AC_TAB_PREDIST_EPS, core),
				0, data->table[B43_AC_DATA_PREDIST_EPS],
				data->count[B43_AC_DATA_PREDIST_EPS]);
		b43_ac_table_write32(dev,
				B43_AC_TAB_CORE(B43_AC_TAB_PREDIST_SCALE, core),
				0, data->table[B43_AC_DATA_PREDIST_SCALE],
				data->count[B43_AC_DATA_PREDIST_SCALE]);
	}

	b43_ac_unfreeze(dev, saved);
}

/* Settings that differ from the reset values whatever the channel is */
static void b43_ac_init_modem(struct b43_wldev *dev)
{
	static const struct b43_ac_field setup[] = {
		/* 0x1c0 undoes the radio's I/Q swap */
		{ B43_PHY_AC_RXHOLD, 0x03fc, 0x03d0 },
		{ 0x3c4, 0xffff, 0x0668 },
		{ 0x1f2, 0xffff, 200 },
		/* TX frame delays */
		{ 0x026, 0xffff, 146 },
		{ 0x025, 0xffff, 48 },
		{ 0x40f, 0x0200, 0x0000 },
		{ B43_PHY_AC_SEQ_OVR, 0xffff, 0x0000 },
		{ 0x1ca, 0x1000, 0x0000 },
		{ B43_PHY_AC_TXPCTL_DET, 0x0004, 0x0004 },
		{ 0x1b0, 0x0020, 0x0000 },
		{ 0x1b1, 0x1000, 0x1000 },
		{ 0x1b6, 0x8000, 0x0000 },
		{ 0x1e6, 0xffff, 48 },
		{ 0x358, 0xffff, 0xc07f },
		{ 0x359, 0xffff, 0x0064 },
		{ 0x35a, 0xffff, 0x0064 },
	};
	int i;

	b43_ac_phy_apply(dev, setup, ARRAY_SIZE(setup));
	for (i = 0; i < B43_PHY_AC_CRS_DETECTORS; i++) {
		b43_ac_phy_clear(dev, B43_PHY_AC_CRS_CTL(i), 0x0020);
		b43_ac_phy_field(dev, B43_PHY_AC_CRS_PEAK(i), 0x00ff, 85);
	}
	b43_ac_phy_field_all(dev, 0x690, 0x0600, 0x0600);
	b43_ac_reset_cca(dev);
}

/*
 * Some boards have front-end switches on GPIO pins that the PHY can drive:
 * give it the switch patterns and then the pins.
 */
static void b43_ac_init_antenna_switch(struct b43_wldev *dev)
{
	static const u8 outer[32] = {
		[2] = 4, [6] = 4, [9] = 1, [18] = 4, [22] = 4, [25] = 2,
	};
	static const u8 middle[32] = {
		0x00, 0x00, 0x30, 0x20, 0x00, 0x00, 0x30, 0x20,
		0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
		0x40, 0x40, 0x46, 0x42, 0x40, 0x40, 0x46, 0x42,
		0x40, 0x41, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,
	};
	const u32 pins = 0xa0;
	const struct ssb_sprom *sprom = dev->dev->bus_sprom;
	struct bcma_drv_cc *cc = &dev->dev->bdev->bus->drv_cc;
	u16 saved;

	if (dev->phy.rev != 1 || sprom->revision != 11 ||
	    sprom->femctrl != 2 || (sprom->boardflags3 & 0x107) != 1)
		return;

	saved = b43_ac_freeze(dev);
	b43_ac_table_write8(dev, B43_AC_TAB_ANT_SWITCH, 0x00, outer, 32);
	b43_ac_table_write8(dev, B43_AC_TAB_ANT_SWITCH, 0x20, middle, 32);
	b43_ac_table_write8(dev, B43_AC_TAB_ANT_SWITCH, 0x40, outer, 32);

	b43_phy_set(dev, 0x40a, 0x0100);
	b43_phy_write(dev, 0x414, 0x0555);
	bcma_cc_set32(cc, BCMA_CC_CHIPCTL, 0x00000008);
	b43_ac_phy_field(dev, 0x418, 0x003c, 0x0010);
	b43_phy_set(dev, 0x40a, 0x0200);
	bcma_cc_mask32(cc, BCMA_CC_GPIOOUT, ~pins);
	bcma_cc_set32(cc, BCMA_CC_GPIOOUTEN, pins);
	bcma_chipco_gpio_control(cc, pins, 0);
	if (sprom->boardflags & 0x0001)	/* Bluetooth shares the antenna */
		bcma_cc_set32(cc, BCMA_CC_CHIPCTL, 0x01000000);
	b43_ac_unfreeze(dev, saved);
}

/**************************************************
 * Channel change
 **************************************************/

static const struct b43_ac_tuning *
b43_ac_find_tuning(struct b43_wldev *dev, unsigned int center)
{
	const struct b43_ac_data *data = dev->phy.ac->data;
	const struct b43_ac_tuning *row;
	int i;

	if (!data)
		return NULL;
	row = data->table[dev->phy.radio_rev == 3 ? B43_AC_DATA_TUNING_R3 :
						    B43_AC_DATA_TUNING_R4];
	for (i = 0; i < B43_AC_TUNING_ROWS; i++, row++) {
		if (row->channel == center)
			return row;
	}
	return NULL;
}

static bool b43_ac_is_80mhz_center(unsigned int center)
{
	switch (center) {
	case 42:
	case 58:
	case 106:
	case 122:
	case 138:
	case 155:
		return true;
	default:
		return false;
	}
}

/* The channel's 20 MHz chanspec */
static u16 b43_ac_chanspec_20(unsigned int channel)
{
	return channel | B43_CHSPEC_BW_20 | (channel > 14 ? B43_CHSPEC_5G : 0);
}

/* The core's clocks follow the bandwidth. */
static void b43_ac_set_core_clock(struct b43_wldev *dev, enum b43_ac_bw bw)
{
	static const u32 clock[B43_AC_BW_COUNT] = {
		B43_BCMA_IOCTL_PHY_BW_20MHZ,
		B43_BCMA_IOCTL_PHY_BW_40MHZ,
		B43_BCMA_IOCTL_PHY_BW_80MHZ,
	};
	struct bcma_device *core = dev->dev->bdev;
	u32 old = bcma_aread32(core, BCMA_IOCTL);
	u32 ioctl = (old & ~B43_BCMA_IOCTL_PHY_BW) | clock[bw];

	if (ioctl != old) {
		bcma_awrite32(core, BCMA_IOCTL, ioctl);
		udelay(2);
	}
}

/* Where in a 40 or 80 MHz channel the primary 20 MHz channel is */
static void b43_ac_set_primary(struct b43_wldev *dev,
			       const struct b43_ac_channel *ch)
{
	u16 sub = ch->bw == B43_AC_BW_20 ? 0 : B43_CHSPEC_SB(ch->chanspec) & 3;

	b43_ac_phy_field(dev, B43_PHY_AC_PRIMARY, 3 << B43_PHY_AC_PRIMARY_SHIFT,
			 sub << B43_PHY_AC_PRIMARY_SHIFT);
	if (ch->bw == B43_AC_BW_40)
		b43_ac_phy_field(dev, B43_PHY_AC_SUBBAND,
				 B43_PHY_AC_SUBBAND_UPPER,
				 sub ? B43_PHY_AC_SUBBAND_UPPER : 0);
}

static void b43_ac_set_interference_detection(struct b43_wldev *dev,
					      const struct b43_ac_channel *ch)
{
	u16 threshold = !ch->ghz5 ? 0x00ff :
			ch->bw == B43_AC_BW_80 ? 0x0100 : 0x00bf;
	u16 reg;

	for (reg = 0x31c; reg <= 0x31f; reg++)
		b43_phy_write(dev, reg, threshold);
	b43_ac_phy_field(dev, 0x2e4, 0x3f00, ch->ghz5 ? 0x0800 : 0x0f00);
	b43_phy_write(dev, 0x1ec, ch->ghz5 ? 0x9c40 : 0x0002);
}

/*
 * Tune to the primary 20 MHz channel of a chanspec. Fails only on channels
 * the radio cannot do, and then before anything changed.
 */
static int b43_ac_tune(struct b43_wldev *dev, unsigned int channel,
		       u16 chanspec)
{
	struct b43_phy_ac *ac = dev->phy.ac;
	const struct b43_ac_channel *ch = &ac->chan;
	struct b43_ac_channel next = {
		.tuning = b43_ac_find_tuning(dev, chanspec & 0xff),
		.chanspec = chanspec,
		.primary = channel,
		.bw = b43_chspec_bwidx(chanspec),
		.ghz5 = channel > 14,
	};
	bool first = !ac->tuned;
	bool band_changed = next.ghz5 != ac->chan.ghz5;
	bool bw_changed = first || next.bw != ac->chan.bw;
	u16 hold;
	int i;

	if (!next.tuning || (next.bw == B43_AC_BW_80 &&
			     !b43_ac_is_80mhz_center(next.tuning->channel)))
		return -EINVAL;

	ac->chan = next;
	ac->tuned = true;
	/* the TX headers are built from these */
	dev->phy.channel = channel;
	dev->phy.chanspec = chanspec;

	hold = b43_phy_read(dev, B43_PHY_AC_RXHOLD);
	b43_phy_write(dev, B43_PHY_AC_RXHOLD, hold | B43_PHY_AC_RXHOLD_STALL |
					      B43_PHY_AC_RXHOLD_FIFO);
	udelay(2);

	b43_ac_set_core_clock(dev, ch->bw);
	b43_ac_phy_field(dev, B43_PHY_AC_BANDCTL, B43_PHY_AC_BANDCTL_5GHZ,
			 ch->ghz5 ? B43_PHY_AC_BANDCTL_5GHZ : 0);
	b43_ac_receiver_off(dev);
	b43_ac_radio_tune(dev, ch, band_changed || bw_changed);

	b43_ac_phy_field(dev, B43_PHY_AC_RXHOLD,
			 B43_PHY_AC_RXHOLD_STALL | B43_PHY_AC_RXHOLD_FIFO,
			 hold & (B43_PHY_AC_RXHOLD_STALL |
				 B43_PHY_AC_RXHOLD_FIFO));

	if (first) {
		b43_ac_init_modem(dev);
		b43_ac_seq_init(dev);
		b43_ac_init_antenna_switch(dev);
	}

	b43_ac_table_write48(dev, B43_AC_TAB_TX_GAIN, 0,
			     b43_ac_tx_gain_table(dev, ch->ghz5),
			     B43_AC_TX_GAIN_ENTRIES);
	b43_ac_bw_setup(dev, ch);
	for (i = 0; i < B43_AC_TUNING_PHY_REGS; i++)
		b43_phy_write(dev, B43_PHY_AC_BW1A + i, ch->tuning->phy[i]);
	b43_ac_resampler_setup(dev, ch);
	b43_ac_set_primary(dev, ch);
	/* the reset values suit 2.4 GHz */
	if (ch->ghz5 || band_changed)
		b43_ac_set_interference_detection(dev, ch);
	b43_ac_rxgain_setup(dev, ch);
	if (bw_changed) {
		b43_ac_reset_cca(dev);
		udelay(1);
		b43_ac_radio_adc_cal(dev);
	}
	b43_ac_txpower_setup(dev, ch);

	/* from here on the receiver needs its final clock */
	b43_ac_radio_wait_vco(dev);
	b43_ac_reset_cca(dev);
	if (first)
		b43_ac_noise_init(dev, ch->bw);
	b43_ac_noise_track(dev, ch->bw);
	b43_ac_seq_select_chains(dev);
	b43_ac_receiver_on(dev, ch->ghz5);

	return 0;
}

/**************************************************
 * PHY ops
 **************************************************/

static int b43_phy_ac_op_allocate(struct b43_wldev *dev)
{
	struct b43_phy_ac *phy_ac;

	phy_ac = kzalloc(sizeof(*phy_ac), GFP_KERNEL);
	if (!phy_ac)
		return -ENOMEM;
	dev->phy.ac = phy_ac;

	return 0;
}

static void b43_phy_ac_op_free(struct b43_wldev *dev)
{
	struct b43_phy *phy = &dev->phy;
	struct b43_phy_ac *phy_ac = phy->ac;

	kfree(phy_ac->data);
	kfree(phy_ac);
	phy->ac = NULL;
}

/*
 * Forget everything about the hardware's state. The tables stay, and so does
 * the user's power index: the user does not notice a re-initialization.
 */
static void b43_phy_ac_op_prepare_structs(struct b43_wldev *dev)
{
	struct b43_phy_ac *phy_ac = dev->phy.ac;
	struct b43_ac_data *data = phy_ac->data;
	u8 tx_index = phy_ac->tx_index;

	memset(phy_ac, 0, sizeof(*phy_ac));
	phy_ac->data = data;
	phy_ac->tx_index = tx_index;
}

static int b43_phy_ac_op_init(struct b43_wldev *dev)
{
	struct b43_phy *phy = &dev->phy;

	if (phy->radio_ver != 0x2069 ||
	    (phy->radio_rev != 3 && phy->radio_rev != 4 &&
	     phy->radio_rev != 8)) {
		b43err(dev->wl, "Unsupported radio 0x%04x revision %u\n",
		       phy->radio_ver, phy->radio_rev);
		return -EOPNOTSUPP;
	}
	if (!phy->ac->data)
		return -ENOENT;

	b43_ac_init_registers(dev);
	b43_ac_init_tables(dev);

	return b43_ac_tune(dev, 11, b43_ac_chanspec_20(11));
}

static void b43_phy_ac_op_maskset(struct b43_wldev *dev, u16 reg, u16 mask,
				  u16 set)
{
	b43_write16f(dev, B43_MMIO_PHY_CONTROL, reg);
	b43_write16(dev, B43_MMIO_PHY_DATA,
		    (b43_read16(dev, B43_MMIO_PHY_DATA) & mask) | set);
}

static u16 b43_phy_ac_op_radio_read(struct b43_wldev *dev, u16 reg)
{
	b43_write16f(dev, B43_MMIO_RADIO24_CONTROL, reg);
	return b43_read16(dev, B43_MMIO_RADIO24_DATA);
}

static void b43_phy_ac_op_radio_write(struct b43_wldev *dev, u16 reg,
				      u16 value)
{
	b43_write16f(dev, B43_MMIO_RADIO24_CONTROL, reg);
	b43_write16(dev, B43_MMIO_RADIO24_DATA, value);
}

static bool b43_phy_ac_op_supports_hwpctl(struct b43_wldev *dev)
{
	return false;
}

static void b43_phy_ac_op_software_rfkill(struct b43_wldev *dev, bool blocked)
{
	struct b43_phy_ac *phy_ac = dev->phy.ac;

	if (phy_ac->radio_on == !blocked)
		return;
	phy_ac->radio_on = !blocked;

	if (blocked) {
		b43_ac_radio_power_off(dev);
	} else {
		b43_ac_radio_power_on(dev);
		b43_ac_radio_calibrate(dev);
	}
}

static void b43_phy_ac_op_switch_analog(struct b43_wldev *dev, bool on)
{
}

static int b43_phy_ac_op_switch_channel(struct b43_wldev *dev,
					unsigned int new_channel)
{
	u16 chanspec = dev->phy.chanspec;
	u16 band = new_channel > 14 ? B43_CHSPEC_5G : 0;
	int err;

	if (new_channel < 1 || new_channel > 165 ||
	    (new_channel > 14 && new_channel < 36))
		return -EINVAL;

	/* a chanspec of another channel is stale: use 20 MHz */
	if ((chanspec & B43_CHSPEC_5G) != band ||
	    b43_chspec_primary(chanspec) != new_channel)
		chanspec = b43_ac_chanspec_20(new_channel);

	err = b43_ac_tune(dev, new_channel, chanspec);
	if (err)
		return err;
	b43_ac_tx_iq_setup(dev, new_channel > 14);
	return 0;
}

static unsigned int b43_phy_ac_op_get_default_chan(struct b43_wldev *dev)
{
	if (b43_current_band(dev->wl) == NL80211_BAND_2GHZ)
		return 11;
	return 36;
}

static enum b43_txpwr_result
b43_phy_ac_op_recalc_txpower(struct b43_wldev *dev, bool ignore_tssi)
{
	return B43_TXPWR_RES_DONE;
}

static void b43_phy_ac_op_adjust_txpower(struct b43_wldev *dev)
{
}

/**************************************************
 * PHY ops struct
 **************************************************/

const struct b43_phy_operations b43_phyops_ac = {
	.allocate		= b43_phy_ac_op_allocate,
	.free			= b43_phy_ac_op_free,
	.prepare_structs	= b43_phy_ac_op_prepare_structs,
	.init			= b43_phy_ac_op_init,
	.phy_maskset		= b43_phy_ac_op_maskset,
	.radio_read		= b43_phy_ac_op_radio_read,
	.radio_write		= b43_phy_ac_op_radio_write,
	.supports_hwpctl	= b43_phy_ac_op_supports_hwpctl,
	.software_rfkill	= b43_phy_ac_op_software_rfkill,
	.switch_analog		= b43_phy_ac_op_switch_analog,
	.switch_channel		= b43_phy_ac_op_switch_channel,
	.get_default_chan	= b43_phy_ac_op_get_default_chan,
	.recalc_txpower		= b43_phy_ac_op_recalc_txpower,
	.adjust_txpower		= b43_phy_ac_op_adjust_txpower,
};
