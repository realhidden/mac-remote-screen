// SPDX-License-Identifier: GPL-2.0
/*
 * bwn_b43.c - builds the b43 world (struct b43_wldev and friends) for the
 * one BCMA core bwn(4) drives, and exposes it to the NetBSD driver through
 * bwn_b43.h. Contains the BCMA b43_bus_dev from b43/bus.c and the SPROM r8
 * extraction from drivers/bcma/sprom.c (Linux v6.6.151).
 *
 * Copyright (C) 2011 Rafał Miłecki <zajec5@gmail.com>
 * Copyright 2011, Broadcom Corporation (sprom.c)
 */

#include "b43.h"
#include "main.h"
#include "dma.h"
#include "phy_common.h"
#include "phy_ac.h"
#include "xmit.h"
#include "bwn_b43_priv.h"
#include "bwn_b43.h"
#include <sys/callout.h>
#include <sys/kernel.h>
#include <sys/mbuf.h>


/* ---- b43/bus.c, BCMA part ---- */
static int b43_bus_bcma_bus_may_powerdown(struct b43_bus_dev *dev)
{
	return 0;
}
static int b43_bus_bcma_bus_powerup(struct b43_bus_dev *dev, bool dynamic_pctl)
{
	return 0;
}
static int b43_bus_bcma_device_is_enabled(struct b43_bus_dev *dev)
{
	return bcma_core_is_enabled(dev->bdev);
}
static void b43_bus_bcma_device_enable(struct b43_bus_dev *dev,
				       u32 core_specific_flags)
{
	bcma_core_enable(dev->bdev, core_specific_flags);
}
static void b43_bus_bcma_device_disable(struct b43_bus_dev *dev,
					u32 core_specific_flags)
{
	bcma_core_disable(dev->bdev, core_specific_flags);
}
static u16 b43_bus_bcma_read16(struct b43_bus_dev *dev, u16 offset)
{
	return bcma_read16(dev->bdev, offset);
}
static u32 b43_bus_bcma_read32(struct b43_bus_dev *dev, u16 offset)
{
	return bcma_read32(dev->bdev, offset);
}
static void b43_bus_bcma_write16(struct b43_bus_dev *dev, u16 offset, u16 value)
{
	bcma_write16(dev->bdev, offset, value);
}
static void b43_bus_bcma_write32(struct b43_bus_dev *dev, u16 offset, u32 value)
{
	bcma_write32(dev->bdev, offset, value);
}
static void b43_bus_bcma_block_read(struct b43_bus_dev *dev, void *buffer,
				    size_t count, u16 offset, u8 reg_width)
{
	bcma_block_read(dev->bdev, buffer, count, offset, reg_width);
}
static void b43_bus_bcma_block_write(struct b43_bus_dev *dev, const void *buffer,
				     size_t count, u16 offset, u8 reg_width)
{
	bcma_block_write(dev->bdev, buffer, count, offset, reg_width);
}

static void bwn_b43_bus_dev_init(struct b43_bus_dev *dev, struct bcma_device *core)
{
	dev->bus_type = B43_BUS_BCMA;
	dev->bdev = core;
	dev->bus_may_powerdown = b43_bus_bcma_bus_may_powerdown;
	dev->bus_powerup = b43_bus_bcma_bus_powerup;
	dev->device_is_enabled = b43_bus_bcma_device_is_enabled;
	dev->device_enable = b43_bus_bcma_device_enable;
	dev->device_disable = b43_bus_bcma_device_disable;
	dev->read16 = b43_bus_bcma_read16;
	dev->read32 = b43_bus_bcma_read32;
	dev->write16 = b43_bus_bcma_write16;
	dev->write32 = b43_bus_bcma_write32;
	dev->block_read = b43_bus_bcma_block_read;
	dev->block_write = b43_bus_bcma_block_write;
	dev->board_vendor = core->bus->boardinfo.vendor;
	dev->board_type = core->bus->boardinfo.type;
	dev->board_rev = core->bus->sprom.board_rev;
	dev->chip_id = core->bus->chipinfo.id;
	dev->chip_rev = core->bus->chipinfo.rev;
	dev->chip_pkg = core->bus->chipinfo.pkg;
	dev->bus_sprom = &core->bus->sprom;
	dev->core_id = core->id.id;
	dev->core_rev = core->id.rev;
}

/* ---- drivers/bcma/sprom.c: r8+ extraction ---- */
#define SPOFF(offset)	((offset) / sizeof(u16))

#define SPEX(_field, _offset, _mask, _shift)	\
	bus->sprom._field = ((sprom[SPOFF(_offset)] & (_mask)) >> (_shift))

#define SPEX32(_field, _offset, _mask, _shift)	\
	bus->sprom._field = ((((u32)sprom[SPOFF((_offset)+2)] << 16 | \
				sprom[SPOFF(_offset)]) & (_mask)) >> (_shift))

#define SPEX_ARRAY8(_field, _offset, _mask, _shift)	\
	do {	\
		SPEX(_field[0], _offset +  0, _mask, _shift);	\
		SPEX(_field[1], _offset +  2, _mask, _shift);	\
		SPEX(_field[2], _offset +  4, _mask, _shift);	\
		SPEX(_field[3], _offset +  6, _mask, _shift);	\
		SPEX(_field[4], _offset +  8, _mask, _shift);	\
		SPEX(_field[5], _offset + 10, _mask, _shift);	\
		SPEX(_field[6], _offset + 12, _mask, _shift);	\
		SPEX(_field[7], _offset + 14, _mask, _shift);	\
	} while (0)

static s8 sprom_extract_antgain(const u16 *in, u16 offset, u16 mask, u16 shift)
{
	u16 v;
	u8 gain;

	v = in[SPOFF(offset)];
	gain = (v & mask) >> shift;
	if (gain == 0xFF) {
		gain = 8; /* If unset use 2dBm */
	} else {
		/* Q5.2 Fractional part is stored in 0xC0 */
		gain = ((gain & 0xC0) >> 6) | ((gain & 0x3F) << 2);
	}

	return (s8)gain;
}

/* wl srom_var_init descriptors: revision 11 uses different MAC, FEM and
 * core calibration locations. Never run the revision-8 extractor on it. */
static void bcma_sprom_extract_r11(struct bcma_bus *bus, const u16 *sprom)
{
	struct ssb_sprom *s = &bus->sprom;
	int i, j;

	for (i = 0; i < 3; i++) {
		s->il0mac[2 * i] = sprom[72 + i] >> 8;
		s->il0mac[2 * i + 1] = sprom[72 + i] & 0xff;
	}
	s->board_rev = sprom[65];
	s->board_type = sprom[SPOFF(SSB_SPROM1_SPID)];
	s->boardflags_lo = sprom[66];
	s->boardflags_hi = sprom[67];
	s->boardflags = sprom[66] | (u32)sprom[67] << 16;
	s->boardflags2_lo = sprom[68];
	s->boardflags2_hi = sprom[69];
	s->boardflags2 = sprom[68] | (u32)sprom[69] << 16;
	s->boardflags3 = sprom[70] | (u32)sprom[71] << 16;
	s->alpha2[0] = sprom[75] >> 8;
	s->alpha2[1] = sprom[75] & 0xff;
	s->ant_available_bg = sprom[80] & 0xff;
	s->ant_available_a = sprom[80] >> 8;
	s->txchain = sprom[84] & 0xf;
	s->rxchain = (sprom[84] >> 4) & 0xf;
	s->antswitch = sprom[84] >> 8;
	s->femctrl = sprom[85] >> 11;
	s->fem.ghz2.tssipos = sprom[85] & 1;
	s->fem.ghz2.extpa_gain = (sprom[85] >> 1) & 7;
	s->fem.ghz2.pdet_range = (sprom[85] >> 4) & 31;
	s->fem.ghz5.tssipos = sprom[86] & 1;
	s->fem.ghz5.extpa_gain = (sprom[86] >> 1) & 7;
	s->fem.ghz5.pdet_range = (sprom[86] >> 4) & 31;
	s->antenna_gain.a0 = sprom_extract_antgain(sprom, 162, 0xff00, 8);
	s->antenna_gain.a1 = sprom_extract_antgain(sprom, 162, 0xff, 0);
	s->antenna_gain.a2 = sprom_extract_antgain(sprom, 164, 0xff00, 8);
	for (i = 0; i < 3; i++) {
		const u16 *c = sprom + 108 + 20 * i;
		struct ssb_sprom_core_pwr_info *p = &s->core_pwr_info[i];

		s->rxcal2g[i] = c[5] & 0xff;
		s->rxcal5gl[i] = c[5] >> 8;
		s->rxcal5gm[i] = c[4] & 0xff;
		s->rxcal5gh[i] = c[4] >> 8;
		p->maxpwr_2g = c[0] & 0xff;
		p->maxpwr_5gl = c[6] & 0xff;
		p->maxpwr_5g = c[6] >> 8;
		p->maxpwr_5gh = c[7] & 0xff;
		for (j = 0; j < 3; j++) {
			p->pa_2g[j] = c[1 + j];
			p->pa_5gl[j] = c[8 + j];
			p->pa_5g[j] = c[11 + j];
			p->pa_5gh[j] = c[14 + j];
		}
	}
}

static void bcma_sprom_extract_r8(struct bcma_bus *bus, const u16 *sprom)
{
	u16 v, o;
	int i;
	static const u16 pwr_info_offset[] = {
		SSB_SROM8_PWR_INFO_CORE0, SSB_SROM8_PWR_INFO_CORE1,
		SSB_SROM8_PWR_INFO_CORE2, SSB_SROM8_PWR_INFO_CORE3
	};
	BUILD_BUG_ON(ARRAY_SIZE(pwr_info_offset) !=
			ARRAY_SIZE(bus->sprom.core_pwr_info));

	for (i = 0; i < 3; i++) {
		v = sprom[SPOFF(SSB_SPROM8_IL0MAC) + i];
		*(((__be16 *)bus->sprom.il0mac) + i) = cpu_to_be16(v);
	}

	SPEX(board_rev, SSB_SPROM8_BOARDREV, ~0, 0);
	SPEX(board_type, SSB_SPROM1_SPID, ~0, 0);

	SPEX(txpid2g[0], SSB_SPROM4_TXPID2G01, SSB_SPROM4_TXPID2G0,
	     SSB_SPROM4_TXPID2G0_SHIFT);
	SPEX(txpid2g[1], SSB_SPROM4_TXPID2G01, SSB_SPROM4_TXPID2G1,
	     SSB_SPROM4_TXPID2G1_SHIFT);
	SPEX(txpid2g[2], SSB_SPROM4_TXPID2G23, SSB_SPROM4_TXPID2G2,
	     SSB_SPROM4_TXPID2G2_SHIFT);
	SPEX(txpid2g[3], SSB_SPROM4_TXPID2G23, SSB_SPROM4_TXPID2G3,
	     SSB_SPROM4_TXPID2G3_SHIFT);

	SPEX(txpid5gl[0], SSB_SPROM4_TXPID5GL01, SSB_SPROM4_TXPID5GL0,
	     SSB_SPROM4_TXPID5GL0_SHIFT);
	SPEX(txpid5gl[1], SSB_SPROM4_TXPID5GL01, SSB_SPROM4_TXPID5GL1,
	     SSB_SPROM4_TXPID5GL1_SHIFT);
	SPEX(txpid5gl[2], SSB_SPROM4_TXPID5GL23, SSB_SPROM4_TXPID5GL2,
	     SSB_SPROM4_TXPID5GL2_SHIFT);
	SPEX(txpid5gl[3], SSB_SPROM4_TXPID5GL23, SSB_SPROM4_TXPID5GL3,
	     SSB_SPROM4_TXPID5GL3_SHIFT);

	SPEX(txpid5g[0], SSB_SPROM4_TXPID5G01, SSB_SPROM4_TXPID5G0,
	     SSB_SPROM4_TXPID5G0_SHIFT);
	SPEX(txpid5g[1], SSB_SPROM4_TXPID5G01, SSB_SPROM4_TXPID5G1,
	     SSB_SPROM4_TXPID5G1_SHIFT);
	SPEX(txpid5g[2], SSB_SPROM4_TXPID5G23, SSB_SPROM4_TXPID5G2,
	     SSB_SPROM4_TXPID5G2_SHIFT);
	SPEX(txpid5g[3], SSB_SPROM4_TXPID5G23, SSB_SPROM4_TXPID5G3,
	     SSB_SPROM4_TXPID5G3_SHIFT);

	SPEX(txpid5gh[0], SSB_SPROM4_TXPID5GH01, SSB_SPROM4_TXPID5GH0,
	     SSB_SPROM4_TXPID5GH0_SHIFT);
	SPEX(txpid5gh[1], SSB_SPROM4_TXPID5GH01, SSB_SPROM4_TXPID5GH1,
	     SSB_SPROM4_TXPID5GH1_SHIFT);
	SPEX(txpid5gh[2], SSB_SPROM4_TXPID5GH23, SSB_SPROM4_TXPID5GH2,
	     SSB_SPROM4_TXPID5GH2_SHIFT);
	SPEX(txpid5gh[3], SSB_SPROM4_TXPID5GH23, SSB_SPROM4_TXPID5GH3,
	     SSB_SPROM4_TXPID5GH3_SHIFT);

	SPEX(boardflags_lo, SSB_SPROM8_BFLLO, ~0, 0);
	SPEX(boardflags_hi, SSB_SPROM8_BFLHI, ~0, 0);
	SPEX(boardflags2_lo, SSB_SPROM8_BFL2LO, ~0, 0);
	SPEX(boardflags2_hi, SSB_SPROM8_BFL2HI, ~0, 0);

	SPEX(alpha2[0], SSB_SPROM8_CCODE, 0xff00, 8);
	SPEX(alpha2[1], SSB_SPROM8_CCODE, 0x00ff, 0);

	/* Extract core's power info */
	for (i = 0; i < ARRAY_SIZE(pwr_info_offset); i++) {
		o = pwr_info_offset[i];
		SPEX(core_pwr_info[i].itssi_2g, o + SSB_SROM8_2G_MAXP_ITSSI,
			SSB_SPROM8_2G_ITSSI, SSB_SPROM8_2G_ITSSI_SHIFT);
		SPEX(core_pwr_info[i].maxpwr_2g, o + SSB_SROM8_2G_MAXP_ITSSI,
			SSB_SPROM8_2G_MAXP, 0);

		SPEX(core_pwr_info[i].pa_2g[0], o + SSB_SROM8_2G_PA_0, ~0, 0);
		SPEX(core_pwr_info[i].pa_2g[1], o + SSB_SROM8_2G_PA_1, ~0, 0);
		SPEX(core_pwr_info[i].pa_2g[2], o + SSB_SROM8_2G_PA_2, ~0, 0);

		SPEX(core_pwr_info[i].itssi_5g, o + SSB_SROM8_5G_MAXP_ITSSI,
			SSB_SPROM8_5G_ITSSI, SSB_SPROM8_5G_ITSSI_SHIFT);
		SPEX(core_pwr_info[i].maxpwr_5g, o + SSB_SROM8_5G_MAXP_ITSSI,
			SSB_SPROM8_5G_MAXP, 0);
		SPEX(core_pwr_info[i].maxpwr_5gh, o + SSB_SPROM8_5GHL_MAXP,
			SSB_SPROM8_5GH_MAXP, 0);
		SPEX(core_pwr_info[i].maxpwr_5gl, o + SSB_SPROM8_5GHL_MAXP,
			SSB_SPROM8_5GL_MAXP, SSB_SPROM8_5GL_MAXP_SHIFT);

		SPEX(core_pwr_info[i].pa_5gl[0], o + SSB_SROM8_5GL_PA_0, ~0, 0);
		SPEX(core_pwr_info[i].pa_5gl[1], o + SSB_SROM8_5GL_PA_1, ~0, 0);
		SPEX(core_pwr_info[i].pa_5gl[2], o + SSB_SROM8_5GL_PA_2, ~0, 0);
		SPEX(core_pwr_info[i].pa_5g[0], o + SSB_SROM8_5G_PA_0, ~0, 0);
		SPEX(core_pwr_info[i].pa_5g[1], o + SSB_SROM8_5G_PA_1, ~0, 0);
		SPEX(core_pwr_info[i].pa_5g[2], o + SSB_SROM8_5G_PA_2, ~0, 0);
		SPEX(core_pwr_info[i].pa_5gh[0], o + SSB_SROM8_5GH_PA_0, ~0, 0);
		SPEX(core_pwr_info[i].pa_5gh[1], o + SSB_SROM8_5GH_PA_1, ~0, 0);
		SPEX(core_pwr_info[i].pa_5gh[2], o + SSB_SROM8_5GH_PA_2, ~0, 0);
	}

	SPEX(fem.ghz2.tssipos, SSB_SPROM8_FEM2G, SSB_SROM8_FEM_TSSIPOS,
	     SSB_SROM8_FEM_TSSIPOS_SHIFT);
	SPEX(fem.ghz2.extpa_gain, SSB_SPROM8_FEM2G, SSB_SROM8_FEM_EXTPA_GAIN,
	     SSB_SROM8_FEM_EXTPA_GAIN_SHIFT);
	SPEX(fem.ghz2.pdet_range, SSB_SPROM8_FEM2G, SSB_SROM8_FEM_PDET_RANGE,
	     SSB_SROM8_FEM_PDET_RANGE_SHIFT);
	SPEX(fem.ghz2.tr_iso, SSB_SPROM8_FEM2G, SSB_SROM8_FEM_TR_ISO,
	     SSB_SROM8_FEM_TR_ISO_SHIFT);
	SPEX(fem.ghz2.antswlut, SSB_SPROM8_FEM2G, SSB_SROM8_FEM_ANTSWLUT,
	     SSB_SROM8_FEM_ANTSWLUT_SHIFT);

	SPEX(fem.ghz5.tssipos, SSB_SPROM8_FEM5G, SSB_SROM8_FEM_TSSIPOS,
	     SSB_SROM8_FEM_TSSIPOS_SHIFT);
	SPEX(fem.ghz5.extpa_gain, SSB_SPROM8_FEM5G, SSB_SROM8_FEM_EXTPA_GAIN,
	     SSB_SROM8_FEM_EXTPA_GAIN_SHIFT);
	SPEX(fem.ghz5.pdet_range, SSB_SPROM8_FEM5G, SSB_SROM8_FEM_PDET_RANGE,
	     SSB_SROM8_FEM_PDET_RANGE_SHIFT);
	SPEX(fem.ghz5.tr_iso, SSB_SPROM8_FEM5G, SSB_SROM8_FEM_TR_ISO,
	     SSB_SROM8_FEM_TR_ISO_SHIFT);
	SPEX(fem.ghz5.antswlut, SSB_SPROM8_FEM5G, SSB_SROM8_FEM_ANTSWLUT,
	     SSB_SROM8_FEM_ANTSWLUT_SHIFT);

	SPEX(ant_available_a, SSB_SPROM8_ANTAVAIL, SSB_SPROM8_ANTAVAIL_A,
	     SSB_SPROM8_ANTAVAIL_A_SHIFT);
	SPEX(ant_available_bg, SSB_SPROM8_ANTAVAIL, SSB_SPROM8_ANTAVAIL_BG,
	     SSB_SPROM8_ANTAVAIL_BG_SHIFT);
	SPEX(maxpwr_bg, SSB_SPROM8_MAXP_BG, SSB_SPROM8_MAXP_BG_MASK, 0);
	SPEX(itssi_bg, SSB_SPROM8_MAXP_BG, SSB_SPROM8_ITSSI_BG,
	     SSB_SPROM8_ITSSI_BG_SHIFT);
	SPEX(maxpwr_a, SSB_SPROM8_MAXP_A, SSB_SPROM8_MAXP_A_MASK, 0);
	SPEX(itssi_a, SSB_SPROM8_MAXP_A, SSB_SPROM8_ITSSI_A,
	     SSB_SPROM8_ITSSI_A_SHIFT);
	SPEX(maxpwr_ah, SSB_SPROM8_MAXP_AHL, SSB_SPROM8_MAXP_AH_MASK, 0);
	SPEX(maxpwr_al, SSB_SPROM8_MAXP_AHL, SSB_SPROM8_MAXP_AL_MASK,
	     SSB_SPROM8_MAXP_AL_SHIFT);
	SPEX(gpio0, SSB_SPROM8_GPIOA, SSB_SPROM8_GPIOA_P0, 0);
	SPEX(gpio1, SSB_SPROM8_GPIOA, SSB_SPROM8_GPIOA_P1,
	     SSB_SPROM8_GPIOA_P1_SHIFT);
	SPEX(gpio2, SSB_SPROM8_GPIOB, SSB_SPROM8_GPIOB_P2, 0);
	SPEX(gpio3, SSB_SPROM8_GPIOB, SSB_SPROM8_GPIOB_P3,
	     SSB_SPROM8_GPIOB_P3_SHIFT);
	SPEX(tri2g, SSB_SPROM8_TRI25G, SSB_SPROM8_TRI2G, 0);
	SPEX(tri5g, SSB_SPROM8_TRI25G, SSB_SPROM8_TRI5G,
	     SSB_SPROM8_TRI5G_SHIFT);
	SPEX(tri5gl, SSB_SPROM8_TRI5GHL, SSB_SPROM8_TRI5GL, 0);
	SPEX(tri5gh, SSB_SPROM8_TRI5GHL, SSB_SPROM8_TRI5GH,
	     SSB_SPROM8_TRI5GH_SHIFT);
	SPEX(rxpo2g, SSB_SPROM8_RXPO, SSB_SPROM8_RXPO2G,
	     SSB_SPROM8_RXPO2G_SHIFT);
	SPEX(rxpo5g, SSB_SPROM8_RXPO, SSB_SPROM8_RXPO5G,
	     SSB_SPROM8_RXPO5G_SHIFT);
	SPEX(rssismf2g, SSB_SPROM8_RSSIPARM2G, SSB_SPROM8_RSSISMF2G, 0);
	SPEX(rssismc2g, SSB_SPROM8_RSSIPARM2G, SSB_SPROM8_RSSISMC2G,
	     SSB_SPROM8_RSSISMC2G_SHIFT);
	SPEX(rssisav2g, SSB_SPROM8_RSSIPARM2G, SSB_SPROM8_RSSISAV2G,
	     SSB_SPROM8_RSSISAV2G_SHIFT);
	SPEX(bxa2g, SSB_SPROM8_RSSIPARM2G, SSB_SPROM8_BXA2G,
	     SSB_SPROM8_BXA2G_SHIFT);
	SPEX(rssismf5g, SSB_SPROM8_RSSIPARM5G, SSB_SPROM8_RSSISMF5G, 0);
	SPEX(rssismc5g, SSB_SPROM8_RSSIPARM5G, SSB_SPROM8_RSSISMC5G,
	     SSB_SPROM8_RSSISMC5G_SHIFT);
	SPEX(rssisav5g, SSB_SPROM8_RSSIPARM5G, SSB_SPROM8_RSSISAV5G,
	     SSB_SPROM8_RSSISAV5G_SHIFT);
	SPEX(bxa5g, SSB_SPROM8_RSSIPARM5G, SSB_SPROM8_BXA5G,
	     SSB_SPROM8_BXA5G_SHIFT);

	SPEX(pa0b0, SSB_SPROM8_PA0B0, ~0, 0);
	SPEX(pa0b1, SSB_SPROM8_PA0B1, ~0, 0);
	SPEX(pa0b2, SSB_SPROM8_PA0B2, ~0, 0);
	SPEX(pa1b0, SSB_SPROM8_PA1B0, ~0, 0);
	SPEX(pa1b1, SSB_SPROM8_PA1B1, ~0, 0);
	SPEX(pa1b2, SSB_SPROM8_PA1B2, ~0, 0);
	SPEX(pa1lob0, SSB_SPROM8_PA1LOB0, ~0, 0);
	SPEX(pa1lob1, SSB_SPROM8_PA1LOB1, ~0, 0);
	SPEX(pa1lob2, SSB_SPROM8_PA1LOB2, ~0, 0);
	SPEX(pa1hib0, SSB_SPROM8_PA1HIB0, ~0, 0);
	SPEX(pa1hib1, SSB_SPROM8_PA1HIB1, ~0, 0);
	SPEX(pa1hib2, SSB_SPROM8_PA1HIB2, ~0, 0);
	SPEX(cck2gpo, SSB_SPROM8_CCK2GPO, ~0, 0);
	SPEX32(ofdm2gpo, SSB_SPROM8_OFDM2GPO, ~0, 0);
	SPEX32(ofdm5glpo, SSB_SPROM8_OFDM5GLPO, ~0, 0);
	SPEX32(ofdm5gpo, SSB_SPROM8_OFDM5GPO, ~0, 0);
	SPEX32(ofdm5ghpo, SSB_SPROM8_OFDM5GHPO, ~0, 0);

	/* Extract the antenna gain values. */
	bus->sprom.antenna_gain.a0 = sprom_extract_antgain(sprom,
							   SSB_SPROM8_AGAIN01,
							   SSB_SPROM8_AGAIN0,
							   SSB_SPROM8_AGAIN0_SHIFT);
	bus->sprom.antenna_gain.a1 = sprom_extract_antgain(sprom,
							   SSB_SPROM8_AGAIN01,
							   SSB_SPROM8_AGAIN1,
							   SSB_SPROM8_AGAIN1_SHIFT);
	bus->sprom.antenna_gain.a2 = sprom_extract_antgain(sprom,
							   SSB_SPROM8_AGAIN23,
							   SSB_SPROM8_AGAIN2,
							   SSB_SPROM8_AGAIN2_SHIFT);
	bus->sprom.antenna_gain.a3 = sprom_extract_antgain(sprom,
							   SSB_SPROM8_AGAIN23,
							   SSB_SPROM8_AGAIN3,
							   SSB_SPROM8_AGAIN3_SHIFT);

	SPEX(leddc_on_time, SSB_SPROM8_LEDDC, SSB_SPROM8_LEDDC_ON,
	     SSB_SPROM8_LEDDC_ON_SHIFT);
	SPEX(leddc_off_time, SSB_SPROM8_LEDDC, SSB_SPROM8_LEDDC_OFF,
	     SSB_SPROM8_LEDDC_OFF_SHIFT);

	SPEX(txchain, SSB_SPROM8_TXRXC, SSB_SPROM8_TXRXC_TXCHAIN,
	     SSB_SPROM8_TXRXC_TXCHAIN_SHIFT);
	SPEX(rxchain, SSB_SPROM8_TXRXC, SSB_SPROM8_TXRXC_RXCHAIN,
	     SSB_SPROM8_TXRXC_RXCHAIN_SHIFT);
	SPEX(antswitch, SSB_SPROM8_TXRXC, SSB_SPROM8_TXRXC_SWITCH,
	     SSB_SPROM8_TXRXC_SWITCH_SHIFT);

	SPEX(opo, SSB_SPROM8_OFDM2GPO, 0x00ff, 0);

	SPEX_ARRAY8(mcs2gpo, SSB_SPROM8_2G_MCSPO, ~0, 0);
	SPEX_ARRAY8(mcs5gpo, SSB_SPROM8_5G_MCSPO, ~0, 0);
	SPEX_ARRAY8(mcs5glpo, SSB_SPROM8_5GL_MCSPO, ~0, 0);
	SPEX_ARRAY8(mcs5ghpo, SSB_SPROM8_5GH_MCSPO, ~0, 0);

	SPEX(rawtempsense, SSB_SPROM8_RAWTS, SSB_SPROM8_RAWTS_RAWTEMP,
	     SSB_SPROM8_RAWTS_RAWTEMP_SHIFT);
	SPEX(measpower, SSB_SPROM8_RAWTS, SSB_SPROM8_RAWTS_MEASPOWER,
	     SSB_SPROM8_RAWTS_MEASPOWER_SHIFT);
	SPEX(tempsense_slope, SSB_SPROM8_OPT_CORRX,
	     SSB_SPROM8_OPT_CORRX_TEMP_SLOPE,
	     SSB_SPROM8_OPT_CORRX_TEMP_SLOPE_SHIFT);
	SPEX(tempcorrx, SSB_SPROM8_OPT_CORRX, SSB_SPROM8_OPT_CORRX_TEMPCORRX,
	     SSB_SPROM8_OPT_CORRX_TEMPCORRX_SHIFT);
	SPEX(tempsense_option, SSB_SPROM8_OPT_CORRX,
	     SSB_SPROM8_OPT_CORRX_TEMP_OPTION,
	     SSB_SPROM8_OPT_CORRX_TEMP_OPTION_SHIFT);
	SPEX(freqoffset_corr, SSB_SPROM8_HWIQ_IQSWP,
	     SSB_SPROM8_HWIQ_IQSWP_FREQ_CORR,
	     SSB_SPROM8_HWIQ_IQSWP_FREQ_CORR_SHIFT);
	SPEX(iqcal_swp_dis, SSB_SPROM8_HWIQ_IQSWP,
	     SSB_SPROM8_HWIQ_IQSWP_IQCAL_SWP,
	     SSB_SPROM8_HWIQ_IQSWP_IQCAL_SWP_SHIFT);
	SPEX(hw_iqcal_en, SSB_SPROM8_HWIQ_IQSWP, SSB_SPROM8_HWIQ_IQSWP_HW_IQCAL,
	     SSB_SPROM8_HWIQ_IQSWP_HW_IQCAL_SHIFT);

	SPEX(bw40po, SSB_SPROM8_BW40PO, ~0, 0);
	SPEX(cddpo, SSB_SPROM8_CDDPO, ~0, 0);
	SPEX(stbcpo, SSB_SPROM8_STBCPO, ~0, 0);
	SPEX(bwduppo, SSB_SPROM8_BWDUPPO, ~0, 0);

	SPEX(tempthresh, SSB_SPROM8_THERMAL, SSB_SPROM8_THERMAL_TRESH,
	     SSB_SPROM8_THERMAL_TRESH_SHIFT);
	SPEX(tempoffset, SSB_SPROM8_THERMAL, SSB_SPROM8_THERMAL_OFFSET,
	     SSB_SPROM8_THERMAL_OFFSET_SHIFT);
	SPEX(phycal_tempdelta, SSB_SPROM8_TEMPDELTA,
	     SSB_SPROM8_TEMPDELTA_PHYCAL,
	     SSB_SPROM8_TEMPDELTA_PHYCAL_SHIFT);
	SPEX(temps_period, SSB_SPROM8_TEMPDELTA, SSB_SPROM8_TEMPDELTA_PERIOD,
	     SSB_SPROM8_TEMPDELTA_PERIOD_SHIFT);
	SPEX(temps_hysteresis, SSB_SPROM8_TEMPDELTA,
	     SSB_SPROM8_TEMPDELTA_HYSTERESIS,
	     SSB_SPROM8_TEMPDELTA_HYSTERESIS_SHIFT);
}

/* ---- b43/xmit.c: PLCP rate codes (rate memory init) ---- */
u8 b43_plcp_get_ratecode_cck(const u8 bitrate)
{
	switch (bitrate) {
	case B43_CCK_RATE_1MB:
		return 0x0A;
	case B43_CCK_RATE_2MB:
		return 0x14;
	case B43_CCK_RATE_5MB:
		return 0x37;
	case B43_CCK_RATE_11MB:
		return 0x6E;
	}
	B43_WARN_ON(1);
	return 0;
}
u8 b43_plcp_get_ratecode_ofdm(const u8 bitrate)
{
	switch (bitrate) {
	case B43_OFDM_RATE_6MB:
		return 0xB;
	case B43_OFDM_RATE_9MB:
		return 0xF;
	case B43_OFDM_RATE_12MB:
		return 0xA;
	case B43_OFDM_RATE_18MB:
		return 0xE;
	case B43_OFDM_RATE_24MB:
		return 0x9;
	case B43_OFDM_RATE_36MB:
		return 0xD;
	case B43_OFDM_RATE_48MB:
		return 0x8;
	case B43_OFDM_RATE_54MB:
		return 0xC;
	}
	B43_WARN_ON(1);
	return 0;
}

/* ---- firmware ---- */
static int bwn_b43_load_one(struct bwn_b43 *b, const char *name,
			    struct firmware *fw, struct b43_firmware_file *file)
{
	uint8_t *data;
	size_t len;
	int err;

	err = b->cfg.load_fw(b->cfg.cookie, name, &data, &len);
	if (err) {
		b43err(&b->wl, "firmware %s: error %d\n", name, err);
		return -err;
	}
	fw->data = data;
	fw->size = len;
	file->filename = name;
	file->data = fw;
	file->type = B43_FWTYPE_PROPRIETARY;
	return 0;
}

static void bwn_b43_release_one(struct bwn_b43 *b, struct firmware *fw,
				struct b43_firmware_file *file)
{
	if (fw->data != NULL)
		b->cfg.free_fw(b->cfg.cookie, __UNCONST(fw->data), fw->size);
	fw->data = NULL;
	fw->size = 0;
	file->data = NULL;
}

/* The AC-PHY's data tables; the PHY code keeps its own copy. */
static int bwn_b43_load_phy_tables(struct bwn_b43 *b)
{
	struct b43_firmware_file file;
	struct firmware fw;
	int err;

	err = bwn_b43_load_one(b, "v4/acphy2069", &fw, &file);
	if (err)
		return err;
	err = b43_ac_tables_load(&b->dev, fw.data, fw.size);
	if (err)
		b43err(&b->wl, "v4/acphy2069: bad PHY tables file\n");
	bwn_b43_release_one(b, &fw, &file);
	return err;
}

/*
 * b43_try_request_fw() for the supported cores: N-PHY rev 16-19/23, HT-PHY
 * rev 29 (BCM4331), AC-PHY rev 40-46 (BCM4360). The AC initvals pair is the
 * one wl carries for each rev; the acN prefix does not track the rev (41 is
 * ac2, 42 is ac1). Core rev >= 11 needs no PCM.
 */
static int bwn_b43_request_fw(struct bwn_b43 *b)
{
	struct b43_wldev *dev = &b->dev;
	u8 rev = dev->dev->core_rev;
	const char *ucode = NULL, *iv = NULL, *ivb = NULL;
	int err;

	if (dev->phy.type == B43_PHYTYPE_N &&
	    ((rev >= 16 && rev <= 19) || rev == 23)) {
		ucode = "v4/ucode16_mimo";
		iv = "v4/n0initvals16";
		ivb = "v4/n0bsinitvals16";
	} else if (dev->phy.type == B43_PHYTYPE_HT && rev == 29) {
		ucode = "v4/ucode29_mimo";
		iv = "v4/ht0initvals29";
		ivb = "v4/ht0bsinitvals29";
	} else if (dev->phy.type == B43_PHYTYPE_AC) {
		switch (rev) {
		case 40:
			ucode = "v4/ucode40"; iv = "v4/ac0initvals40";
			ivb = "v4/ac0bsinitvals40"; break;
		case 41:
			ucode = "v4/ucode41"; iv = "v4/ac2initvals41";
			ivb = "v4/ac2bsinitvals41"; break;
		case 42:
			ucode = "v4/ucode42"; iv = "v4/ac1initvals42";
			ivb = "v4/ac1bsinitvals42"; break;
		case 43:
			ucode = "v4/ucode43"; iv = "v4/ac3initvals43";
			ivb = "v4/ac3bsinitvals43"; break;
		case 46:
			ucode = "v4/ucode46"; iv = "v4/ac6initvals46";
			ivb = "v4/ac6bsinitvals46"; break;
		}
	} else {
		b43err(dev->wl, "no firmware mapping for core rev %u phy type %u\n",
		       rev, dev->phy.type);
		return -EOPNOTSUPP;
	}
	if (ucode == NULL) {
		b43err(dev->wl, "no firmware mapping for core rev %u phy type %u\n",
		       rev, dev->phy.type);
		return -EOPNOTSUPP;
	}
	if ((err = bwn_b43_load_one(b, ucode, &b->fw_ucode,
				    &dev->fw.ucode)) != 0 ||
	    (err = bwn_b43_load_one(b, iv, &b->fw_iv,
				    &dev->fw.initvals)) != 0 ||
	    (err = bwn_b43_load_one(b, ivb, &b->fw_ivb,
				    &dev->fw.initvals_band)) != 0)
		return err;
	if (dev->phy.type == B43_PHYTYPE_AC &&
	    (err = bwn_b43_load_phy_tables(b)) != 0)
		return err;
	dev->fw.pcm.data = NULL;
	dev->fw.pcm_request_failed = false;
	return 0;
}

struct bwn_b43 *bwn_b43_from_dev(struct b43_wldev *dev)
{
	return container_of(dev, struct bwn_b43, dev);
}

/* Called from b43_wireless_core_init() where upstream calls b43_dma_init(). */
int bwn_b43_dma_init(struct b43_wldev *dev)
{
	static const u16 unused[][2] = {
		{ B43_MMIO_DMA2_IRQ_MASK, B43_MMIO_DMA2_REASON },
		{ B43_MMIO_DMA3_IRQ_MASK, B43_MMIO_DMA3_REASON },
		{ B43_MMIO_DMA4_IRQ_MASK, B43_MMIO_DMA4_REASON },
		{ B43_MMIO_DMA5_IRQ_MASK, B43_MMIO_DMA5_REASON },
	};
	int err, i;

	/*
	 * Only engines 0 (RX) and 1 (TX) run, and only their reasons are read
	 * and acked. b43_chip_init() unmasks all six; a reason pending on an
	 * unused engine keeps the DMA summary bit of GEN_IRQ_REASON set, which
	 * on a level-triggered INTx line is an interrupt storm.
	 * Mask them and clear whatever is pending.
	 */
	for (i = 0; i < (int)__arraycount(unused); i++) {
		b43_write32(dev, unused[i][0], 0);
		b43_write32(dev, unused[i][1], b43_read32(dev, unused[i][1]));
	}
	if ((err = bwn_dma_rx_init(bwn_b43_from_dev(dev))) != 0)
		return err;
	return bwn_dma_tx_init(bwn_b43_from_dev(dev));
}

/* ---- entry points ---- */
static void bwn_b43_core(struct bcma_bus *bus, struct bcma_device *core,
			 const struct bwn_b43_core *c, u8 index)
{
	core->bus = bus;
	core->addr = c->addr;
	core->wrap = c->wrap;
	core->id.manuf = BCMA_MANUF_BCM;
	core->id.id = c->id;
	core->id.rev = c->rev;
	core->core_index = index;
}

/* Record a TX outcome for the softint; called with b->lock held. */
void bwn_txout_add(struct bwn_b43 *b, int type, bool acked, int attempts,
    int rate, uint16_t seq)
{
	u_int next = (b->txout_head + 1) % BWN_TXOUT_N;
	struct bwn_txout *o;

	if (next == b->txout_tail) {
		b->txout_lost++;	/* rate-control samples only */
		return;
	}
	o = &b->txout[b->txout_head];
	o->type = type;
	o->acked = acked;
	o->attempts = attempts > 255 ? 255 : attempts;
	o->rate = rate;
	o->seq = seq;
	b->txout_head = next;
}

/*
 * The kernel-locked half of the interrupt: hand the received frames and
 * TX outcomes the MPSAFE handler collected to the BSD side (net80211, rate
 * control, OACTIVE, BARs), outside b->lock.
 */
static void bwn_b43_softint(void *arg)
{
	struct bwn_b43 *b = arg;
	struct bwn_txout out[BWN_TXOUT_N];
	struct mbuf *q, *m;
	u_int n = 0, i;

	bwn_spin_enter(b->lock);
	q = b->rxq;
	b->rxq = NULL;
	b->rxq_tail = &b->rxq;
	b->rxq_len = 0;
	while (b->txout_tail != b->txout_head) {
		out[n++] = b->txout[b->txout_tail];
		b->txout_tail = (b->txout_tail + 1) % BWN_TXOUT_N;
	}
	bwn_spin_exit(b->lock);

	for (i = 0; i < n; i++) {
		if (out[i].type == BWN_TXOUT_DROP) {
			if (b->cfg.ampdu_drop != NULL)
				b->cfg.ampdu_drop(b->cfg.cookie, out[i].seq);
		} else if (b->cfg.tx_done != NULL)
			b->cfg.tx_done(b->cfg.cookie, out[i].acked,
			    out[i].attempts, out[i].rate);
	}
	while ((m = q) != NULL) {
		uint32_t tag = m->m_pkthdr.csum_data;

		q = m->m_nextpkt;
		m->m_nextpkt = NULL;
		m->m_pkthdr.csum_data = 0;
		b->cfg.rx(b->cfg.cookie, m, (int16_t)(tag & 0xffff),
		    (int)((tag >> 16) & 0xff), (int)(tag >> 24));
	}
}

struct bwn_b43 *bwn_b43_attach(const struct bwn_b43_cfg *cfg)
{
	struct bwn_b43 *b;
	struct bcma_bus *bus;
	int err;

	b = kzalloc(sizeof(*b), GFP_KERNEL);
	b->cfg = *cfg;
	bus = &b->bus;
	b->lock = bwn_spin_alloc();
	bus->lock = bwn_spin_alloc();
	b->rxq_tail = &b->rxq;
	b->si = bwn_softint_establish(bwn_b43_softint, b);

	b->host.memt = cfg->memt;
	b->host.memh = cfg->memh;
	b->host.cookie = cfg->cookie;
	b->host.conf_write = cfg->conf_write;
	b->host.conf_read = cfg->conf_read;
	bus->hosttype = BCMA_HOSTTYPE_PCI;
	b->pci.vendor = cfg->pci_vendor;
	b->pci.device = cfg->pci_device;
	b->pci.subsystem_vendor = cfg->board_vendor;
	b->pci.subsystem_device = cfg->board_type;
	bus->host_pci = &b->pci;
	bus->host = &b->host;
	bus->chipinfo.id = cfg->chip_id;
	bus->chipinfo.rev = cfg->chip_rev;
	bus->chipinfo.pkg = cfg->chip_pkg;
	bus->boardinfo.vendor = cfg->board_vendor;
	bus->boardinfo.type = cfg->board_type;

	bwn_b43_core(bus, &b->cc, &cfg->cc, 0);
	bwn_b43_core(bus, &b->d11, &cfg->d11, 1);
	bwn_b43_core(bus, &b->pcie, &cfg->pcie, 2);
	/* PCIe Gen2 (core 0x83c) has BAR0 window 2 at config 0x70, not 0xAC.
	 * See docs/core.md, "BAR0 windows and core switching". */
	bus->win2 = cfg->pcie.id == 0x83c ? BCMA_PCIE2_BAR0_WIN2 :
	    BCMA_PCI_BAR0_WIN2;
	bus->drv_cc.core = &b->cc;
	bus->drv_cc.pmu.core = &b->cc;	/* no separate PMU core on this chip */
	bus->drv_cc.capabilities = bcma_cc_read32(&bus->drv_cc, BCMA_CC_CAP);
	bus->drv_cc.status = bcma_cc_read32(&bus->drv_cc, BCMA_CC_CHIPSTAT);

	/* drivers/bcma bcma_pmu_workarounds(): the BCM4331 transmits through
	 * external PAs, whose lines share pins with the SPROM. */
	if (bus->chipinfo.id == BCMA_CHIP_ID_BCM4331) {
		u32 v = bcma_cc_read32(&bus->drv_cc, BCMA_CC_CHIPCTL);

		v |= BCMA_CHIPCTL_4331_EXTPA_EN;
		if (bus->chipinfo.pkg == 9 || bus->chipinfo.pkg == 11)
			v |= BCMA_CHIPCTL_4331_EXTPA_ON_GPIO2_5;
		else if (bus->chipinfo.rev > 0)
			v |= BCMA_CHIPCTL_4331_EXTPA_EN2;
		bcma_cc_write32(&bus->drv_cc, BCMA_CC_CHIPCTL, v);
	}

	bus->sprom.revision = cfg->sprom[cfg->sprom_words - 1] & 0xFF;
	if (bus->sprom.revision == 11)
		bcma_sprom_extract_r11(bus, cfg->sprom);
	else
		bcma_sprom_extract_r8(bus, cfg->sprom);

	bwn_b43_bus_dev_init(&b->busdev, &b->d11);

	b->hw.priv = &b->wl;
	b->hw.wiphy = &b->wiphy;
	b->chan.band = NL80211_BAND_2GHZ;
	b->chan.center_freq = 2412;
	b->chan.hw_value = 1;
	b->hw.conf.chandef.chan = &b->chan;
	b->hw.conf.chandef.width = NL80211_CHAN_WIDTH_20_NOHT;
	b->hw.conf.chandef.center_freq1 = 2412;

	b->wl.hw = &b->hw;
	memcpy(b->wl.mac_addr, bus->sprom.il0mac, ETH_ALEN);
	b->wl.if_type = NL80211_IFTYPE_STATION;
	b->dev.dev = &b->busdev;
	b->dev.wl = &b->wl;
	b->dev.use_pio = false;
	b->dev.bad_frames_preempt = false;
	b->dev.qos_enabled = false;
	b->dev.hwcrypto_enabled = false;

	err = bwn_b43_wireless_core_attach(&b->dev);
	if (err) {
		b43err(&b->wl, "core attach failed: %d\n", err);
		kfree(b);
		return NULL;
	}
	b->wl.current_dev = &b->dev;
	return b;
}

void bwn_b43_describe(struct bwn_b43 *b, char *buf, size_t len)
{
	struct b43_phy *phy = &b->dev.phy;

	snprintf(buf, len, "core rev %u, phy type %u rev %u analog %u, "
	    "radio 0x%04x rev %u, 2GHz %d 5GHz %d, board 0x%04x/0x%04x rev 0x%04x",
	    b->busdev.core_rev, phy->type, phy->rev, phy->analog,
	    phy->radio_ver, phy->radio_rev, phy->supports_2ghz,
	    phy->supports_5ghz, b->busdev.board_vendor, b->busdev.board_type,
	    b->busdev.board_rev);
}

static void	bwn_wl_uparity_bmac(struct b43_wldev *);
static void	bwn_wl_uparity_up(struct b43_wldev *);

int bwn_b43_init(struct bwn_b43 *b)
{
	int err;

	err = bwn_b43_request_fw(b);
	if (err)
		goto out;
	err = bwn_b43_wireless_core_init(&b->dev);
	if (err == 0)
		bwn_wl_uparity_bmac(&b->dev);
out:
	bwn_b43_release_one(b, &b->fw_ucode, &b->dev.fw.ucode);
	bwn_b43_release_one(b, &b->fw_iv, &b->dev.fw.initvals);
	bwn_b43_release_one(b, &b->fw_ivb, &b->dev.fw.initvals_band);
	return err;
}

/*
 * Before suspend power-down: mask chip interrupts and drop the core below
 * STARTED so the interrupt path, watchdog and TX stop touching registers.
 * bwn_b43_resume() reinitializes.
 */
void bwn_b43_quiesce(struct bwn_b43 *b)
{
	struct b43_wldev *dev = &b->dev;

	bwn_spin_enter(b->lock);
	if (b43_status(dev) >= B43_STAT_INITIALIZED)
		b43_write32(dev, B43_MMIO_GEN_IRQ_MASK, 0);
	b43_set_status(dev, B43_STAT_INITIALIZED);
	bwn_spin_exit(b->lock);
}

int bwn_b43_resume(struct bwn_b43 *b, bool promisc)
{
	int err;

	/*
	 * Linux runs b43_wireless_core_exit() between two inits; here exit is a
	 * stub and the DMA rings are kept (bwn_dma_*_init() allocate only when
	 * !ready), so mark the core uninitialised and run init and start again.
	 * Under the lock: an interrupt handler past its status check would
	 * otherwise go on reading a core that init is about to reset (a read
	 * of a core in reset never completes; on a shared INTx line the
	 * handler runs at any time).
	 */
	bwn_spin_enter(b->lock);
	b43_set_status(&b->dev, B43_STAT_UNINIT);
	bwn_spin_exit(b->lock);
	/* The BAR0 windows are back on ChipCommon after resume. */
	bwn_spin_enter(b->bus.lock);
	b->bus.mapped_core = NULL;
	bwn_spin_exit(b->bus.lock);
	if ((err = bwn_b43_init(b)) != 0)
		return err;
	bwn_b43_start(b, promisc);
	return 0;
}

int bwn_bmc_loopback;	/* hw.bwn.bmcloop: BMC TX->RX loopback (test aid) */
int bwn_frame_off;
	/* hw.bwn.frameoff: TX frame position in the slot, 0 = default 128 */
int bwn_toe_prefix = 2;
	/* hw.bwn.toe: byte 0 of the 4-byte TX DMA prefix (TSOInfo). wl's
	 * wlc_toe_add_hdr pushes {0x02,0,0,0} on every frame for corerev > 39.
	 * 2 = wl, 0 = all zeros. */
int bwn_frameid_wl = 1;
	/* hw.bwn.frameid: TxFrameID layout. 1 = wl, (seq << 5) | fifo with
	 * bits 3-4 and 15 zero; 0 = (slot << 3) | fifo, which sets the
	 * reserved bits 3-4 for slot >= 1. */
int bwn_tx_force = 0;
	/* hw.bwn.txforce: debug aid, writes the RFSEQ trigger (PHY 0x402)
	 * around the TX doorbell. 1 = 0x491D after, 2 = 0x0001 after,
	 * 3 = 0x491D before and after, 0 = off. */
int bwn_txpwr_loop = 0;
	/* hw.bwn.txloop: 1 = wl's closed TX power loop. Off by default: the
	 * PA detector reads zero, so the ucode rails PwrIdx to 0 and rates of
	 * 36 Mb/s and up stop reaching the AP; 0 applies the fixed index.
	 * See docs/core.md, "TX power". */
int bwn_tx_flushread = 0;
	/* hw.bwn.txflush: wl's per-frame read of 0x120 after the TX doorbell
	 * (a PCIe posted-write flush). Off by default: it costs ~30 us per
	 * frame and the doorbell is the last write before the status. */
int bwn_wlup_mask = 0xf;
	/* hw.bwn.wlupmask: wl up-path writes b43 lacks (corerev >= 40), one
	 * bit each, all on by default:
	 *   0x1 MMIO 0xa00 bit 0 cleared at the end of wlc_up
	 *   0x2 SHM 0x78c/0x78e/0x790 = MAC address, three LE words
	 *   0x4 MMIO 0x24 = 0x10000 (b43 writes the legacy 0x1FC00)
	 *   0x8 MMIO 0x688 &= 0xfff
	 * See docs/core.md, "wl up-path parity writes". */

/* wlc_bmac_init part of hw.bwn.wlupmask. Runs after
 * bwn_b43_wireless_core_init(), not in bwn_bmc_init(): b43_chip_init()
 * writes its 0x24 mask after the BMC init, and wl's value must win. */
static void
bwn_wl_uparity_bmac(struct b43_wldev *dev)
{
	const u8 *mac = dev->wl->mac_addr;

	if (bwn_wlup_mask == 0 || dev->dev->core_rev < 40)
		return;
	if (bwn_wlup_mask & 0x4)
		b43_write32(dev, 0x24, 0x00010000);
	if (bwn_wlup_mask & 0x8)
		b43_write16(dev, 0x688, b43_read16(dev, 0x688) & 0xfff);
	if (bwn_wlup_mask & 0x2) {
		b43_shm_write16(dev, B43_SHM_SHARED, 0x78c,
		    mac[0] | (uint16_t)mac[1] << 8);
		b43_shm_write16(dev, B43_SHM_SHARED, 0x78e,
		    mac[2] | (uint16_t)mac[3] << 8);
		b43_shm_write16(dev, B43_SHM_SHARED, 0x790,
		    mac[4] | (uint16_t)mac[5] << 8);
	}
	b43info(dev->wl, "wl uparity bmac: mask 0x%x (0x24 %s, 0x688 %s, "
	    "SHM[78c-790] %s; 0x688 now %04x)\n",
	    bwn_wlup_mask,
	    (bwn_wlup_mask & 0x4) ? "0x10000" : "skipped",
	    (bwn_wlup_mask & 0x8) ? "clear-top-nibble" : "skipped",
	    (bwn_wlup_mask & 0x2) ? "MAC" : "skipped",
	    b43_read16(dev, 0x688));
}

/* wlc_up part of hw.bwn.wlupmask (bit 0): wl's last up-path register
 * write, with the MAC running; called at the end of bwn_b43_start(). */
static void
bwn_wl_uparity_up(struct b43_wldev *dev)
{
	uint16_t v;

	if (dev->dev->core_rev < 40 || (bwn_wlup_mask & 0x1) == 0)
		return;
	v = b43_read16(dev, 0xa00);
	if (v & 1) {
		b43_write16(dev, 0xa00, v & ~1);
		v = b43_read16(dev, 0xa00);
	}
	b43info(dev->wl, "wl uparity up: 0xa00 now %04x\n", v);
}

/* For the hw.bwn.bmcloop sysctl: if_bwn_pci.c cannot include the private
 * header (it pulls in linux/ includes). */
void
bwn_b43_bmc_reinit(struct bwn_b43 *b)
{
	bwn_bmc_init(&b->dev);
}

/*
 * wl wlc_bmac_bmc_init() with bmc_params_42 (512-byte buffers, TPL FIFO 7 =
 * 42 buffers, TX FIFO minbufs 32, full_thresh 11). For corerev >= 40 the
 * FIFOs live in the buffer manager; wl runs this instead of
 * wlc_corerev_fifofixup(). See docs/core.md, "Buffer manager (BMC) init".
 * Registers (wl d11.h): 0x520 XmtFIFOFullThreshold, 0x530 PsmMSDUAccess,
 * 0x532/0x534/0x536 MSDUEntryBufCnt/StartIdx/EndIdx, 0x540 BMCCTL,
 * 0x542 BMCConfig, 0x548 BMCCmd, 0x54a/0x54c BMCMax/MinBuffers,
 * 0x54e BMCAllocCtl, 0x550 BMCDescrLen.
 */
void bwn_bmc_init(struct b43_wldev *dev)
{
	static const int bmc_fifo_list[7] = {7, 0, 1, 2, 3, 4, 5};
	const u16 tplbuf = 42;		/* D11MAC_BMC_TPL_BYTES (21 KB) / 512 */
	/* D11AC_TXH_LEN 124 / SHORT 20, minus FCS and AMPDU delimiter */
	const u16 buf_desclen = ((124 - 4 - 4) << 8) | (20 - 4 - 4);
	u32 bmc_ctl, machwcap;
	u16 bmc_nbufs;
	int i;

	/* wl 6.30.223.271: (machwcap >> 1) & 0xffc, the TXFSZ field times 4. */
	machwcap = b43_read32(dev, 0x15c);
	bmc_nbufs = (machwcap >> 1) & 0xffc;

	b43_write16(dev, 0x542, bmc_nbufs);		/* BMCConfig */
	/*
	 * INITREQ (bit 0) with TX buffer size code 1 = 512 B (bit 2); the
	 * accounting above assumes 512 B. hw.bwn.bmcloop adds LOOPBACK (bit 1),
	 * which loops TX frames back into the RX path.
	 */
	bmc_ctl = (bwn_bmc_loopback << 1) | (1 << 2) | (1 << 0);
	b43_write16(dev, 0x540, bmc_ctl);		/* BMCCTL */
	for (i = 0; i < 200; i++) {
		if (!(b43_read16(dev, 0x540) & (1 << 0)))
			break;
		DELAY(10);
	}
	if (b43_read16(dev, 0x540) & (1 << 0))
		b43err(dev->wl, "BMC init not done\n");

	for (i = 0; i < 7; i++) {
		int fifo = bmc_fifo_list[i];
		u16 maxbufs, minbufs, full_thresh, alloc_cnt, alloc_thresh;

		if (fifo == 7) {	/* template FIFO: full, static */
			maxbufs = minbufs = full_thresh = tplbuf;
			alloc_cnt = minbufs;
			alloc_thresh = alloc_cnt - 4;
		} else {
			maxbufs = bmc_nbufs - tplbuf;
			minbufs = 32;
			full_thresh = 11;
			alloc_cnt = 2 * full_thresh;
			alloc_thresh = alloc_cnt - 4;
		}
		b43_write16(dev, 0x54a, maxbufs);
		b43_write16(dev, 0x54c, minbufs);
		b43_write16(dev, 0x520, full_thresh);
		b43_write16(dev, 0x54e,
			    (alloc_thresh << 8) | alloc_cnt);
		b43_write16(dev, 0x550, buf_desclen);
		b43_write16(dev, 0x548, fifo | (1 << 4));	/* enable */
	}

	/* template MSDU entries */
	for (i = 0; i < tplbuf; i++) {
		int end_idx = (i + 2 >= tplbuf) ? tplbuf - 1 : i + 2;
		int j;

		b43_write16(dev, 0x534, i);
		b43_write16(dev, 0x536, end_idx);
		b43_write16(dev, 0x532, end_idx - i + 1);
		b43_write16(dev, 0x530,
			    (1 << 15) | (i << 4) | 7);	/* TPL FIFO 7 */
		for (j = 0; j < 200; j++) {
			if (!(b43_read16(dev, 0x530) & (1 << 15)))
				break;
			DELAY(10);
		}
	}

	/*
	 * The part of wl's wlc_coreinit() tail after wlc_bmac_bmc_init() that
	 * b43 lacks; b43_wireless_core_init() writes the rest later.
	 * M_MACHW_VER is the ucode's rev gate, M_MBURST_SIZE its frameburst
	 * cap; intrcvlazy IRL_FC(1) raises one RX interrupt per frame.
	 */
	b43_shm_write16(dev, B43_SHM_SHARED, 0x80, 8);	/* M_MBURST_SIZE */
	b43_shm_write16(dev, B43_SHM_SHARED, 0x5c, 10);	/* M_MAX_ANTCNT */
	b43_write32(dev, 0x100, 0x01000000);		/* intrcvlazy */
	b43_write32(dev, B43_MMIO_TSF_CFP_REP, 0x80000000);	/* bcnint_us << CBI */
	b43_write32(dev, B43_MMIO_TSF_CFP_START, 0x02000000);	/* bcnint_us */
	b43_write32(dev, B43_MMIO_GEN_IRQ_REASON, 0x4000);	/* clear MI_GP1 */
	b43_shm_write16(dev, B43_SHM_SHARED, 0x16,	/* M_MACHW_VER */
			dev->dev->core_rev);
	b43_write16(dev, 0x69c, 1);			/* ifs_aifsn = EDCF_AIFSN_MIN */

	b43info(dev->wl, "BMC init done: %u buffers of 512 B, machwcap 0x%08x (coreinit tail applied)\n",
		bmc_nbufs, machwcap);
}


void bwn_b43_start(struct bwn_b43 *b, bool promisc)
{
	b->wl.operating = true;
	b->wl.if_type = NL80211_IFTYPE_STATION;
	b->wl.filter_flags = FIF_BCN_PRBRESP_PROMISC;
	if (promisc)
		b->wl.filter_flags |= FIF_OTHER_BSS | FIF_CONTROL;
	

	if (b->dev.dev->core_rev >= 40) {
		/* The BMC is initialised in b43_upload_microcode(), before the
		 * PSM starts, as in wl; post the RX ring to the engine. */
		bwn_spin_enter(b->lock);
		bwn_dma_rx_post(b);
		bwn_spin_exit(b->lock);
	}
	bwn_b43_wireless_core_start(&b->dev);
	/* wl's last up-path register write; keep it last. */
	bwn_wl_uparity_up(&b->dev);
}

void bwn_b43_bssid(struct bwn_b43 *b, const uint8_t *bssid)
{
	bwn_b43_set_bssid(&b->dev, bssid);
}

void bwn_b43_rx_stats(struct bwn_b43 *b, unsigned long *frames,
		      unsigned long *dropped)
{
	*frames = b->rx_frames;
	*dropped = b->rx_dropped;
}

void bwn_b43_mcast_stats(struct bwn_b43 *b, unsigned long *seen,
			 unsigned long *decerr, unsigned long *dec)
{
	*seen = b->rx_mcast;
	*decerr = b->rx_mcast_decerr;
	*dec = b->rx_mcast_dec;
}

void bwn_b43_tx_stats(struct bwn_b43 *b, unsigned long *queued,
		      unsigned long *acked, unsigned long *failed)
{
	*queued = b->tx_queued;
	*acked = b->tx_acked;
	*failed = b->tx_failed;
}

void bwn_b43_tx_progress(struct bwn_b43 *b, u_int *pending,
			 unsigned long *done)
{
	bwn_spin_enter(b->lock);
	*pending = b->tx.used;
	*done = b->tx_acked + b->tx_failed;
	bwn_spin_exit(b->lock);
}

void bwn_b43_rx_ft(struct bwn_b43 *b, unsigned long *ft)
{
	for (int i = 0; i < 4; i++)
		ft[i] = b->rx_ft[i];
}

void bwn_b43_prof_add(struct bwn_b43 *b, int slot, uint64_t cyc)
{
	b->prof[slot].cyc += cyc;
	b->prof[slot].n++;
}

void bwn_b43_prof(struct bwn_b43 *b, char *buf, size_t len, bool reset)
{
	static const char *const nm[BWN_PROF_N] = { "intr", "rx", "txs",
	    "start", "encap", "qtx" };
	size_t n = 0;
	int i;

	/* Cumulative calls and microseconds; assumes a 1.6 GHz TSC. */
	for (i = 0; i < BWN_PROF_N && n < len; i++)
		n += snprintf(buf + n, len - n, "%s%s %lu %lu",
		    i ? " " : "", nm[i], b->prof[i].n,
		    (unsigned long)(b->prof[i].cyc / 1600));
	if (reset)
		memset(b->prof, 0, sizeof(b->prof));
}

unsigned long bwn_b43_rx_wide(struct bwn_b43 *b)
{
	return b->rx_wide;
}

void bwn_b43_rx_mcs(struct bwn_b43 *b, char *buf, size_t len)
{
	size_t n;
	int w, m;

	n = snprintf(buf, len, "retry %lu;", b->rx_retry);
	for (w = 0; w < 2 && n < len; w++) {
		n += snprintf(buf + n, len - n, " %d:", w ? 40 : 20);
		for (m = 0; m < 16 && n < len; m++)
			if (b->rx_htmcs[w][m] != 0)
				n += snprintf(buf + n, len - n, " m%d=%lu", m,
				    b->rx_htmcs[w][m]);
	}
	for (w = 0; w < 3 && n < len; w++) {
		n += snprintf(buf + n, len - n, " vht%d:", 20 << w);
		for (m = 0; m < 10 && n < len; m++)
			if (b->rx_vhtmcs[w][m] != 0)
				n += snprintf(buf + n, len - n, " m%d=%lu", m,
				    b->rx_vhtmcs[w][m]);
	}
}

int bwn_b43_bw(struct bwn_b43 *b)
{
	static const int mhz[3] = { 20, 40, 80 };

	return mhz[b43_chspec_bwidx(b->dev.phy.chanspec)];
}

unsigned long bwn_b43_tx_rc_queued(struct bwn_b43 *b)
{

	return b->tx_rc_queued;
}

void bwn_b43_irq_stats(struct bwn_b43 *b, struct bwn_irq_stats *s)
{
	struct b43_wldev *dev;
	int i;

	memset(s, 0, sizeof(*s));
	if (b == NULL)
		return;
	dev = &b->dev;
	s->entries = dev->irq_entries;
	s->early = dev->irq_early;
	s->lost = b->irq_lost;
	s->reason = dev->irq_reason;
	s->mask = dev->irq_mask;
	for (i = 0; i < 6; i++)
		s->dma_reason[i] = dev->dma_reason[i];
	s->rx_cur = b->rx.cur;
	s->rx_fullring = b->rx_fullring;
	if (b43_status(dev) < B43_STAT_STARTED)
		return;
	/*
	 * Live state through the normal accessors, so the core window is
	 * switched as for any access. Safe from a sysctl: plain reads, the MAC
	 * is not suspended.
	 */
	s->mask_read = b43_read32(dev, B43_MMIO_GEN_IRQ_MASK);
	s->txctl = bwn_tx_reg_read(b, B43_DMA64_TXCTL);
	s->txindex = bwn_tx_reg_read(b, B43_DMA64_TXINDEX);
	s->txstatus = bwn_tx_reg_read(b, B43_DMA64_TXSTATUS);
	s->txerror = bwn_tx_reg_read(b, B43_DMA64_TXERROR);
	for (i = 0; i < 4; i++)
		s->xmitstat[i] = b43_read32(dev, B43_MMIO_XMITSTAT_0 + 4 * i);
	s->ring_head = b->tx.head;
	s->ring_tail = b->tx.tail;
	s->ring_used = b->tx.used;
	s->rxstatus = bwn_rx_reg_read(b, B43_DMA64_RXSTATUS);
	s->rxindex = bwn_rx_reg_read(b, B43_DMA64_RXINDEX);
}

int bwn_b43_set_channel(struct bwn_b43 *b, int ch, bool ghz5)
{
	return bwn_b43_set_channel_bw(b, ch, ghz5, 20, 0);
}

/*
 * wl wlc_bmac_ifsctl_edcrs_set (AC-PHY): the 20 MHz subbands the MAC's
 * CRS/ED logic watches. 0x6c6 is the primary/all mask (0x0303 at 40,
 * 0x0f0f at 80), 0x6c8's low nibble the secondary subbands. The 20 MHz
 * values are saved before the first wide switch and restored after.
 * PHY 0x42 bit 15 is wl's scrambler dynamic-bandwidth enable.
 */
static void bwn_b43_ifs_bw(struct bwn_b43 *b)
{
	struct b43_wldev *dev = &b->dev;
	u16 cs = dev->phy.chanspec, sb = B43_CHSPEC_SB(cs);

	switch (cs & B43_CHSPEC_BW_MASK) {
	case B43_CHSPEC_BW_40:
	case B43_CHSPEC_BW_80:
		if (!b->ifs_saved) {
			b->ifs_6c6 = b43_read16(dev, 0x6c6);
			b->ifs_6c8 = b43_read16(dev, 0x6c8);
			b->ifs_saved = true;
		}
		if ((cs & B43_CHSPEC_BW_MASK) == B43_CHSPEC_BW_40) {
			b43_write16(dev, 0x6c8, (b->ifs_6c8 & 0xf0f0) |
			    (sb ? 0x1 : 0x2));
			b43_write16(dev, 0x6c6, (b->ifs_6c6 & 0xf0f0) | 0x0303);
		} else {
			b43_write16(dev, 0x6c8, (b->ifs_6c8 & 0xf0f0) |
			    (sb < 2 ? 0xc : 0x3));
			b43_write16(dev, 0x6c6, (b->ifs_6c6 & 0xf0f0) | 0x0f0f);
		}
		b43_phy_maskset(dev, 0x42, 0x7fff, 0x8000);
		break;
	default:
		if (b->ifs_saved) {
			b43_write16(dev, 0x6c8, b->ifs_6c8);
			b43_write16(dev, 0x6c6, b->ifs_6c6);
			b->ifs_saved = false;
		}
		break;
	}
}

int bwn_b43_set_channel_bw(struct bwn_b43 *b, int ch, bool ghz5, int bw,
    int center)
{
	u16 cs;
	bool wide;
	int err;

	/*
	 * The d11ac chanspec (b43_switch_channel writes it to M_CURCHANNEL,
	 * the PHY tunes its center row, TX headers carry it). Primary `ch`
	 * sits in the block around `center`; the sideband is its 20 MHz
	 * index from the bottom.
	 */
	cs = ch | B43_CHSPEC_BW_20;
	if (ghz5 && b->dev.dev->core_rev >= 40 && (bw == 40 || bw == 80)) {
		int lo = center - (bw == 40 ? 2 : 6);

		if (ch < lo || ch > center + (bw == 40 ? 2 : 6) ||
		    (ch - lo) % 4 != 0)
			return -EINVAL;
		cs = center | ((ch - lo) / 4) << 8 |
		    (bw == 40 ? B43_CHSPEC_BW_40 : B43_CHSPEC_BW_80);
	}
	if (ghz5)
		cs |= B43_CHSPEC_5G;
	b->dev.phy.chanspec = cs;

	if (ghz5) {
		/* 36-165, DFS band 52-144 included: see the note in
		 * bwn_attach_net80211() about there being no CAC. */
		if (ch < 36 || ch > 165)
			return -EINVAL;
	} else if (ch < 1 || ch > 14) {
		return -EINVAL;
	}

	/*
	 * b43_current_band() and b43_nphy_channel_setup() both read the band
	 * off this channel, so it has to be set before the switch, not after.
	 */
	b->chan.hw_value = ch;
	b->chan.band = ghz5 ? NL80211_BAND_5GHZ : NL80211_BAND_2GHZ;
	if (ghz5)
		b->chan.center_freq = 5000 + 5 * ch;
	else
		b->chan.center_freq = (ch == 14) ? 2484 : 2407 + 5 * ch;
	b->hw.conf.chandef.center_freq1 = b->chan.center_freq;
	/*
	 * A 40/80 MHz switch moves the core's PHY clock: like wl
	 * (wlc_do_chanswitch), only with the MAC suspended.
	 */
	wide = (cs & B43_CHSPEC_BW_MASK) != B43_CHSPEC_BW_20 ||
	    b->ifs_saved;
	if (wide)
		b43_mac_suspend(&b->dev);
	err = b43_switch_channel(&b->dev, ch);
	if (err == 0 && wide)
		bwn_b43_ifs_bw(b);
	if (wide)
		b43_mac_enable(&b->dev);
	/* 5 GHz: short slot; 2.4 GHz: long until a BSS allows short */
	if (err == 0)
		bwn_b43_set_slot(&b->dev, false);
	return err;
}

int bwn_b43_key_set(struct bwn_b43 *b, int slot, const uint8_t *key,
    const uint8_t *mac)
{
	return bwn_ac_key_set(&b->dev, slot, key, mac);
}

void bwn_b43_key_clear(struct bwn_b43 *b, int slot)
{
	(void)bwn_ac_key_set(&b->dev, slot, NULL, NULL);
}

void bwn_b43_shortslot(struct bwn_b43 *b, bool shortslot)
{
	bwn_b43_set_slot(&b->dev, shortslot);
}

void bwn_b43_btcoex_set(struct b43_wldev *, bool);

void bwn_b43_btcoex(struct bwn_b43 *b, bool on)
{
	bwn_spin_enter(b->lock);
	bwn_b43_btcoex_set(&b->dev, on);
	bwn_spin_exit(b->lock);
}

/*
 * wl's macstat block (M_UCODE_MACSTAT, SHM 0xe0): frames that went on the
 * air against what the air was like. A crsglitch is energy taken for a
 * preamble that was none.
 */
void bwn_b43_radio_diag(struct bwn_b43 *b, char *buf, size_t len)
{
	static const struct { const char *name; u16 off; } c[] = {
		{ "txall", 0x00 }, { "rts", 0x02 }, { "cts", 0x04 },
		{ "txack", 0x06 }, { "txphyerr", 0x1e }, { "badfcs", 0x26 },
		{ "badplcp", 0x28 }, { "crsglitch", 0x2a }, { "rxstart", 0x2c },
	};
	struct b43_wldev *dev = &b->dev;
	size_t i, n = 0;

	buf[0] = '\0';
	bwn_spin_enter(b->lock);
	if (b43_status(dev) >= B43_STAT_STARTED) {
		for (i = 0; i < ARRAY_SIZE(c) && n < len; i++)
			n += snprintf(buf + n, len - n, "%s %u ", c[i].name,
			    b43_shm_read16(dev, B43_SHM_SHARED, 0xe0 + c[i].off));
		if (n < len)
			snprintf(buf + n, len - n, "ifs 0x%x hf 0x%llx "
			    "bt ctl 0x%x stat 0x%x txctl 0x%x",
			    b43_read16(dev, 0x688),
			    (unsigned long long)b43_hf_read(dev),
			    b43_read16(dev, B43_MMIO_BTCOEX_CTL),
			    b43_read16(dev, B43_MMIO_BTCOEX_STAT),
			    b43_read16(dev, B43_MMIO_BTCOEX_TXCTL));
	}
	bwn_spin_exit(b->lock);
}

void bwn_b43_txop(struct bwn_b43 *b, int txop_us)
{
	/* every frame goes out of FIFO 1 (AC_BE, BWN_TX_ENGINE in bwn_tx.c) */
	bwn_b43_set_burst(&b->dev, 1, txop_us);
}
