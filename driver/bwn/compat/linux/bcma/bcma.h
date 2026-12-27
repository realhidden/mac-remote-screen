/* SPDX-License-Identifier: GPL-2.0 */
/*
 * The bcma(4)-shaped subset b43 uses, for one PCIe-hosted AI backplane.
 * Structures keep upstream field names so b43 code compiles unchanged;
 * implementations are in b43/bwn_bcma.c.
 */
#ifndef BWN_COMPAT_BCMA_H
#define BWN_COMPAT_BCMA_H

#include "bwn_linux.h"
#include "bwn_os.h"
#include <linux/bcma/bcma_regs.h>
#include <linux/bcma/bcma_ids.h>
#include <linux/bcma/bcma_chipcommon_regs.h>
#include <linux/ssb/ssb.h>

struct bcma_bus;

#define BCMA_DMA_TRANSLATION_MASK	0xC0000000
#define  BCMA_DMA_TRANSLATION_NONE	0x00000000
#define  BCMA_DMA_TRANSLATION_DMA32_CMT	0x40000000
#define  BCMA_DMA_TRANSLATION_DMA64_CMT	0x80000000

struct bcma_device_id {
	u16	manuf;
	u16	id;
	u8	rev;
	u8	class;
};

struct bcma_device {
	struct bcma_bus		*bus;
	struct bcma_device_id	id;
	u32			addr;	/* core registers (BAR0 window) */
	u32			wrap;	/* agent registers (BAR0 window 2) */
	u8			core_index;
};

enum bcma_hosttype {
	BCMA_HOSTTYPE_PCI,
	BCMA_HOSTTYPE_SOC,
	BCMA_HOSTTYPE_SDIO,
};

enum bcma_clkmode {
	BCMA_CLKMODE_FAST,
	BCMA_CLKMODE_DYNAMIC,
};

struct bcma_chipinfo {
	u16	id;
	u8	rev;
	u8	pkg;
};

struct bcma_boardinfo {
	u16	vendor;
	u16	type;
};

struct bcma_chipcommon_pmu {
	struct bcma_device	*core;
	u8			rev;
	u32			crystalfreq;
};

struct bcma_drv_cc {
	struct bcma_device		*core;
	u32				status;
	u32				capabilities;
	u32				capabilities_ext;
	struct bcma_chipcommon_pmu	pmu;
	spinlock_t			gpio_lock;
};

/* The NetBSD side of the host bridge: filled by the driver. */
struct bwn_bcma_host {
	bus_space_tag_t		memt;
	bus_space_handle_t	memh;
	void			*cookie;	/* the bwn softc */
	void (*conf_write)(void *cookie, int reg, uint32_t val);
	uint32_t (*conf_read)(void *cookie, int reg);
};

/* The PCI identity b43 reads through bus->host_pci. */
struct bwn_pci_ids {
	u16	vendor;
	u16	device;
	u16	subsystem_vendor;
	u16	subsystem_device;
};

struct bcma_bus {
	enum bcma_hosttype	hosttype;
	struct bwn_pci_ids	*host_pci;
	struct bwn_bcma_host	*host;
	struct bcma_device	*mapped_core;
	/* config offset of the agent window: 0xAC on a gen1 PCIe host core,
	 * 0x70 on gen2 (the 4360's 0x83c) */
	int			win2;
	/* the BAR0 window and every access through it: the interrupt is
	 * MPSAFE and may run on another CPU (bwn_os.h) */
	struct bwn_spin		*lock;
	struct bcma_chipinfo	chipinfo;
	struct bcma_boardinfo	boardinfo;
	struct bcma_drv_cc	drv_cc;
	struct ssb_sprom	sprom;
};

u16 bcma_read16(struct bcma_device *, u16);
u32 bcma_read32(struct bcma_device *, u16);
void bcma_write16(struct bcma_device *, u16, u16);
void bcma_write32(struct bcma_device *, u16, u32);
u32 bcma_aread32(struct bcma_device *, u16);
void bcma_awrite32(struct bcma_device *, u16, u32);
void bcma_block_read(struct bcma_device *, void *, size_t, u16, u8);
void bcma_block_write(struct bcma_device *, const void *, size_t, u16, u8);

static inline void bcma_mask32(struct bcma_device *c, u16 o, u32 m)
{ bcma_write32(c, o, bcma_read32(c, o) & m); }
static inline void bcma_set32(struct bcma_device *c, u16 o, u32 s)
{ bcma_write32(c, o, bcma_read32(c, o) | s); }
static inline void bcma_maskset32(struct bcma_device *c, u16 o, u32 m, u32 s)
{ bcma_write32(c, o, (bcma_read32(c, o) & m) | s); }
static inline void bcma_mask16(struct bcma_device *c, u16 o, u16 m)
{ bcma_write16(c, o, bcma_read16(c, o) & m); }
static inline void bcma_set16(struct bcma_device *c, u16 o, u16 s)
{ bcma_write16(c, o, bcma_read16(c, o) | s); }
static inline void bcma_maskset16(struct bcma_device *c, u16 o, u16 m, u16 s)
{ bcma_write16(c, o, (bcma_read16(c, o) & m) | s); }

bool bcma_core_is_enabled(struct bcma_device *);
void bcma_core_disable(struct bcma_device *, u32);
int bcma_core_enable(struct bcma_device *, u32);
void bcma_core_set_clockmode(struct bcma_device *, enum bcma_clkmode);
void bcma_core_pll_ctl(struct bcma_device *, u32, u32, bool);
u32 bcma_core_dma_translation(struct bcma_device *);

#define bcma_cc_read32(cc, offset) \
	bcma_read32((cc)->core, offset)
#define bcma_cc_write32(cc, offset, val) \
	bcma_write32((cc)->core, offset, val)
#define bcma_cc_mask32(cc, offset, mask) \
	bcma_cc_write32(cc, offset, bcma_cc_read32(cc, offset) & (mask))
#define bcma_cc_set32(cc, offset, set) \
	bcma_cc_write32(cc, offset, bcma_cc_read32(cc, offset) | (set))
#define bcma_cc_maskset32(cc, offset, mask, set) \
	bcma_cc_write32(cc, offset, (bcma_cc_read32(cc, offset) & (mask)) | (set))
#define bcma_pmu_read32(cc, offset) \
	bcma_read32((cc)->pmu.core, offset)
#define bcma_pmu_write32(cc, offset, val) \
	bcma_write32((cc)->pmu.core, offset, val)

u32 bcma_chipco_gpio_control(struct bcma_drv_cc *, u32, u32);
void bcma_pmu_spuravoid_pllupdate(struct bcma_drv_cc *, int);

void bcma_host_pci_irq_ctl(struct bcma_bus *, struct bcma_device *, bool);
/* PCI host power-up: done once by the NetBSD attach. */
static inline int bcma_host_pci_up(struct bcma_bus *b) { return 0; }
static inline int bcma_host_pci_down(struct bcma_bus *b) { return 0; }

#define bcma_err(bus, ...)	printf("bwn: bcma: " __VA_ARGS__)
#define bcma_warn(bus, ...)	printf("bwn: bcma: " __VA_ARGS__)
#define bcma_info(bus, ...)	printf("bwn: bcma: " __VA_ARGS__)
#define bcma_debug(bus, ...)	do { } while (0)

#endif /* BWN_COMPAT_BCMA_H */
