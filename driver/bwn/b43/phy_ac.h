/* SPDX-License-Identifier: GPL-2.0 */
#ifndef B43_PHY_AC_H_
#define B43_PHY_AC_H_

#include "phy_common.h"

#define B43_PHY_AC_BBCFG			0x001
#define  B43_PHY_AC_BBCFG_RSTCCA		0x4000	/* Reset CCA */
#define B43_PHY_AC_BANDCTL			0x003	/* Band control */
#define  B43_PHY_AC_BANDCTL_5GHZ		0x0100
#define B43_PHY_AC_TABLE_ID			0x00d
#define B43_PHY_AC_TABLE_OFFSET			0x00e
#define B43_PHY_AC_TABLE_DATA1			0x00f	/* 8, 16 bits; 32: low */
#define B43_PHY_AC_TABLE_DATA2			0x010	/* 32 bits: high */
#define B43_PHY_AC_TABLE_DATA3			0x011	/* 48 bits, by word */
#define B43_PHY_AC_TXPCTL			0x070	/* TX power control */
#define  B43_PHY_AC_TXPCTL_LOOP			0xe000	/* Close the loop */
#define B43_PHY_AC_TXPCTL_GAIN			0x071
#define B43_PHY_AC_TXPCTL_DET			0x072	/* Power detector */
#define B43_PHY_AC_CLASSCTL			0x140	/* Classifier control */
#define  B43_PHY_AC_CLASSCTL_CCKEN		0x0001	/* CCK enable */
#define  B43_PHY_AC_CLASSCTL_OFDMEN		0x0002	/* OFDM enable */
#define  B43_PHY_AC_CLASSCTL_WAITEDEN		0x0004	/* Waited enable */
#define B43_PHY_AC_RXCHAINS			0x160
#define B43_PHY_AC_SUBBAND			0x164
#define  B43_PHY_AC_SUBBAND_UPPER		0x0010	/* Also at 20 MHz */
#define B43_PHY_AC_GAINCLK			0x16c
#define  B43_PHY_AC_GAINCLK_ON			0x0040
#define B43_PHY_AC_RX_RESAMP			0x199	/* Resampler, see below */
#define B43_PHY_AC_RXHOLD			0x19e
#define  B43_PHY_AC_RXHOLD_FIFO			0x0001	/* FIFO in reset */
#define  B43_PHY_AC_RXHOLD_STALL		0x0002	/* Stalls frozen */
#define B43_PHY_AC_LOOP_RESAMP			0x1a0	/* Same for the loopback */
#define  B43_PHY_AC_RESAMP_CTL			0	/* Offsets */
#define  B43_PHY_AC_RESAMP_STEP_LO		1
#define  B43_PHY_AC_RESAMP_STEP_HI		2
#define  B43_PHY_AC_RESAMP_DENOM		3
#define B43_PHY_AC_IQEST_CMD			0x270	/* Power estimator */
#define  B43_PHY_AC_IQEST_CMD_START		0x0001	/* Clears when done */
#define  B43_PHY_AC_IQEST_CMD_MODE		0x0002
#define B43_PHY_AC_IQEST_WAIT			0x271
#define B43_PHY_AC_IQEST_SAMPLES		0x272
/* Four carrier sense detectors, i = 0-3 */
#define B43_PHY_AC_CRS_PEAK(i)			(0x2eb + 4 * (i))
#define B43_PHY_AC_CRS_CTL(i)			(0x2ed + 4 * (i))
#define  B43_PHY_AC_CRS_CTL_EN			0x0010
#define B43_PHY_AC_CRS_DETECTORS		4
#define B43_PHY_AC_PRIMARY			0x30f	/* Primary channel */
#define  B43_PHY_AC_PRIMARY_SHIFT		14
/* Carrier sense thresholds of core 0, i = 0-7 (low byte) */
#define B43_PHY_AC_CRS_THRESH(i)		(0x321 + 3 * (i))
#define B43_PHY_AC_ENERGY_DETECT		0x339
#define B43_PHY_AC_BW1A				0x371
#define B43_PHY_AC_BW2				0x372
#define B43_PHY_AC_BW3				0x373
#define B43_PHY_AC_BW4				0x374
#define B43_PHY_AC_BW5				0x375
#define B43_PHY_AC_BW6				0x376
#define B43_PHY_AC_SEQ_OVR			0x400	/* RF sequencer */
#define  B43_PHY_AC_SEQ_OVR_CHAINS		0x0001	/* Use SEQ_CHAINS */
#define  B43_PHY_AC_SEQ_OVR_TRIGGER		0x0002	/* Use SEQ_TRIGGER */
#define B43_PHY_AC_SEQ_CHAINS			0x401
#define B43_PHY_AC_SEQ_TRIGGER			0x402
#define B43_PHY_AC_SEQ_STATUS			0x403	/* Same bits */
#define B43_PHY_AC_RFCTL_CMD			0x408
#define  B43_PHY_AC_RFCTL_CMD_REGRST		0x0001	/* Register bus reset */
#define  B43_PHY_AC_RFCTL_CMD_POWER		0x0002
#define  B43_PHY_AC_RFCTL_CMD_RESET		0x0004	/* Radio reset */
#define B43_PHY_AC_CLKCTL			0x410
#define B43_PHY_AC_SYNTH_OVR_EN			0x416
#define B43_PHY_AC_SYNTH_OVR			0x417
#define  B43_PHY_AC_SYNTH_OVR_RESETS		0x0009
#define  B43_PHY_AC_SYNTH_OVR_POWER		0x0004

/*
 * Per-core registers, 0x600-0xbff. The names are core 0's; the other cores'
 * follow at a distance of 0x200. The same registers at 0x1600-0x17ff write
 * all the cores at once.
 */
#define B43_PHY_AC_CORES			3
#define B43_PHY_AC_CORE(reg, core)		((reg) + (core) * 0x200)
#define B43_PHY_AC_BROADCAST(reg)		((reg) + 0x1000)

#define B43_PHY_AC_TX_RESAMP_LATCH		0x601
#define B43_PHY_AC_TX_RESAMP_STEP_HI		0x602
#define B43_PHY_AC_TX_RESAMP_STEP_LO		0x603
#define B43_PHY_AC_TX_RESAMP2_STEP_HI		0x606
#define B43_PHY_AC_TX_RESAMP2_STEP_LO		0x607
#define B43_PHY_AC_TXPCTL_STATUS		0x640
#define B43_PHY_AC_TXPCTL_LIMIT			0x641
#define B43_PHY_AC_TXPCTL_SAMPLING		0x644
#define B43_PHY_AC_TXPCTL_IDLE			0x645	/* Without signal */
#define B43_PHY_AC_TXPCTL_TARGET		0x646
#define B43_PHY_AC_TXPCTL_UCODE_IDX		0x647	/* The microcode's */
#define B43_PHY_AC_TXPCTL_IDX			0x649
#define B43_PHY_AC_IQEST_I_LO			0x6c2	/* Estimator results */
#define B43_PHY_AC_IQEST_I_HI			0x6c3
#define B43_PHY_AC_IQEST_Q_LO			0x6c4
#define B43_PHY_AC_IQEST_Q_HI			0x6c5
#define B43_PHY_AC_C1_CLIP			0x6d4
#define  B43_PHY_AC_C1_CLIP_DIS			0x4000
#define B43_PHY_AC_C2_CLIP			0x8d4
#define  B43_PHY_AC_C2_CLIP_DIS			0x4000
#define B43_PHY_AC_C3_CLIP			0xad4
#define  B43_PHY_AC_C3_CLIP_DIS			0x4000
#define B43_PHY_AC_GAINWORD(i)			(0x6dc + 2 * (i)) /* Pairs */
#define B43_PHY_AC_CLIP_RANGE			0x6ee
#define  B43_PHY_AC_CLIP_RANGE_NB		0x0003
#define  B43_PHY_AC_CLIP_RANGE_WB		0x000c
#define B43_PHY_AC_SWITCH_LOSS			0x6f9
#define B43_PHY_AC_CRS_OFFSET(i)		(0x710 + (i)) /* Core 1, 2 */

/*
 * Manual control of what the RF sequencer normally drives: a set bit in an
 * _EN register makes the hardware take the corresponding signals from the
 * value register(s).
 */
#define B43_PHY_AC_TX_OVR_EN			0x720
#define B43_PHY_AC_RX_OVR_EN			0x721
#define B43_PHY_AC_AFE_OVR_EN			0x725
#define  B43_PHY_AC_AFE_OVR_EN_ADC		0x0004	/* AFE_OVR1_ADC */
#define  B43_PHY_AC_AFE_OVR_EN_CLOCK		0x00e0	/* AFE_OVR2_CLOCK */
#define  B43_PHY_AC_AFE_OVR_EN_ADC2		0x0200	/* AFE_OVR2_ADC */
#define  B43_PHY_AC_AFE_OVR_EN_OVERLOAD		0x0400	/* ..._OVERLOAD_RST */
#define B43_PHY_AC_RXBIAS_OVR_EN		0x726
#define B43_PHY_AC_TX_OVR			0x728
#define  B43_PHY_AC_TX_OVR_LO_POWER		0x0080	/* LO generator */
#define  B43_PHY_AC_TX_OVR_LO_RESET		0x0100
#define B43_PHY_AC_RX_OVR			0x729
#define B43_PHY_AC_AFE_OVR1			0x739
#define  B43_PHY_AC_AFE_OVR1_ADC		0x0080
#define B43_PHY_AC_AFE_OVR2			0x73a
#define  B43_PHY_AC_AFE_OVR2_CLOCK		0x001f
#define  B43_PHY_AC_AFE_OVR2_ADC		0x0080
#define  B43_PHY_AC_AFE_OVR2_OVERLOAD_RST	0x0100
#define B43_PHY_AC_RXBIAS_OVR			0x73b

/*
 * Radio registers below 0x600 are per core, and named for core 0. 0x600-0x7ff
 * writes all the cores at once, and the synthesizer is at 0x800.
 */
#define B43_2069_CORE(reg, core)		((reg) | (core) << 9)

/* PHY tables. The per-core ones are core 0's, the others follow 0x20 apart. */
#define B43_AC_TAB_MCS				0x01
#define B43_AC_TAB_TX_EVM			0x02
#define B43_AC_TAB_MODEM3			0x03
#define B43_AC_TAB_MODEM4			0x04
#define B43_AC_TAB_PHASE_TRACK			0x05
#define B43_AC_TAB_SEQ				0x07
#define B43_AC_TAB_ANT_SWITCH			0x0a
#define B43_AC_TAB_GAIN_LIMIT			0x0b
#define B43_AC_TAB_IQCAL			0x0c
#define B43_AC_TAB_PA_CTL			0x14
#define B43_AC_TAB_TX_GAIN			0x20
#define B43_AC_TAB_CORE(id, core)		((id) + (core) * 0x20)
#define B43_AC_TAB_TX_POWER			0x40
#define B43_AC_TAB_TX_IQ			0x41
#define B43_AC_TAB_TX_LO			0x42
#define B43_AC_TAB_RX_GAIN			0x44
#define B43_AC_TAB_RX_GAIN_CODE			0x45
#define B43_AC_TAB_PREDIST_EPS			0x47
#define B43_AC_TAB_PREDIST_SCALE		0x48

#define B43_AC_TX_GAIN_ENTRIES			128

/* Contents of the tables file */
enum b43_ac_data_id {
	B43_AC_DATA_MCS,
	B43_AC_DATA_TX_EVM,
	B43_AC_DATA_PHASE_TRACK,
	B43_AC_DATA_PREDIST_EPS,
	B43_AC_DATA_PREDIST_SCALE,
	B43_AC_DATA_TX_GAIN_2G,
	B43_AC_DATA_TX_GAIN_5G,
	B43_AC_DATA_TUNING_R3,
	B43_AC_DATA_TUNING_R4,
	B43_AC_DATA_RADIO_INIT_R3,
	B43_AC_DATA_RADIO_INIT_R4,
	B43_AC_DATA_COUNT
};

#define B43_AC_TUNING_ROWS			77
#define B43_AC_TUNING_RADIO_REGS		50
#define B43_AC_TUNING_PHY_REGS			6

/* One row of the channel tuning table */
struct b43_ac_tuning {
	u16 channel;		/* center channel */
	u16 freq;		/* center frequency, MHz */
	u16 radio[B43_AC_TUNING_RADIO_REGS];
	u16 phy[B43_AC_TUNING_PHY_REGS];	/* B43_PHY_AC_BW1A... */
};

/* Decoded tables file: one allocation, the pointers point into buf */
struct b43_ac_data {
	const void *table[B43_AC_DATA_COUNT];
	u32 count[B43_AC_DATA_COUNT];	/* elements */
	u32 buf[];
};

enum b43_ac_bw {
	B43_AC_BW_20,
	B43_AC_BW_40,
	B43_AC_BW_80,
	B43_AC_BW_COUNT
};

/* What the PHY is, or is being, tuned to */
struct b43_ac_channel {
	const struct b43_ac_tuning *tuning;	/* NULL after a table reload */
	u16 chanspec;
	u8 primary;
	u8 bw;			/* enum b43_ac_bw */
	bool ghz5;
};

#define B43_AC_RX_STAGES			6
#define B43_AC_RX_SETTINGS			10	/* of the stage with most */

/* Settings of the receive gain stages: gain in dB and the hardware's code */
struct b43_ac_rx_stages {
	s8 gain[B43_AC_RX_STAGES][B43_AC_RX_SETTINGS];
	u8 code[B43_AC_RX_STAGES][B43_AC_RX_SETTINGS];
};

#define B43_AC_NOISE_HISTORY			4

struct b43_ac_noise {
	u8 level[B43_AC_NOISE_HISTORY][B43_PHY_AC_CORES];
	u8 next, filled;			/* ring position and fill */
	u8 used[B43_PHY_AC_CORES];		/* averages last acted upon */
};

struct b43_phy_ac {
	/* these two survive re-initialization */
	struct b43_ac_data *data;
	u8 tx_index;			/* set by the user, 0 = automatic */

	bool radio_on;
	bool tuned;			/* chan is valid */
	struct b43_ac_channel chan;

	u8 rc_filter;			/* RC calibration: filter trim */
	u8 rc_dacbuf;			/* and DAC buffer trim */

	bool rx_filters_known;		/* filter stages read from the chip */
	struct b43_ac_rx_stages rx_stages[B43_PHY_AC_CORES];

	struct b43_ac_noise noise;
};

/* The bits in mask take the value val; the others are kept. */
struct b43_ac_field {
	u16 reg, mask, val;
};

static inline void b43_ac_phy_field(struct b43_wldev *dev, u16 reg, u16 mask,
				    u16 val)
{
	b43_phy_maskset(dev, reg, (u16)~mask, val);
}

static inline void b43_ac_phy_clear(struct b43_wldev *dev, u16 reg, u16 bits)
{
	b43_phy_mask(dev, reg, (u16)~bits);
}

static inline void b43_ac_radio_field(struct b43_wldev *dev, u16 reg, u16 mask,
				      u16 val)
{
	b43_radio_maskset(dev, reg, (u16)~mask, val);
}

static inline void b43_ac_radio_clear(struct b43_wldev *dev, u16 reg, u16 bits)
{
	b43_radio_mask(dev, reg, (u16)~bits);
}

/* b43_phy_ac.c */
void b43_ac_phy_apply(struct b43_wldev *dev, const struct b43_ac_field *fields,
		      unsigned int count);
void b43_ac_phy_write_all(struct b43_wldev *dev, u16 reg, u16 val);
void b43_ac_phy_field_all(struct b43_wldev *dev, u16 reg, u16 mask, u16 val);
bool b43_ac_phy_wait_clear(struct b43_wldev *dev, u16 reg, u16 bits,
			   unsigned int tries);
u16 b43_ac_freeze(struct b43_wldev *dev);
void b43_ac_unfreeze(struct b43_wldev *dev, u16 saved);

bool b43_ac_running(struct b43_wldev *dev);

struct b43_ac_afe_state {
	u16 enable, ovr1, ovr2;
};
void b43_ac_afe_save(struct b43_wldev *dev, unsigned int core,
		     struct b43_ac_afe_state *afe);
void b43_ac_afe_restore(struct b43_wldev *dev, unsigned int core,
			const struct b43_ac_afe_state *afe);

/* b43_phy_ac_tables.c */
int b43_ac_tables_load(struct b43_wldev *dev, const void *data, size_t len);
void b43_ac_table_write8(struct b43_wldev *dev, u16 id, u16 offset,
			 const u8 *data, unsigned int count);
void b43_ac_table_write16(struct b43_wldev *dev, u16 id, u16 offset,
			  const u16 *data, unsigned int count);
void b43_ac_table_write32(struct b43_wldev *dev, u16 id, u16 offset,
			  const u32 *data, unsigned int count);
void b43_ac_table_write48(struct b43_wldev *dev, u16 id, u16 offset,
			  const u16 (*data)[3], unsigned int count);
void b43_ac_table_zero16(struct b43_wldev *dev, u16 id, unsigned int count);
void b43_ac_table_zero32(struct b43_wldev *dev, u16 id, unsigned int count);
void b43_ac_table_read8(struct b43_wldev *dev, u16 id, u16 offset, u8 *data,
			unsigned int count);
void b43_ac_table_set(struct b43_wldev *dev, u16 id, u16 offset, u16 val);
void b43_ac_table_field(struct b43_wldev *dev, u16 id, u16 offset, u16 mask,
			u16 val);

/* b43_phy_ac_radio.c */
void b43_ac_radio_power_on(struct b43_wldev *dev);
void b43_ac_radio_power_off(struct b43_wldev *dev);
void b43_ac_radio_calibrate(struct b43_wldev *dev);
void b43_ac_radio_tune(struct b43_wldev *dev, const struct b43_ac_channel *ch,
		       bool reset_lo);
void b43_ac_radio_wait_vco(struct b43_wldev *dev);
void b43_ac_radio_adc_cal(struct b43_wldev *dev);

/* b43_phy_ac_seq.c */
void b43_ac_seq_init(struct b43_wldev *dev);
void b43_ac_seq_set_bandwidth(struct b43_wldev *dev, enum b43_ac_bw bw);
void b43_ac_seq_select_chains(struct b43_wldev *dev);

/* b43_phy_ac_bw.c */
void b43_ac_bw_setup(struct b43_wldev *dev, const struct b43_ac_channel *ch);
void b43_ac_resampler_setup(struct b43_wldev *dev,
			    const struct b43_ac_channel *ch);

/* b43_phy_ac_rxgain.c */
void b43_ac_rxgain_setup(struct b43_wldev *dev,
			 const struct b43_ac_channel *ch);

/* b43_phy_ac_noise.c */
void b43_ac_noise_init(struct b43_wldev *dev, enum b43_ac_bw bw);
void b43_ac_noise_track(struct b43_wldev *dev, enum b43_ac_bw bw);

/* b43_phy_ac_txpower.c */
const u16 (*b43_ac_tx_gain_table(struct b43_wldev *dev, bool ghz5))[3];
void b43_ac_txpower_setup(struct b43_wldev *dev,
			  const struct b43_ac_channel *ch);
void b43_ac_tx_iq_setup(struct b43_wldev *dev, bool ghz5);

/* Knobs for the NetBSD side */
struct bwn_b43;
extern int bwn_ac_txiq5g_a;
void bwn_b43_txiq5g(struct bwn_b43 *b, int a);

extern const struct b43_phy_operations b43_phyops_ac;

#endif /* B43_PHY_AC_H_ */
