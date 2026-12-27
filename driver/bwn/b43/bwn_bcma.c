// SPDX-License-Identifier: GPL-2.0
/*
 * bcma(4) subset for the bwn(4) b43 port: register access through the PCIe
 * BAR0 windows, core enable/disable, chipcommon GPIO and PMU spur avoidance.
 * From Linux drivers/bcma/{host_pci,core,driver_chipcommon,
 * driver_chipcommon_pmu}.c (v6.6.151), plus lib/math/cordic.c (Dual BSD/GPL)
 * and lib/math/int_sqrt.c.
 *
 * Copyright 2011, Broadcom Corporation
 * Copyright 2011, Rafał Miłecki <zajec5@gmail.com>
 */

#include "bwn_linux.h"
#include <linux/bcma/bcma.h>

/*
 * BAR0 shows one core at a time: window 1 (config 0x80) maps the core's
 * registers at BAR0+0, window 2 (config 0xAC on a Gen1 PCIe host, 0x70 on
 * Gen2) its agent registers at BAR0+0x1000. Config writes are slow, so
 * remember what is mapped; anything else that moves the window must clear
 * mapped_core.
 */
static void
bwn_bcma_switch_core(struct bcma_device *core)
{
	struct bcma_bus *bus = core->bus;

	if (bus->mapped_core == core)
		return;
	bus->host->conf_write(bus->host->cookie, BCMA_PCI_BAR0_WIN, core->addr);
	bus->host->conf_write(bus->host->cookie, bus->win2, core->wrap);
	bus->mapped_core = core;
}

/*
 * host_pci.c bcma_host_pci_irq_ctl(): route core `c`'s interrupt through
 * the PCI host core, bit 8 + core index of config 0x94 (BCMA_PCI_IRQMASK).
 * Gen1 PCIe hosts only, as wl's si_pci_setup(); Gen2 (the 4360) routes
 * inside the PCIe core. A chip reset clears the register: the firmware
 * leaves it set at boot, so without this the BCM43224 came back from a
 * chip reset or S3 with every interrupt lost, served only by the 250 ms
 * lost-interrupt watchdog.
 */
void
bcma_host_pci_irq_ctl(struct bcma_bus *bus, struct bcma_device *c, bool e)
{
	uint32_t v, bit = (uint32_t)1 << (c->core_index + 8);

	if (bus->win2 != BCMA_PCI_BAR0_WIN2 || bus->host->conf_read == NULL)
		return;
	v = bus->host->conf_read(bus->host->cookie, BCMA_PCI_IRQMASK);
	if (((v & bit) != 0) != e) {
		bcma_info(bus, "IRQ routing 0x%08x: core %u %s\n", v,
		    c->core_index, e ? "on" : "off");
		bus->host->conf_write(bus->host->cookie, BCMA_PCI_IRQMASK,
		    e ? v | bit : v & ~bit);
	}
}

#define H(c)	((c)->bus->host)

/*
 * Every accessor holds the bus lock across the window check/switch and the
 * access itself (the lock is NULL only before bwn_b43_attach() sets it up).
 */

u16
bcma_read16(struct bcma_device *core, u16 offset)
{
	struct bwn_spin *lk = core->bus->lock;
	u16 v;

	if (lk != NULL)
		bwn_spin_enter(lk);

	bwn_bcma_switch_core(core);
	v = bus_space_read_2(H(core)->memt, H(core)->memh, offset);
	if (lk != NULL)
		bwn_spin_exit(lk);
	return v;
}

u32
bcma_read32(struct bcma_device *core, u16 offset)
{
	struct bwn_spin *lk = core->bus->lock;
	u32 v;

	if (lk != NULL)
		bwn_spin_enter(lk);

	bwn_bcma_switch_core(core);
	v = bus_space_read_4(H(core)->memt, H(core)->memh, offset);
	if (lk != NULL)
		bwn_spin_exit(lk);
	return v;
}

void
bcma_write16(struct bcma_device *core, u16 offset, u16 value)
{
	struct bwn_spin *lk = core->bus->lock;

	if (lk != NULL)
		bwn_spin_enter(lk);

	bwn_bcma_switch_core(core);
	bus_space_write_2(H(core)->memt, H(core)->memh, offset, value);
	if (lk != NULL)
		bwn_spin_exit(lk);
}

void
bcma_write32(struct bcma_device *core, u16 offset, u32 value)
{
	struct bwn_spin *lk = core->bus->lock;

	if (lk != NULL)
		bwn_spin_enter(lk);

	bwn_bcma_switch_core(core);
	bus_space_write_4(H(core)->memt, H(core)->memh, offset, value);
	if (lk != NULL)
		bwn_spin_exit(lk);
}

u32
bcma_aread32(struct bcma_device *core, u16 offset)
{
	struct bwn_spin *lk = core->bus->lock;
	u32 v;

	if (lk != NULL)
		bwn_spin_enter(lk);

	bwn_bcma_switch_core(core);
	v = bus_space_read_4(H(core)->memt, H(core)->memh,
	    BCMA_CORE_SIZE + offset);
	if (lk != NULL)
		bwn_spin_exit(lk);
	return v;
}

void
bcma_awrite32(struct bcma_device *core, u16 offset, u32 value)
{
	struct bwn_spin *lk = core->bus->lock;

	if (lk != NULL)
		bwn_spin_enter(lk);

	bwn_bcma_switch_core(core);
	bus_space_write_4(H(core)->memt, H(core)->memh,
	    BCMA_CORE_SIZE + offset, value);
	if (lk != NULL)
		bwn_spin_exit(lk);
}

void
bcma_block_read(struct bcma_device *core, void *buffer, size_t count,
    u16 offset, u8 reg_width)
{
	u8 *buf = buffer;
	struct bwn_spin *lk = core->bus->lock;

	if (lk != NULL)
		bwn_spin_enter(lk);

	bwn_bcma_switch_core(core);
	switch (reg_width) {
	case sizeof(u8):
		for (; count; count--, buf++)
			*buf = bus_space_read_1(H(core)->memt, H(core)->memh,
			    offset);
		break;
	case sizeof(u16):
		for (; count >= 2; count -= 2, buf += 2)
			*(u16 *)buf = bus_space_read_2(H(core)->memt,
			    H(core)->memh, offset);
		break;
	case sizeof(u32):
		for (; count >= 4; count -= 4, buf += 4)
			*(u32 *)buf = bus_space_read_4(H(core)->memt,
			    H(core)->memh, offset);
		break;
	default:
		WARN_ON(1);
	}
	if (lk != NULL)
		bwn_spin_exit(lk);
}

void
bcma_block_write(struct bcma_device *core, const void *buffer, size_t count,
    u16 offset, u8 reg_width)
{
	const u8 *buf = buffer;
	struct bwn_spin *lk = core->bus->lock;

	if (lk != NULL)
		bwn_spin_enter(lk);

	bwn_bcma_switch_core(core);
	switch (reg_width) {
	case sizeof(u8):
		for (; count; count--, buf++)
			bus_space_write_1(H(core)->memt, H(core)->memh, offset,
			    *buf);
		break;
	case sizeof(u16):
		for (; count >= 2; count -= 2, buf += 2)
			bus_space_write_2(H(core)->memt, H(core)->memh, offset,
			    *(const u16 *)buf);
		break;
	case sizeof(u32):
		for (; count >= 4; count -= 4, buf += 4)
			bus_space_write_4(H(core)->memt, H(core)->memh, offset,
			    *(const u32 *)buf);
		break;
	default:
		WARN_ON(1);
	}
	if (lk != NULL)
		bwn_spin_exit(lk);
}

/* drivers/bcma/core.c */
static bool
bcma_core_wait_value(struct bcma_device *core, u16 reg, u32 mask, u32 value,
    int timeout)
{
	int i;

	/* upstream waits `timeout` jiffies; poll in 10 us steps instead */
	for (i = 0; i < timeout * 100; i++) {
		if ((bcma_aread32(core, reg) & mask) == value)
			return true;
		udelay(10);
	}
	bcma_warn(core->bus, "Timeout waiting for register 0x%04X!\n", reg);
	return false;
}

bool
bcma_core_is_enabled(struct bcma_device *core)
{
	if ((bcma_aread32(core, BCMA_IOCTL) & (BCMA_IOCTL_CLK | BCMA_IOCTL_FGC))
	    != BCMA_IOCTL_CLK)
		return false;
	if (bcma_aread32(core, BCMA_RESET_CTL) & BCMA_RESET_CTL_RESET)
		return false;
	return true;
}

void
bcma_core_disable(struct bcma_device *core, u32 flags)
{
	if (bcma_aread32(core, BCMA_RESET_CTL) & BCMA_RESET_CTL_RESET)
		return;

	bcma_core_wait_value(core, BCMA_RESET_ST, ~0, 0, 300);

	bcma_awrite32(core, BCMA_RESET_CTL, BCMA_RESET_CTL_RESET);
	bcma_aread32(core, BCMA_RESET_CTL);
	udelay(1);

	bcma_awrite32(core, BCMA_IOCTL, flags);
	bcma_aread32(core, BCMA_IOCTL);
	udelay(10);
}

int
bcma_core_enable(struct bcma_device *core, u32 flags)
{
	bcma_core_disable(core, flags);

	bcma_awrite32(core, BCMA_IOCTL, (BCMA_IOCTL_CLK | BCMA_IOCTL_FGC | flags));
	bcma_aread32(core, BCMA_IOCTL);

	bcma_awrite32(core, BCMA_RESET_CTL, 0);
	bcma_aread32(core, BCMA_RESET_CTL);
	udelay(1);

	bcma_awrite32(core, BCMA_IOCTL, (BCMA_IOCTL_CLK | flags));
	bcma_aread32(core, BCMA_IOCTL);
	udelay(1);

	return 0;
}

void
bcma_core_set_clockmode(struct bcma_device *core, enum bcma_clkmode clkmode)
{
	u16 i;

	switch (clkmode) {
	case BCMA_CLKMODE_FAST:
		bcma_set32(core, BCMA_CLKCTLST, BCMA_CLKCTLST_FORCEHT);
		usleep_range(64, 300);
		for (i = 0; i < 1500; i++) {
			if (bcma_read32(core, BCMA_CLKCTLST) &
			    BCMA_CLKCTLST_HAVEHT) {
				i = 0;
				break;
			}
			udelay(10);
		}
		if (i)
			bcma_err(core->bus, "HT force timeout\n");
		break;
	case BCMA_CLKMODE_DYNAMIC:
		bcma_set32(core, BCMA_CLKCTLST, ~BCMA_CLKCTLST_FORCEHT);
		break;
	}
}

void
bcma_core_pll_ctl(struct bcma_device *core, u32 req, u32 status, bool on)
{
	u16 i;

	if (on) {
		bcma_set32(core, BCMA_CLKCTLST, req);
		for (i = 0; i < 10000; i++) {
			if ((bcma_read32(core, BCMA_CLKCTLST) & status) ==
			    status) {
				i = 0;
				break;
			}
			udelay(10);
		}
		if (i)
			bcma_err(core->bus, "PLL enable timeout\n");
	} else {
		bcma_mask32(core, BCMA_CLKCTLST, ~req);
		bcma_read32(core, BCMA_CLKCTLST);
	}
}

u32
bcma_core_dma_translation(struct bcma_device *core)
{
	if (bcma_aread32(core, BCMA_IOST) & BCMA_IOST_DMA64)
		return BCMA_DMA_TRANSLATION_DMA64_CMT;
	return BCMA_DMA_TRANSLATION_DMA32_CMT;
}

/* drivers/bcma/driver_chipcommon.c */
u32
bcma_chipco_gpio_control(struct bcma_drv_cc *cc, u32 mask, u32 value)
{
	int s;

	s = splnet();
	value &= mask;
	value |= bcma_cc_read32(cc, BCMA_CC_GPIOCTL) & ~mask;
	bcma_cc_write32(cc, BCMA_CC_GPIOCTL, value);
	splx(s);
	return value;
}

/* drivers/bcma/driver_chipcommon_pmu.c, BCM43224/43225/43421 case only */
static void
bcma_pmu_spuravoid_pll_write(struct bcma_drv_cc *cc, u32 offset, u32 value)
{
	bcma_pmu_write32(cc, BCMA_CC_PMU_PLLCTL_ADDR, offset);
	bcma_pmu_write32(cc, BCMA_CC_PMU_PLLCTL_DATA, value);
}

void
bcma_pmu_spuravoid_pllupdate(struct bcma_drv_cc *cc, int spuravoid)
{
	struct bcma_bus *bus = cc->core->bus;
	u32 tmp = 0;

	switch (bus->chipinfo.id) {
	case BCMA_CHIP_ID_BCM43224:
	case BCMA_CHIP_ID_BCM43225:
	case BCMA_CHIP_ID_BCM43421:
		if (spuravoid == 1) {
			bcma_pmu_spuravoid_pll_write(cc, BCMA_CC_PMU_PLL_CTL0,
						     0x11500010);
			bcma_pmu_spuravoid_pll_write(cc, BCMA_CC_PMU_PLL_CTL1,
						     0x000C0C06);
			bcma_pmu_spuravoid_pll_write(cc, BCMA_CC_PMU_PLL_CTL2,
						     0x0F600a08);
			bcma_pmu_spuravoid_pll_write(cc, BCMA_CC_PMU_PLL_CTL3,
						     0x00000000);
			bcma_pmu_spuravoid_pll_write(cc, BCMA_CC_PMU_PLL_CTL4,
						     0x2001E920);
			bcma_pmu_spuravoid_pll_write(cc, BCMA_CC_PMU_PLL_CTL5,
						     0x88888815);
		} else {
			bcma_pmu_spuravoid_pll_write(cc, BCMA_CC_PMU_PLL_CTL0,
						     0x11100010);
			bcma_pmu_spuravoid_pll_write(cc, BCMA_CC_PMU_PLL_CTL1,
						     0x000c0c06);
			bcma_pmu_spuravoid_pll_write(cc, BCMA_CC_PMU_PLL_CTL2,
						     0x03000a08);
			bcma_pmu_spuravoid_pll_write(cc, BCMA_CC_PMU_PLL_CTL3,
						     0x00000000);
			bcma_pmu_spuravoid_pll_write(cc, BCMA_CC_PMU_PLL_CTL4,
						     0x200005c0);
			bcma_pmu_spuravoid_pll_write(cc, BCMA_CC_PMU_PLL_CTL5,
						     0x88888815);
		}
		tmp = BCMA_CC_PMU_CTL_PLL_UPD;
		break;
	default:
		bcma_err(bus, "Unknown spuravoidance settings for chip 0x%04X, "
		    "not changing PLL\n", bus->chipinfo.id);
		break;
	}

	tmp |= bcma_pmu_read32(cc, BCMA_CC_PMU_CTL);
	bcma_pmu_write32(cc, BCMA_CC_PMU_CTL, tmp);
}

/* lib/math/cordic.c */
static const s32 arctan_table[] = {
	2949120, 1740967, 919879, 466945, 234379, 117304, 58666, 29335,
	14668, 7334, 3667, 1833, 917, 458, 229, 115, 57, 29
};

struct cordic_iq
cordic_calc_iq(s32 theta)
{
	struct cordic_iq coord;
	s32 angle, valtmp;
	unsigned iter;
	int signx = 1;
	int signtheta;

	coord.i = CORDIC_ANGLE_GEN;
	coord.q = 0;
	angle = 0;

	theta = CORDIC_FIXED(theta);
	signtheta = (theta < 0) ? -1 : 1;
	theta = ((theta + CORDIC_FIXED(180) * signtheta) % CORDIC_FIXED(360)) -
		CORDIC_FIXED(180) * signtheta;

	if (CORDIC_FLOAT(theta) > 90) {
		theta -= CORDIC_FIXED(180);
		signx = -1;
	} else if (CORDIC_FLOAT(theta) < -90) {
		theta += CORDIC_FIXED(180);
		signx = -1;
	}

	for (iter = 0; iter < CORDIC_NUM_ITER; iter++) {
		if (theta > angle) {
			valtmp = coord.i - (coord.q >> iter);
			coord.q += (coord.i >> iter);
			angle += arctan_table[iter];
		} else {
			valtmp = coord.i + (coord.q >> iter);
			coord.q -= (coord.i >> iter);
			angle -= arctan_table[iter];
		}
		coord.i = valtmp;
	}

	coord.i *= signx;
	coord.q *= signx;
	return coord;
}

/* lib/math/int_sqrt.c */
unsigned long
int_sqrt(unsigned long x)
{
	unsigned long b, m, y = 0;

	if (x <= 1)
		return x;

	m = 1UL << ((fls64(x) - 1) & ~1UL);
	while (m != 0) {
		b = y + m;
		y >>= 1;

		if (x >= b) {
			x -= b;
			y += m;
		}
		m >>= 2;
	}

	return y;
}
