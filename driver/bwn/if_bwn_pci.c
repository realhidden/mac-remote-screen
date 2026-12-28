/*	$NetBSD$	*/

/*
 * if_bwn_pci.c -- PCI attachment for Broadcom BCM43xx wireless chips
 * (the N-PHY BCM43224 / BCM43225, the HT-PHY BCM4331 and the AC-PHY
 * BCM4360). The b43 port under bwn/b43 drives the
 * MAC and PHY. This file attaches to pci(4): backplane scan, the hardware
 * check, chip power-up, SPROM, firmware, interrupts, suspend/resume and the
 * TX stall reset. The net80211 side is in bwn_net80211.c, block ack in
 * bwn_ampdu.c, HT/VHT in bwn_ht.c, CCMP in bwn_crypto.c, rate control in
 * bwn_rate.c and the BWN_DEBUG sysctls in bwn_debug.c.
 */

#include <machine/cpu_counter.h>
#include <sys/cdefs.h>
__KERNEL_RCSID(0, "$NetBSD$");

#ifdef _KERNEL_OPT
#include "opt_bwn.h"
#endif

#include <sys/param.h>
#include <sys/device.h>
#include <sys/module.h>
#include <sys/bus.h>
#include <dev/firmload.h>
#include <sys/endian.h>
#include <sys/systm.h>
#include <sys/sysctl.h>
#include <sys/mbuf.h>
#include <sys/kthread.h>
#include <net/bpf.h>
#include <machine/cpufunc.h>
#include <sys/atomic.h>
#include <sys/kmem.h>

#include <dev/pci/pcireg.h>
#include <dev/pci/pcidevs.h>
#include <dev/pci/pcivar.h>

/*
 * net/if_media.h must come before net80211 (the if_iwi.c order): the
 * ieee80211_media_init() prototype uses its ifm_*_cb_t types.
 */
#include <net/if.h>
#include <net/if_ether.h>
#include <net/if_media.h>
#include <net/if_types.h>

#include <net80211/ieee80211.h>
#include <net80211/ieee80211_radiotap.h>
#include <net80211/ieee80211_var.h>

#include "bwnvar.h"
#include <dev/pci/bwn/b43/bwn_b43.h>
#include "bwn_priv.h"


/*
 * Broadcom PCIe wireless cores expose their backplane through a movable
 * window: PCI config offset 0x80 holds the backplane address that BAR0
 * currently maps (SSB_BAR0_WIN / BCMA_PCI_BAR0_WIN).  Each mapped core
 * page carries Sonics-style identification at offsets 0xFF8 (IDLOW)
 * and 0xFFC (IDHIGH).
 */

#define SSB_IDLOW		0x0FF8
#define SSB_IDHIGH		0x0FFC
#define  SSB_IDHIGH_CC		 0x00008FF0
#define  SSB_IDHIGH_CC_SHIFT	 4
#define  SSB_IDHIGH_RCLO	 0x0000000F
#define  SSB_IDHIGH_RCHI	 0x00007000
#define  SSB_IDHIGH_RCHI_SHIFT	 8
#define  SSB_IDHIGH_VC		 0xFFFF0000
#define  SSB_IDHIGH_VC_SHIFT	16

static const struct device_compatible_entry compat_data[] = {
	{ .id = PCI_ID_CODE(PCI_VENDOR_BROADCOM,
	    PCI_PRODUCT_BROADCOM_BCM43224), },
	{ .id = PCI_ID_CODE(PCI_VENDOR_BROADCOM,
	    PCI_PRODUCT_BROADCOM_BCM43225), },
	{ .id = PCI_ID_CODE(PCI_VENDOR_BROADCOM, 0x4331), },	/* BCM4331 */
	{ .id = PCI_ID_CODE(PCI_VENDOR_BROADCOM, 0x43a0), },	/* BCM4360 */
	PCI_COMPAT_EOL
};

static int	bwn_4360_powerup(struct bwn_pci_softc *);
static uint32_t bwn_cc_read32(struct bwn_pci_softc *, bus_size_t);
static void	bwn_cc_write32(struct bwn_pci_softc *, bus_size_t, uint32_t);
static int	bwn_pci_match(device_t, cfdata_t, void *);
static void	bwn_pci_attach(device_t, device_t, void *);
static void	bwn_pci_attach_fw(device_t);
static bool	bwn_pci_suspend(device_t, const pmf_qual_t *);
static bool	bwn_pci_resume(device_t, const pmf_qual_t *);
static int	bwn_sprom_read1(struct bwn_pci_softc *);
static void	bwn_intr_watchdog(void *);
static void	bwn_chip_reset(struct bwn_pci_softc *);
static int	bwn_bus_reset(struct bwn_pci_softc *);
static const struct bwn_core *bwn_find_core(struct bwn_pci_softc *, uint16_t);
static void	bwn_msi_save(struct bwn_pci_softc *);
static void	bwn_msi_restore(struct bwn_pci_softc *);

CFATTACH_DECL_NEW(bwn_pci, sizeof(struct bwn_pci_softc),
    bwn_pci_match, bwn_pci_attach, NULL, NULL);

static int
bwn_pci_match(device_t parent, cfdata_t match, void *aux)
{
	struct pci_attach_args *pa = aux;

	return pci_compatible_match(pa, compat_data);
}

static void
bwn_dump_bar(struct bwn_pci_softc *sc)
{
	bus_size_t off;

	BWN_DPRINTF(sc->sc_dev, "BAR0 dump:\n");
	for (off = 0; off < MIN(sc->sc_memsz, 64); off += 4) {
		uint32_t v = bus_space_read_4(sc->sc_memt, sc->sc_memh, off);
		BWN_DPRINTF(sc->sc_dev,
		    "  BAR0[0x%02zx] = 0x%08x\n", (size_t)off, v);
	}
}

/*
 * Point the BAR0 window at `addr` and read a word through it.
 * Returns true and stores the value on success.
 */
static bool
bwn_window_read32(struct bwn_pci_softc *sc, uint32_t addr, bus_size_t off,
    uint32_t *out)
{
	pci_conf_write(sc->sc_pc, sc->sc_tag, BWN_PCI_BAR0_WIN, addr);
	if (off >= sc->sc_memsz)
		return false;
	*out = bus_space_read_4(sc->sc_memt, sc->sc_memh, off);
	return true;
}

/*
 * BCMA enumeration ROM walk, mirroring Linux drivers/bcma/scan.c.
 * The EROM base pointer lives in chipcommon register 0xFC; entries are
 * then read sequentially through the window and describe every core on
 * the backplane (component-info, master-port and address descriptors).
 */
#define BCMA_ADDR_BASE		0x18000000
#define BCMA_CC_EROM		0x00FC

#define SCAN_ER_VALID		0x00000001
#define SCAN_ER_TAG		0x0000000E
#define  SCAN_ER_TAG_CI		0x00000000
#define  SCAN_ER_TAG_MP		0x00000002
#define  SCAN_ER_TAG_ADDR	0x00000004
#define  SCAN_ER_TAG_END	0x0000000E
#define SCAN_ER_BAD		0xFFFFFFFF
#define SCAN_ER_TAGX		0x00000006

#define SCAN_CIA_CLASS		0x000000F0
#define SCAN_CIA_CLASS_SHIFT	4
#define SCAN_CIA_ID		0x000FFF00
#define SCAN_CIA_ID_SHIFT	8
#define SCAN_CIA_MANUF		0xFFF00000
#define SCAN_CIA_MANUF_SHIFT	20
#define SCAN_CIB_NMP		0x000001F0
#define SCAN_CIB_NMP_SHIFT	4
#define SCAN_CIB_NSP		0x00003E00
#define SCAN_CIB_NSP_SHIFT	9
#define SCAN_CIB_NMW		0x0007C000
#define SCAN_CIB_NMW_SHIFT	14
#define SCAN_CIB_NSW		0x00F80000
#define SCAN_CIB_NSW_SHIFT	19
#define SCAN_CIB_REV		0xFF000000
#define SCAN_CIB_REV_SHIFT	24

#define SCAN_ADDR_TYPE		0x000000C0
#define  SCAN_ADDR_TYPE_SLAVE	0x00000000
#define  SCAN_ADDR_TYPE_BRIDGE	0x00000040
#define  SCAN_ADDR_TYPE_SWRAP	0x00000080
#define  SCAN_ADDR_TYPE_MWRAP	0x000000C0
#define SCAN_ADDR_PORT		0x00000F00
#define SCAN_ADDR_PORT_SHIFT	8

static uint32_t
bwn_erom_next(struct bwn_pci_softc *sc, bus_size_t *eromoff)
{
	uint32_t ent;

	if (*eromoff + 4 > sc->sc_memsz)
		return SCAN_ER_BAD;
	ent = bus_space_read_4(sc->sc_memt, sc->sc_memh, *eromoff);
	*eromoff += 4;
	return ent;
}

static void
bwn_scan_erom(struct bwn_pci_softc *sc)
{
	uint32_t chipid = 0, erombase = 0, ent;
	uint32_t cia = 0, cib = 0;
	uint32_t core_id = 0, core_manuf = 0;
	bus_size_t eromoff;
	unsigned ncores = 0;
	bool have_ci = false, pending_d11 = false;

	if (!bwn_window_read32(sc, BCMA_ADDR_BASE, 0x0000, &chipid)) {
		aprint_error_dev(sc->sc_dev, "cannot map chipcommon\n");
		return;
	}
	BWN_DPRINTF(sc->sc_dev, "chipcommon chipid=0x%08x\n", chipid);
	sc->sc_chipid = chipid;

	if (!bwn_window_read32(sc, BCMA_ADDR_BASE, BCMA_CC_EROM, &erombase)) {
		aprint_error_dev(sc->sc_dev, "cannot read EROM base\n");
		return;
	}
	BWN_DPRINTF(sc->sc_dev, "EROM base = 0x%08x\n", erombase);

	if (!bwn_window_read32(sc, erombase, 0, &ent)) {
		aprint_error_dev(sc->sc_dev, "cannot map EROM at 0x%08x\n",
		    erombase);
		return;
	}
	eromoff = 0;

	while (eromoff < 0x1000) {
		ent = bwn_erom_next(sc, &eromoff);

		if (ent == SCAN_ER_BAD)
			break;
		if (!(ent & SCAN_ER_VALID))
			continue;

		switch (ent & SCAN_ER_TAG) {
		case SCAN_ER_TAG_CI:
			if (!have_ci) {
				cia = ent;
				have_ci = true;
			} else {
				cib = ent;
				core_manuf = (cia & SCAN_CIA_MANUF) >> SCAN_CIA_MANUF_SHIFT;
				core_id = (cia & SCAN_CIA_ID) >> SCAN_CIA_ID_SHIFT;
				BWN_DPRINTF(sc->sc_dev,
				    "core %u: manuf=0x%03x id=0x%03x "
				    "rev=0x%02x class=0x%x (nmp=%u nsp=%u "
				    "nmw=%u nsw=%u)\n",
				    ncores, core_manuf, core_id,
				    (cib & SCAN_CIB_REV) >> SCAN_CIB_REV_SHIFT,
				    (cia & SCAN_CIA_CLASS) >> SCAN_CIA_CLASS_SHIFT,
				    (cib & SCAN_CIB_NMP) >> SCAN_CIB_NMP_SHIFT,
				    (cib & SCAN_CIB_NSP) >> SCAN_CIB_NSP_SHIFT,
				    (cib & SCAN_CIB_NMW) >> SCAN_CIB_NMW_SHIFT,
				    (cib & SCAN_CIB_NSW) >> SCAN_CIB_NSW_SHIFT);
				/* 0x4BF = Broadcom; 0x812 = 802.11 MAC */
				pending_d11 = (core_manuf == 0x4bf &&
				    core_id == 0x812);
				if (ncores < __arraycount(sc->sc_cores)) {
					struct bwn_core *c = &sc->sc_cores[ncores];
					c->id = core_id;
					c->rev = (cib & SCAN_CIB_REV) >>
					    SCAN_CIB_REV_SHIFT;
					c->nmw = (cib & SCAN_CIB_NMW) >>
					    SCAN_CIB_NMW_SHIFT;
					sc->sc_ncores = ncores + 1;
				}
				ncores++;
				have_ci = false;
			}
			break;

		case SCAN_ER_TAG_ADDR: {
			uint32_t type = ent & SCAN_ADDR_TYPE;
			uint32_t port = (ent & SCAN_ADDR_PORT) >>
			    SCAN_ADDR_PORT_SHIFT;
			uint32_t addr = ent & ~0xFFF;

			BWN_DPRINTF(sc->sc_dev,
			    "  addr desc: 0x%08x (type=0x%x port=%u)\n",
			    ent, type, port);
			if (pending_d11 && type == SCAN_ADDR_TYPE_SLAVE &&
			    port == 0 && sc->sc_d11_base == 0) {
				sc->sc_d11_base = addr;
				pending_d11 = false;
			}
			/*
			 * Linux bcma scan.c: registers are the first slave port
			 * 0 range; the agent is the first master wrapper when
			 * the core has master ports, else the first slave one.
			 */
			if (ncores > 0 && ncores <= __arraycount(sc->sc_cores)) {
				struct bwn_core *c = &sc->sc_cores[ncores - 1];
				if (type == SCAN_ADDR_TYPE_SLAVE && port == 0 &&
				    c->addr == 0)
					c->addr = addr;
				else if (type == SCAN_ADDR_TYPE_MWRAP &&
				    c->nmw > 0 && c->wrap == 0)
					c->wrap = addr;
				else if (type == SCAN_ADDR_TYPE_SWRAP &&
				    c->nmw == 0 && c->wrap == 0)
					c->wrap = addr;
			}
			break;
		}

		case SCAN_ER_TAG_END:
			BWN_DPRINTF(sc->sc_dev,
			    "EROM end after %u cores\n", ncores);
			return;

		default:
			break;
		}
	}

	BWN_DPRINTF(sc->sc_dev, "EROM walk stopped after %u cores\n",
	    ncores);
}

/*
 * PHY identification. The d11 core (found via EROM) has a 16-bit
 * version/type/revision register at 0x3E0; general PHY access goes through
 * CONTROL/DATA at 0x3FC/0x3FE (b43 conventions).
 */
#define B43_MMIO_PHY_VER	0x3E0
#define  B43_PHYVER_ANALOG	 0xF000
#define  B43_PHYVER_ANALOG_SHIFT 12
#define  B43_PHYVER_TYPE	 0x0F00
#define  B43_PHYVER_TYPE_SHIFT	 8
#define  B43_PHYVER_VERSION	 0x00FF

#define B43_PHYTYPE_A		 0x00
#define B43_PHYTYPE_B		 0x01
#define B43_PHYTYPE_G		 0x02
#define B43_PHYTYPE_N		 0x04
#define B43_PHYTYPE_LP		 0x05
#define B43_PHYTYPE_SSLPN	 0x06
#define B43_PHYTYPE_HT		 0x07
#define B43_PHYTYPE_LCN		 0x08
#define B43_PHYTYPE_LCNXN	 0x09
#define B43_PHYTYPE_LCN40	 0x0a
#define B43_PHYTYPE_AC		 0x0b

static const char *
bwn_phytype_name(uint32_t type)
{
	switch (type) {
	case B43_PHYTYPE_A:	return "A";
	case B43_PHYTYPE_B:	return "B";
	case B43_PHYTYPE_G:	return "G";
	case B43_PHYTYPE_N:	return "N";
	case B43_PHYTYPE_LP:	return "LP";
	case B43_PHYTYPE_SSLPN:	return "SSLPN";
	case B43_PHYTYPE_HT:	return "HT";
	case B43_PHYTYPE_LCN:	return "LCN";
	case B43_PHYTYPE_LCNXN:	return "LCNXN";
	case B43_PHYTYPE_LCN40:	return "LCN40";
	case B43_PHYTYPE_AC:	return "AC";
	default:		return "UNKNOWN";
	}
}

/*
 * The chips this driver has been brought up on: ChipCommon chip ID, the
 * 802.11 core revisions (bit n = rev n) and the PHY type. A kernel built
 * with bwn runs on machines with other chips; anything not listed attaches
 * inert (identified, never powered up or given firmware).
 */
static const struct bwn_hw {
	uint16_t	chip;
	uint64_t	d11revs;
	uint8_t		phytype;
	const char	*desc;
} bwn_hw_supported[] = {
	{ 43224, __BITS(19, 16) | __BIT(23), B43_PHYTYPE_N, "N-PHY, radio 2056" },
	{ 43225, __BITS(19, 16) | __BIT(23), B43_PHYTYPE_N, "N-PHY, radio 2056" },
	{ 0x4331, __BIT(29), B43_PHYTYPE_HT, "HT-PHY, radio 2059" },
	{ 0x4360, __BIT(42), B43_PHYTYPE_AC, "AC-PHY, radio 2069" },
};

static const struct bwn_hw *
bwn_hw_lookup(struct bwn_pci_softc *sc)
{
	const struct bwn_core *d11 = NULL;
	u_int i;

	for (i = 0; i < sc->sc_ncores; i++)
		if (sc->sc_cores[i].id == 0x812) {
			d11 = &sc->sc_cores[i];
			break;
		}
	if (d11 == NULL || d11->rev >= 64)
		return NULL;
	for (i = 0; i < __arraycount(bwn_hw_supported); i++)
		if (bwn_hw_supported[i].chip == (sc->sc_chipid & 0xffff) &&
		    (bwn_hw_supported[i].d11revs & __BIT(d11->rev)) != 0)
			return &bwn_hw_supported[i];
	return NULL;
}

/*
 * Leave an unsupported or failed device alone. Empty power handlers keep it
 * from vetoing system suspend; no sysctls means nothing can bring it up.
 */
static void
bwn_attach_inert(struct bwn_pci_softc *sc, const char *why)
{
	aprint_normal_dev(sc->sc_dev, "%s; device left inert\n", why);
	if (!pmf_device_register(sc->sc_dev, NULL, NULL))
		aprint_error_dev(sc->sc_dev, "couldn't establish power handler\n");
}

static int
bwn_identify_phy(struct bwn_pci_softc *sc, uint32_t d11_base)
{
	uint16_t phyver = 0;
	uint32_t analog, type, ver;
	bus_size_t off = B43_MMIO_PHY_VER;

	if (d11_base == 0) {
		aprint_error_dev(sc->sc_dev, "no d11 core; cannot identify PHY\n");
		return -1;
	}

	pci_conf_write(sc->sc_pc, sc->sc_tag, BWN_PCI_BAR0_WIN, d11_base);
	if (off + 2 > sc->sc_memsz) {
		aprint_error_dev(sc->sc_dev, "PHY_VER offset out of window\n");
		return -1;
	}
	phyver = bus_space_read_2(sc->sc_memt, sc->sc_memh, off);

	analog = (phyver & B43_PHYVER_ANALOG) >> B43_PHYVER_ANALOG_SHIFT;
	type = (phyver & B43_PHYVER_TYPE) >> B43_PHYVER_TYPE_SHIFT;
	ver = phyver & B43_PHYVER_VERSION;

	BWN_DPRINTF(sc->sc_dev,
	    "PHY @0x%08x: phyver=0x%04x type=0x%x (%s) ver=%u analog=%u\n",
	    d11_base, phyver, type, bwn_phytype_name(type), ver, analog);
	sc->sc_phy_type = type;
	sc->sc_phy_rev = ver;
	return type;
}

/*
 * Some boot firmware leaves the BCM4331's and BCM4360's 802.11 core enabled,
 * DMA engines and all (Linux has an early quirk for it too). Reset it so
 * it stops writing into kernel memory; the b43 bring-up resets it again.
 */
#define BCMA_RESET_CTL		0x0800
#define BCMA_RESET_ST		0x0804
#define BCMA_IOCTL		0x0408
#define  BCMA_IOCTL_CLK		0x0001
#define  BCMA_IOCTL_FGC		0x0002
#define  BCMA_IOCTL_PHY_CLKEN	0x0004
#define  BCMA_IOCTL_DAC		0x0300

/* ChipCommon 0x1e0; the same PMU register is mapped into the PCIe and
 * 802.11 cores' space too - use the ChipCommon one, it is readable even
 * when everything else is down. */
#define BCMA_CC_CLKCTLST	0x1E0
/* PMU indirect register pairs (wl sbchipc.h / hndpmu.c si_pmu_regcontrol) */
#define BCMA_CC_REGCTL_ADDR		0x658
#define BCMA_CC_REGCTL_DATA		0x65c
#define  RCTRL4360_RFLDO_PWR_DOWN	0x00000002
#define  BCMA_CC_CLKCTLST_FORCEHT	0x00000002
#define  BCMA_CC_CLKCTLST_HAVEHT	0x00020000
#define  BCMA_CC_CLKCTLST_BP_ON_HT	0x00080000

static void
bwn_4331_quiesce(struct bwn_pci_softc *sc)
{
	uint32_t st;
	u_int i;

	for (i = 0; i < sc->sc_ncores; i++)
		if (sc->sc_cores[i].id == 0x812 && sc->sc_cores[i].wrap != 0)
			break;
	if (i == sc->sc_ncores)
		return;
	pci_conf_write(sc->sc_pc, sc->sc_tag, BWN_PCI_BAR0_WIN,
	    sc->sc_cores[i].wrap);
	for (i = 0; i < 30; i++) {
		st = bus_space_read_4(sc->sc_memt, sc->sc_memh, BCMA_RESET_ST);
		if (st == 0)
			break;
		DELAY(10);
	}
	bus_space_write_4(sc->sc_memt, sc->sc_memh, BCMA_RESET_CTL, 1);
	(void)bus_space_read_4(sc->sc_memt, sc->sc_memh, BCMA_RESET_CTL);
	DELAY(1);
	bus_space_write_4(sc->sc_memt, sc->sc_memh, BCMA_RESET_CTL, 0);
	(void)bus_space_read_4(sc->sc_memt, sc->sc_memh, BCMA_RESET_CTL);
	DELAY(10);
	BWN_DPRINTF(sc->sc_dev, "reset the 802.11 core (left enabled by EFI)\n");
}

/*
 * Is the 802.11 core running? Asked through its wrapper, which answers in any
 * state. After a warm restart the firmware can hand the BCM43224 over with
 * the core in reset (seen on a MacBookAir5,1); a d11 read then returns
 * garbage and the next config access never completes: the machine freezes,
 * NMIs included.
 */
static bool
bwn_d11_running(struct bwn_pci_softc *sc)
{
	const struct bwn_core *d11 = bwn_find_core(sc, 0x812);
	const uint32_t on = BCMA_IOCTL_CLK | BCMA_IOCTL_PHY_CLKEN;
	uint32_t ioctl, reset;

	if (d11 == NULL || d11->wrap == 0)
		return false;
	pci_conf_write(sc->sc_pc, sc->sc_tag, BWN_PCI_BAR0_WIN, d11->wrap);
	ioctl = bus_space_read_4(sc->sc_memt, sc->sc_memh, BCMA_IOCTL);
	reset = bus_space_read_4(sc->sc_memt, sc->sc_memh, BCMA_RESET_CTL);
	pci_conf_write(sc->sc_pc, sc->sc_tag, BWN_PCI_BAR0_WIN, BWN_CC_BASE);
	aprint_verbose_dev(sc->sc_dev, "802.11 core: ioctl 0x%x reset 0x%x\n",
	    ioctl, reset);
	return reset == 0 && (ioctl & on) == on;
}

/*
 * Load one firmware blob via firmware(9). Returns 0 and a malloc'd buffer
 * (header included) on success. "name" has no extension: firmload(9) uses
 * the image name verbatim and every blob is "*.fw", so ".fw" is appended
 * here.
 */
static int
bwn_load_fw_blob(struct bwn_pci_softc *sc, const char *name, uint8_t **datap,
    size_t *lenp)
{
	firmware_handle_t fwh;
	size_t len;
	uint8_t *buf;
	int error;
	const char *alt;
	char fullname[128];

	{
		/* Only the basename matters: a dot in a directory component
		 * ("v1.2/ucode") must not suppress the extension. */
		const char *base = strrchr(name, '/');
		base = (base != NULL) ? base + 1 : name;
		if (strchr(base, '.') == NULL) {
			snprintf(fullname, sizeof(fullname), "%s.fw",
			    name);
			name = fullname;
		}
	}

	error = firmware_open("bwn", name, &fwh);

	/* Fall back to the flat layout <prefix>/bwn/NAME. */
	if (error) {
		alt = strrchr(name, '/');
		if (alt != NULL && alt[1] != '\0') {
			alt++;
			aprint_error_dev(sc->sc_dev,
			    "firmware_open(%s): %d, trying flat %s\n",
			    name, error, alt);
			error = firmware_open("bwn", alt, &fwh);
		}
	}
	if (error) {
		aprint_error_dev(sc->sc_dev, "firmware_open(%s): %d\n", name,
		    error);
		return error;
	}
	len = firmware_get_size(fwh);
	buf = firmware_malloc(len);
	if (buf == NULL) {
		firmware_close(fwh);
		return ENOMEM;
	}
	error = firmware_read(fwh, 0, buf, len);
	firmware_close(fwh);
	if (error) {
		aprint_error_dev(sc->sc_dev, "firmware_read(%s): %d\n", name,
		    error);
		firmware_free(buf, len);
		return error;
	}
	*datap = buf;
	*lenp = len;
	return 0;
}

static void
bwn_pci_attach(device_t parent, device_t self, void *aux)
{
	struct bwn_pci_softc *sc = device_private(self);
	const struct pci_attach_args *pa = aux;
	const struct bwn_hw *hw;
	pcireg_t memtype;
	int error;

	bwn_boot_mark("kernel: bwn attach (autoconf)");

	sc->sc_dev = self;
	sc->sc_pc = pa->pa_pc;
	sc->sc_tag = pa->pa_tag;
	sc->sc_pci_id = pa->pa_id;
	sc->sc_pa = *pa;	/* for the runtime interrupt and DMA setup */
	callout_init(&sc->sc_scan_ch, 0);
	callout_init(&sc->sc_heal_ch, 0);
	callout_setfunc(&sc->sc_heal_ch, bwn_heal, sc);
	callout_init(&sc->sc_rxba_ch, 0);
	callout_setfunc(&sc->sc_rxba_ch, bwn_rxba_timeout, sc);
	callout_init(&sc->sc_intrwd_ch, 0);
	callout_setfunc(&sc->sc_intrwd_ch, bwn_intr_watchdog, sc);
	/* Defaults: see docs/driver.md, "Link defaults". */
	sc->sc_wme = 1;
	sc->sc_ht = 2;
	sc->sc_ampdu = 1;
	sc->sc_txmcs = BWN_TXMCS_ADAPT;
	sc->sc_txop = 3008;	/* frame bursting: 802.11's AC_VI TXOP limit */
	/*
	 * Off: on the BCM4360 it stopped the link for up to 300 ms about once
	 * a second. That was with 2 retries; not tried yet with 5.
	 */
	sc->sc_ampdutx = 0;
	sc->sc_txba.fresh = true;	/* the AP may remember a session */
	sc->sc_vhttx = 1;
	sc->sc_vhtmax = 7;	/* MCS 8-9 fail on the 4360 board */
	sc->sc_vhtnss = 2;
	sc->sc_bw = 80;
	/* pairwise CCMP in the MAC; group keys stay in software */
	sc->sc_hwcrypto = 1;
	sc->sc_curchan = 1;	/* b43 init tunes channel 1 */
	/*
	 * Rate adaptation on; the first data frame builds the ladder.
	 * hw.bwn.txrate overrides it.
	 */
	sc->sc_rate_force = 0;
	bwn_rate_reset(sc);
	sc->sc_pci_subsys = pci_conf_read(pa->pa_pc, pa->pa_tag,
	    PCI_SUBSYS_ID_REG);
	sc->sc_chipid = 0;
	aprint_naive(": Broadcom 802.11 wireless\n");
	aprint_normal(": Broadcom 802.11 wireless\n");

	memtype = pci_mapreg_type(pa->pa_pc, pa->pa_tag, PCI_BAR0);
	error = pci_mapreg_map(pa, PCI_BAR0, memtype, 0,
	    &sc->sc_memt, &sc->sc_memh, NULL, &sc->sc_memsz);
	if (error) {
		aprint_error_dev(self, "unable to map BAR0: %d\n", error);
		bwn_attach_inert(sc, "no registers");
		return;
	}
	BWN_DPRINTF(self, "BAR0 mapped: size=0x%zx type=0x%x\n",
	    (size_t)sc->sc_memsz, memtype);

	/*
	 * Park the BAR0 window on ChipCommon before any read: EFI leaves it on
	 * the d11 core, and on the 4360 that core is in reset with the HT
	 * backplane clock down, where a read freezes the machine.
	 */
	pci_conf_write(sc->sc_pc, sc->sc_tag, BWN_PCI_BAR0_WIN, BWN_CC_BASE);

	bwn_dump_bar(sc);
	bwn_scan_erom(sc);
	/* Only ChipCommon has been read so far, which is safe on any chip. */
	if ((hw = bwn_hw_lookup(sc)) == NULL) {
		bwn_attach_inert(sc, "chip not supported");
		return;
	}
	if ((sc->sc_chipid & 0xFFFF) == 0x4331) {
		bwn_4331_quiesce(sc);
	} else if ((sc->sc_chipid & 0xFFFF) == 0x4360) {
		if (bwn_4360_powerup(sc) != 0) {
			bwn_attach_inert(sc, "power-up failed");
			return;
		}
	}
	/*
	 * The PHY type is a cross-check only. With the core off, go by the chip
	 * ID; the b43 bring-up resets and clocks the core before it reads it.
	 */
	if (hw->phytype == B43_PHYTYPE_N && !bwn_d11_running(sc)) {
		sc->sc_phy_type = hw->phytype;
	} else if (bwn_identify_phy(sc, sc->sc_d11_base) != hw->phytype) {
		bwn_attach_inert(sc, "unexpected PHY type");
		return;
	}
	/* Broadcom writes 4-digit chip IDs in hex (0x4360), 5-digit ones in decimal */
	aprint_normal_dev(self, hw->chip > 0x9999 ? "BCM%u (%s)\n" : "BCM%x (%s)\n",
	    hw->chip, hw->desc);

	/*
	 * firmware_open() fails before root is mounted; load the firmware from
	 * config_mountroot() (immediate when loaded as a module).
	 */
	config_mountroot(self, bwn_pci_attach_fw);
	if (!pmf_device_register(self, bwn_pci_suspend, bwn_pci_resume))
		aprint_error_dev(self, "couldn't establish power handler\n");
}

/* The MSI capability words, which pci(4) does not restore after D3. */
static void
bwn_msi_save(struct bwn_pci_softc *sc)
{
	sc->sc_msi_off = 0;
	if (pci_get_capability(sc->sc_pc, sc->sc_tag, PCI_CAP_MSI,
	    &sc->sc_msi_off, NULL)) {
		for (int i = 0; i < 4; i++)
			sc->sc_msi_save[i] = pci_conf_read(sc->sc_pc, sc->sc_tag,
			    sc->sc_msi_off + 4 * i);
	}
}

static void
bwn_msi_restore(struct bwn_pci_softc *sc)
{
	if (sc->sc_msi_off == 0)
		return;
	/* address and data first, the control word (MSI enable) last */
	for (int i = 3; i >= 0; i--)
		pci_conf_write(sc->sc_pc, sc->sc_tag, sc->sc_msi_off + 4 * i,
		    sc->sc_msi_save[i]);
}

/*
 * S3. Suspend takes the interface down as `ifconfig down` does (net80211
 * goes to INIT) and saves the MSI capability words, which pci(4) does not
 * restore. D3 resets the chip, so resume powers it up as attach does and
 * re-runs the b43 init from a thread (firmware upload sleeps).
 * See docs/driver.md, "Suspend and resume".
 */
static bool
bwn_pci_suspend(device_t self, const pmf_qual_t *qual)
{
	struct bwn_pci_softc *sc = device_private(self);
	struct ifnet *ifp = &sc->sc_if;

	sc->sc_resume_up = false;
	/*
	 * The lost-MSI watchdog reads the chip from a kernel-locked callout;
	 * stop it until resume has the chip back.
	 */
	callout_halt(&sc->sc_intrwd_ch, NULL);
	/* as `ifconfig down` takes it (no splnet: net80211 sends and waits) */
	if (sc->sc_attached && (ifp->if_flags & IFF_RUNNING)) {
		bwn_if_stop(ifp, 1);
		sc->sc_resume_up = true;
	}
	/*
	 * From here nothing may touch the chip until resume: a powered-down
	 * radio reads all ones and b43 polling loops would spin on it with the
	 * chip lock held. bwn_newstate and bwn_if_init refuse while
	 * sc_suspended is set.
	 */
	if (sc->sc_b43 != NULL)
		bwn_b43_quiesce(sc->sc_b43);
	/*
	 * D3 resets the chip and pci(4) restores only the first 64 bytes of
	 * config space; keep the MSI address/data for resume.
	 */
	bwn_msi_save(sc);
	sc->sc_suspended = true;
	aprint_debug_dev(self, "suspended\n");
	return true;
}

/*
 * Bring the chip back after it lost its state: out of D3 (resume) or after
 * a TX stall reset. The chip is then as EFI hands it over (d11 in reset, HT
 * clock down, RF LDO off) and a d11 read freezes the machine, so power it up
 * as attach does. After S3 the PCIe link may still be training and read all
 * ones: wait for ChipCommon (always-on ALP clock, safe to read), then retry
 * the power-up a few times. Runs in a thread: the firmware upload sleeps.
 */
static int
bwn_hw_restart(struct bwn_pci_softc *sc, bool up, const char *what)
{
	struct ifnet *ifp = &sc->sc_if;
	int error = 0, s, i, try;

	for (i = 0; i < 100; i++) {
		pci_conf_write(sc->sc_pc, sc->sc_tag, BWN_PCI_BAR0_WIN,
		    BWN_CC_BASE);
		if (bus_space_read_4(sc->sc_memt, sc->sc_memh, 0) != 0xffffffff)
			break;
		kpause("bwnwake", false, MAX(mstohz(10), 1), NULL);
	}
	BWN_TRACE(sc, "%s: chip answers after %d ms\n", what, i * 10);
	if ((sc->sc_chipid & 0xFFFF) == 0x4360) {
		for (try = 0; try < 3; try++) {
			if ((error = bwn_4360_powerup(sc)) == 0)
				break;
			aprint_debug_dev(sc->sc_dev, "%s: power-up try %d: %d\n",
			    what, try, error);
			kpause("bwnwake", false, MAX(mstohz(50), 1), NULL);
			pci_conf_write(sc->sc_pc, sc->sc_tag, BWN_PCI_BAR0_WIN,
			    BWN_CC_BASE);
		}
	}
	BWN_TRACE(sc, "%s: powered up (%d)\n", what, error);
	if (sc->sc_b43 != NULL && !error) {
		error = bwn_b43_resume(sc->sc_b43, true);
		BWN_TRACE(sc, "%s: b43 init %d\n", what, error);
		if (error)
			aprint_error_dev(sc->sc_dev, "%s: b43 init failed: %d\n",
			    what, error);
	}
	if (error) {
		/* the chip stays off limits (sc_suspended) */
		aprint_error_dev(sc->sc_dev, "%s failed\n", what);
		return error;
	}
	/* init left the radio on channel 1; make the next state change retune */
	sc->sc_curchan = 0;
	sc->sc_suspended = false;
	if (up && (ifp->if_flags & IFF_UP)) {
		s = splnet();
		bwn_if_init(ifp);
		splx(s);
	}
	if (sc->sc_ih != NULL)
		callout_schedule(&sc->sc_intrwd_ch, mstohz(BWN_INTRWD_MS));
	aprint_normal_dev(sc->sc_dev, "%s complete\n", what);
	return 0;
}

/*
 * Reset the whole chip (ChipCommon watchdog) and restart; failing that, a
 * PCIe secondary bus reset and restart. The watchdog write goes over the
 * chip's own backplane, which a hung core can block; the bus reset does not
 * depend on it. sc_suspended stays set until a restart succeeds, which keeps
 * the interrupt path off the chip; nothing here touches d11 space, which a
 * failed power-up can leave unclocked (an access freezes the machine).
 */
static int
bwn_reset_restart(struct bwn_pci_softc *sc, bool up)
{
	bwn_msi_save(sc);
	bwn_chip_reset(sc);
	bwn_msi_restore(sc);
	BWN_TRACE(sc, "reset: chip reset done\n");
	if (bwn_hw_restart(sc, up, "chip reset") == 0)
		return 0;
	if (bwn_bus_reset(sc) != 0)
		return EIO;
	return bwn_hw_restart(sc, up, "bus reset");
}

/*
 * After S3 the 4360's PMU can refuse the HT clock (seen after a lid close
 * while carrying the machine: three tries, clkctl 0x00050042). The whole-chip
 * reset brings the PMU back to its power-on state, as at boot.
 */
static void
bwn_resume_thread(void *arg)
{
	struct bwn_pci_softc *sc = arg;

	if (bwn_hw_restart(sc, sc->sc_resume_up, "resume") != 0 &&
	    bwn_reset_restart(sc, sc->sc_resume_up) != 0)
		aprint_error_dev(sc->sc_dev, "radio dead until reboot\n");
	kthread_exit(0);
}

/*
 * The microcode can stop transmitting under load (TX ring full, no TX
 * statuses; a MAC suspend then times out). A d11 core reset does not clear
 * it, a whole-chip reset does: then the same restart as after S3. See
 * docs/driver.md, "TX stall recovery".
 */
static void
bwn_reset_thread(void *arg)
{
	struct bwn_pci_softc *sc = arg;
	struct ifnet *ifp = &sc->sc_if;
	bool up;

	BWN_TRACE(sc, "reset: start\n");
	callout_halt(&sc->sc_intrwd_ch, NULL);
	up = sc->sc_attached && (ifp->if_flags & IFF_RUNNING);
	if (up)
		bwn_if_stop(ifp, 1);
	BWN_TRACE(sc, "reset: interface stopped\n");
	bwn_b43_quiesce(sc->sc_b43);
	sc->sc_suspended = true;
	if (bwn_reset_restart(sc, up) != 0)
		aprint_error_dev(sc->sc_dev, "radio dead until reboot\n");
	sc->sc_resetting = false;
	kthread_exit(0);
}

static bool
bwn_pci_resume(device_t self, const pmf_qual_t *qual)
{
	struct bwn_pci_softc *sc = device_private(self);

	bwn_msi_restore(sc);
	if (kthread_create(PRI_NONE, 0, NULL, bwn_resume_thread, sc, NULL, "bwnresume") != 0) {
		sc->sc_suspended = false;
		aprint_error_dev(self, "resume: no thread; radio stays down\n");
	}
	return true;
}

static void
bwn_pci_attach_fw(device_t self)
{
	struct bwn_pci_softc *sc = device_private(self);

	/*
	 * Everything past identification is started at runtime through
	 * hw.bwn.b43 and hw.bwn.net80211, never during boot, so a bring-up
	 * hang cannot strand a machine that always boots this kernel.
	 */
	bwn_sysctl_attach(sc);
	BWN_DPRINTF(self, "sysctl -w hw.bwn.net80211=1 brings the radio up\n");
}

/*
 * The boot firmware may hand the 4360 over with the d11 core in reset, its clock
 * request off and the PMU's HT backplane clock down. Enabling the core alone
 * is not enough: d11 space has no clock until CLKCTLST asks for HT, and a
 * read freezes the machine. This is bcma_core_set_clockmode(FAST) followed
 * by b43_bcma_wireless_core_reset() for the AC PHY, then the RF LDO.
 */
static int
bwn_4360_powerup(struct bwn_pci_softc *sc)
{
	uint32_t clkctl, ioctl;
	u_int i;

	/* 1. Force the HT backplane clock, through ChipCommon. */
	clkctl = bwn_cc_read32(sc, BCMA_CC_CLKCTLST);
	if ((clkctl & BCMA_CC_CLKCTLST_HAVEHT) == 0) {
		bwn_cc_write32(sc, BCMA_CC_CLKCTLST,
		    clkctl | BCMA_CC_CLKCTLST_FORCEHT);
		for (i = 0; i < 1000; i++) {	/* up to ~20 ms */
			clkctl = bwn_cc_read32(sc, BCMA_CC_CLKCTLST);
			if (clkctl & BCMA_CC_CLKCTLST_HAVEHT)
				break;
			delay(20);
		}
		if ((clkctl & BCMA_CC_CLKCTLST_HAVEHT) == 0) {
			aprint_error_dev(sc->sc_dev,
			    "HT clock did not come up (clkctl 0x%08x)\n", clkctl);
			return ENXIO;
		}
	}
	BWN_DPRINTF(sc->sc_dev, "backplane on HT clock (clkctl 0x%08x)\n",
	    clkctl);

	/* 2. d11 core out of reset with its clock on, via the wrapper. */
	for (i = 0; i < sc->sc_ncores; i++)
		if (sc->sc_cores[i].id == 0x812 && sc->sc_cores[i].wrap != 0)
			break;
	if (i == sc->sc_ncores) {
		aprint_error_dev(sc->sc_dev, "no d11 core to power up\n");
		return ENXIO;
	}
	pci_conf_write(sc->sc_pc, sc->sc_tag, BWN_PCI_BAR0_WIN,
	    sc->sc_cores[i].wrap);

	bus_space_write_4(sc->sc_memt, sc->sc_memh, BCMA_IOCTL,
	    BCMA_IOCTL_CLK | BCMA_IOCTL_FGC | BCMA_IOCTL_PHY_CLKEN);
	bus_space_read_4(sc->sc_memt, sc->sc_memh, BCMA_IOCTL);
	bus_space_write_4(sc->sc_memt, sc->sc_memh, BCMA_RESET_CTL, 0);
	bus_space_read_4(sc->sc_memt, sc->sc_memh, BCMA_RESET_CTL);
	delay(10);
	bus_space_write_4(sc->sc_memt, sc->sc_memh, BCMA_IOCTL,
	    BCMA_IOCTL_CLK | BCMA_IOCTL_PHY_CLKEN);

	/* b43's AC bring-up quirks: DAC mode 0x100, then a PHY clock pulse. */
	ioctl = bus_space_read_4(sc->sc_memt, sc->sc_memh, BCMA_IOCTL);
	bus_space_write_4(sc->sc_memt, sc->sc_memh, BCMA_IOCTL,
	    (ioctl & ~BCMA_IOCTL_DAC) | 0x100);
	bus_space_write_4(sc->sc_memt, sc->sc_memh, BCMA_IOCTL,
	    ioctl & ~BCMA_IOCTL_PHY_CLKEN);
	bus_space_write_4(sc->sc_memt, sc->sc_memh, BCMA_IOCTL,
	    ioctl | BCMA_IOCTL_PHY_CLKEN);

	ioctl = bus_space_read_4(sc->sc_memt, sc->sc_memh, BCMA_IOCTL);
	clkctl = bus_space_read_4(sc->sc_memt, sc->sc_memh, BCMA_RESET_CTL);
	if (clkctl != 0 || (ioctl & BCMA_IOCTL_CLK) == 0) {
		aprint_error_dev(sc->sc_dev,
		    "d11 core did not come up (ioctl 0x%08x reset 0x%08x)\n",
		    ioctl, clkctl);
		return ENXIO;
	}

	/*
	 * 3. Power the RF LDO on. wl powers it down in its "driver down" state
	 * (si_pmu_rfldo(), PMU regcontrol 0 bit 1) and up only in wlc_bmac_up;
	 * with it off every VCO calibration times out. Bits 24:20 are the LDO
	 * voltage trim, 0 on 4360b0 (wlc_phy_init_acphy). Regcontrol is the
	 * ChipCommon indirect pair 0x658/0x65c.
	 */
	{
		uint32_t v;

		pci_conf_write(sc->sc_pc, sc->sc_tag, BWN_PCI_BAR0_WIN,
		    BWN_CC_BASE);
		bus_space_write_4(sc->sc_memt, sc->sc_memh,
		    BCMA_CC_REGCTL_ADDR, 0);
		v = bus_space_read_4(sc->sc_memt, sc->sc_memh,
		    BCMA_CC_REGCTL_DATA);
		v &= ~(RCTRL4360_RFLDO_PWR_DOWN | 0x1f00000);
		bus_space_write_4(sc->sc_memt, sc->sc_memh,
		    BCMA_CC_REGCTL_DATA, v);
		v = bus_space_read_4(sc->sc_memt, sc->sc_memh,
		    BCMA_CC_REGCTL_DATA);
		BWN_DPRINTF(sc->sc_dev,
		    "RF LDO on (regcontrol0 0x%08x)\n", v);
	}
	return 0;
}

/*
 * SPROM / OTP, after Linux drivers/bcma/sprom.c. Chipcommon rev >= 31 says in
 * SROM_CONTROL whether an external SPROM is present; otherwise the BCM43224
 * always has on-chip OTP, with the SPROM image at the general-use region
 * OTPL points at. Either way it is read as 16-bit words through chipcommon.
 */
#define BCMA_CC_CAP			0x0004
#define  BCMA_CC_CAP_OTPS		0x00380000
#define  BCMA_CC_CAP_OTPS_SHIFT		19
#define  BCMA_CC_CAP_SPROM		0x40000000
#define BCMA_CC_OTPS			0x0010
#define  BCMA_CC_OTPS_GU_PROG_HW	0x00000100
#define BCMA_CC_OTPL			0x001C
#define  BCMA_CC_OTPL_GURGN_OFFSET	0x00000FFF
#define BCMA_CC_SROM_CONTROL		0x0190
#define  BCMA_CC_SROM_CONTROL_PRESENT	0x00000001
#define BCMA_CC_SPROM			0x0800
#define BCMA_CC_CHIPCTL			0x0028
#define  BCMA_CHIPCTL_4331_EXTPA_EN	0x00000010
#define  BCMA_CHIPCTL_4331_EXTPA_ON_GPIO2_5 0x00000080
#define  BCMA_CHIPCTL_4331_EXTPA_EN2	0x00001000

#define SSB_SPROM_REVISION_REV		0x00FF
#define SSB_SPROM_REVISION_CRC		0xFF00
#define SSB_SPROM8_BOARDREV		0x0082
#define SSB_SPROM8_BFLLO		0x0084
#define SSB_SPROM8_BFLHI		0x0086
#define SSB_SPROM8_IL0MAC		0x008C
#define SSB_SPROM8_ANTAVAIL		0x009C

static const uint8_t bwn_crc8_table[256] = {
	0x00, 0xF7, 0xB9, 0x4E, 0x25, 0xD2, 0x9C, 0x6B,
	0x4A, 0xBD, 0xF3, 0x04, 0x6F, 0x98, 0xD6, 0x21,
	0x94, 0x63, 0x2D, 0xDA, 0xB1, 0x46, 0x08, 0xFF,
	0xDE, 0x29, 0x67, 0x90, 0xFB, 0x0C, 0x42, 0xB5,
	0x7F, 0x88, 0xC6, 0x31, 0x5A, 0xAD, 0xE3, 0x14,
	0x35, 0xC2, 0x8C, 0x7B, 0x10, 0xE7, 0xA9, 0x5E,
	0xEB, 0x1C, 0x52, 0xA5, 0xCE, 0x39, 0x77, 0x80,
	0xA1, 0x56, 0x18, 0xEF, 0x84, 0x73, 0x3D, 0xCA,
	0xFE, 0x09, 0x47, 0xB0, 0xDB, 0x2C, 0x62, 0x95,
	0xB4, 0x43, 0x0D, 0xFA, 0x91, 0x66, 0x28, 0xDF,
	0x6A, 0x9D, 0xD3, 0x24, 0x4F, 0xB8, 0xF6, 0x01,
	0x20, 0xD7, 0x99, 0x6E, 0x05, 0xF2, 0xBC, 0x4B,
	0x81, 0x76, 0x38, 0xCF, 0xA4, 0x53, 0x1D, 0xEA,
	0xCB, 0x3C, 0x72, 0x85, 0xEE, 0x19, 0x57, 0xA0,
	0x15, 0xE2, 0xAC, 0x5B, 0x30, 0xC7, 0x89, 0x7E,
	0x5F, 0xA8, 0xE6, 0x11, 0x7A, 0x8D, 0xC3, 0x34,
	0xAB, 0x5C, 0x12, 0xE5, 0x8E, 0x79, 0x37, 0xC0,
	0xE1, 0x16, 0x58, 0xAF, 0xC4, 0x33, 0x7D, 0x8A,
	0x3F, 0xC8, 0x86, 0x71, 0x1A, 0xED, 0xA3, 0x54,
	0x75, 0x82, 0xCC, 0x3B, 0x50, 0xA7, 0xE9, 0x1E,
	0xD4, 0x23, 0x6D, 0x9A, 0xF1, 0x06, 0x48, 0xBF,
	0x9E, 0x69, 0x27, 0xD0, 0xBB, 0x4C, 0x02, 0xF5,
	0x40, 0xB7, 0xF9, 0x0E, 0x65, 0x92, 0xDC, 0x2B,
	0x0A, 0xFD, 0xB3, 0x44, 0x2F, 0xD8, 0x96, 0x61,
	0x55, 0xA2, 0xEC, 0x1B, 0x70, 0x87, 0xC9, 0x3E,
	0x1F, 0xE8, 0xA6, 0x51, 0x3A, 0xCD, 0x83, 0x74,
	0xC1, 0x36, 0x78, 0x8F, 0xE4, 0x13, 0x5D, 0xAA,
	0x8B, 0x7C, 0x32, 0xC5, 0xAE, 0x59, 0x17, 0xE0,
	0x2A, 0xDD, 0x93, 0x64, 0x0F, 0xF8, 0xB6, 0x41,
	0x60, 0x97, 0xD9, 0x2E, 0x45, 0xB2, 0xFC, 0x0B,
	0xBE, 0x49, 0x07, 0xF0, 0x9B, 0x6C, 0x22, 0xD5,
	0xF4, 0x03, 0x4D, 0xBA, 0xD1, 0x26, 0x68, 0x9F,
};

static bool
bwn_sprom_crc_ok(const uint16_t *w, size_t n)
{
	uint8_t crc = 0xFF;
	size_t i;

	for (i = 0; i < n - 1; i++) {
		crc = bwn_crc8_table[crc ^ (w[i] & 0xFF)];
		crc = bwn_crc8_table[crc ^ (w[i] >> 8)];
	}
	crc = bwn_crc8_table[crc ^ (w[n - 1] & 0xFF)];
	crc ^= 0xFF;
	return crc == ((w[n - 1] & SSB_SPROM_REVISION_CRC) >> 8);
}

static uint32_t
bwn_cc_read32(struct bwn_pci_softc *sc, bus_size_t off)
{
	pci_conf_write(sc->sc_pc, sc->sc_tag, BWN_PCI_BAR0_WIN, BWN_CC_BASE);
	return bus_space_read_4(sc->sc_memt, sc->sc_memh, off);
}

static void
bwn_cc_write32(struct bwn_pci_softc *sc, bus_size_t off, uint32_t v)
{
	pci_conf_write(sc->sc_pc, sc->sc_tag, BWN_PCI_BAR0_WIN, BWN_CC_BASE);
	bus_space_write_4(sc->sc_memt, sc->sc_memh, off, v);
}

int
bwn_sprom_read(struct bwn_pci_softc *sc)
{
	if (sc->sc_sprom_words != 0)
		return 0;
	return bwn_sprom_read1(sc);
}

static int
bwn_sprom_read1(struct bwn_pci_softc *sc)
{
	static const size_t sizes[] = { 220, 230, 234 };	/* r4/r8, r10, r11 */
	uint32_t cap, off = BCMA_CC_SPROM;
	uint16_t *w = sc->sc_sprom;
	size_t i, k, n = 0;
	const char *src = "SPROM";
	bool is4331;

	cap = bwn_cc_read32(sc, BCMA_CC_CAP);
	if (!(cap & BCMA_CC_CAP_SPROM) ||
	    !(bwn_cc_read32(sc, BCMA_CC_SROM_CONTROL) &
	      BCMA_CC_SROM_CONTROL_PRESENT)) {
		src = "OTP";
		if (((cap & BCMA_CC_CAP_OTPS) >> BCMA_CC_CAP_OTPS_SHIFT) == 0 ||
		    !(bwn_cc_read32(sc, BCMA_CC_OTPS) &
		      BCMA_CC_OTPS_GU_PROG_HW)) {
			aprint_error_dev(sc->sc_dev,
			    "no SPROM and no programmed OTP (cap 0x%08x)\n", cap);
			return ENOENT;
		}
		off = BCMA_CC_SPROM + ((bwn_cc_read32(sc, BCMA_CC_OTPL) &
		    BCMA_CC_OTPL_GURGN_OFFSET) >> 3);
	}

	/* The BCM4331's external PA lines share pins with the SPROM, so they
	 * are off while it is read (bcma_sprom_get()); bwn_b43_attach() turns
	 * them back on. */
	is4331 = (sc->sc_chipid & 0xFFFF) == 0x4331;
	if (is4331)
		bwn_cc_write32(sc, BCMA_CC_CHIPCTL,
		    bwn_cc_read32(sc, BCMA_CC_CHIPCTL) &
		    ~(BCMA_CHIPCTL_4331_EXTPA_EN | BCMA_CHIPCTL_4331_EXTPA_EN2 |
		      BCMA_CHIPCTL_4331_EXTPA_ON_GPIO2_5));
	pci_conf_write(sc->sc_pc, sc->sc_tag, BWN_PCI_BAR0_WIN, BWN_CC_BASE);
	for (k = 0; k < __arraycount(sizes) && n == 0; k++) {
		for (i = 0; i < sizes[k]; i++)
			w[i] = bus_space_read_2(sc->sc_memt, sc->sc_memh,
			    off + i * 2);
		if (bwn_sprom_crc_ok(w, sizes[k]))
			n = sizes[k];
	}
	if (n == 0) {
		aprint_error_dev(sc->sc_dev, "%s at 0x%x: bad CRC\n", src, off);
		if ((sc->sc_chipid & 0xFFFF) != 0x4360)
			return EIO;
		/*
		 * The 4360 (CC rev 43): the flat SROM window reads all ones and
		 * OTP reads via OTPP never set VALUE. Reading the real image needs
		 * wl's SROM/OTP command sequences; use a synthesized one with a
		 * locally administered MAC and neutral board data.
		 */
		aprint_error_dev(sc->sc_dev,
		    "4360 SPROM/OTP unreadable; synthesizing (MAC 02:4e:43:60:00:42)\n");
		sc->sc_macaddr[0] = 0x02;
		sc->sc_macaddr[1] = 0x4e;
		sc->sc_macaddr[2] = 0x43;
		sc->sc_macaddr[3] = 0x60;
		sc->sc_macaddr[4] = 0x00;
		sc->sc_macaddr[5] = 0x42;
		sc->sc_sprom_rev = 11;
		sc->sc_sprom_words = 0;
		sc->sc_boardrev = 0x1102;
		sc->sc_boardflags = 0;
		sc->sc_antavail_bg = 0x3;
		return 0;
	}
	sc->sc_sprom_rev = w[n - 1] & SSB_SPROM_REVISION_REV;
	sc->sc_sprom_words = n;

#define SPW(o)	(w[(o) / 2])
	for (i = 0; i < 3; i++) {
		sc->sc_macaddr[i * 2] = SPW((sc->sc_sprom_rev == 11 ?
		    144 : SSB_SPROM8_IL0MAC) + i * 2) >> 8;
		sc->sc_macaddr[i * 2 + 1] = SPW((sc->sc_sprom_rev == 11 ?
		    144 : SSB_SPROM8_IL0MAC) + i * 2) & 0xFF;
	}
	sc->sc_boardrev = SPW(SSB_SPROM8_BOARDREV);
	sc->sc_boardflags = SPW(SSB_SPROM8_BFLLO) |
	    ((uint32_t)SPW(SSB_SPROM8_BFLHI) << 16);
	sc->sc_antavail_bg = SPW(sc->sc_sprom_rev == 11 ? 160 :
	    SSB_SPROM8_ANTAVAIL) & 0xFF;
#undef SPW

	BWN_TRACE(sc, "%s rev %u at 0x%x (%zu words): mac %s boardrev 0x%04x "
	    "boardflags 0x%08x antavail 0x%x\n", src, sc->sc_sprom_rev, off, n,
	    ether_sprintf(sc->sc_macaddr), sc->sc_boardrev, sc->sc_boardflags,
	    sc->sc_antavail_bg);
	return 0;
}

/*
 * Boot timing hook: bring-up and association milestones are reported here.
 * A weak no-op; a platform that times its boot provides the real one.
 */
__attribute__((__weak__)) void
bwn_boot_mark(const char *label)
{
}

/*
 * The attach runs in its own thread, never in the sysctl handler: that holds
 * the sysctl lock, and ieee80211_ifattach() creates net80211's sysctl nodes,
 * which takes it again - a self-deadlock the watchdog then resets.
 */
void
bwn_attach_thread(void *arg)
{
	struct bwn_pci_softc *sc = arg;

	bwn_boot_mark("wifi: bring-up start");
	if (bwn_b43_bringup(sc) == 0) {
		bwn_boot_mark("wifi: firmware and PHY up");
		(void)bwn_attach_net80211(sc);
		bwn_boot_mark("wifi: interface attached");
	}
	kthread_exit(0);
}

/*
 * The b43 port: callbacks it needs from this side, and the bring-up.
 */
static void
bwn_b43_conf_write(void *cookie, int reg, uint32_t val)
{
	struct bwn_pci_softc *sc = cookie;

	pci_conf_write(sc->sc_pc, sc->sc_tag, reg, val);
}

static uint32_t
bwn_b43_conf_read(void *cookie, int reg)
{
	struct bwn_pci_softc *sc = cookie;

	return pci_conf_read(sc->sc_pc, sc->sc_tag, reg);
}

static int
bwn_b43_load_fw(void *cookie, const char *name, uint8_t **data, size_t *len)
{
	return bwn_load_fw_blob(cookie, name, data, len);
}

static void
bwn_b43_free_fw(void *cookie, uint8_t *data, size_t len)
{
	firmware_free(data, len);
}

static int
bwn_intr(void *arg)
{
	struct bwn_pci_softc *sc = arg;

	if (sc->sc_b43 == NULL || sc->sc_suspended)
		return 0;
	return bwn_b43_intr(sc->sc_b43);
}

/* Established at runtime, once the MAC has started; see bwn_b43_bringup. */
static int
bwn_intr_setup(struct bwn_pci_softc *sc)
{
	char intrbuf[PCI_INTRSTR_LEN];
	const char *intrstr;

	if (sc->sc_ih != NULL)
		return 0;
	if (pci_intr_alloc(&sc->sc_pa, &sc->sc_pihp, NULL, 0) != 0) {
		aprint_error_dev(sc->sc_dev, "cannot allocate an interrupt\n");
		return ENXIO;
	}
	intrstr = pci_intr_string(sc->sc_pc, sc->sc_pihp[0], intrbuf,
	    sizeof(intrbuf));
	/*
	 * MPSAFE: the handler (bwn_b43_intr) only touches the chip and the
	 * rings, under the b43 side's spin lock, and hands frames and TX
	 * outcomes to a kernel-locked softint, so its slow register reads do
	 * not hold the kernel lock that if_start and net80211 need.
	 */
	pci_intr_setattr(sc->sc_pc, &sc->sc_pihp[0], PCI_INTR_MPSAFE, true);
	sc->sc_ih = pci_intr_establish_xname(sc->sc_pc, sc->sc_pihp[0],
	    IPL_NET, bwn_intr, sc, device_xname(sc->sc_dev));
	if (sc->sc_ih == NULL) {
		aprint_error_dev(sc->sc_dev, "cannot establish interrupt %s\n",
		    intrstr);
		pci_intr_release(sc->sc_pc, sc->sc_pihp, 1);
		return ENXIO;
	}
	aprint_normal_dev(sc->sc_dev, "interrupting at %s\n", intrstr);
	callout_schedule(&sc->sc_intrwd_ch, mstohz(BWN_INTRWD_MS));
	return 0;
}

/*
 * Every BWN_INTRWD_MS: a lost MSI (see bwn_b43_intr) stops RX, TX status
 * and with them the whole link until a down/up. Run the handler when a
 * reason sits there with no interrupt to show for it.
 */
/*
 * TX stall: frames on the ring and no TX status for BWN_TXWD_MS. Resets at
 * most once per BWN_TXWD_GAP_MS, so a chip that does not recover is not
 * reset in a loop. Older chips are only logged, with the microcode's counters
 * when it starts and when it is over.
 */
#define BWN_TXWD_MS	2000
#define BWN_TXWD_GAP_MS	10000

static void
bwn_tx_watch(struct bwn_pci_softc *sc)
{
	unsigned long done;
	u_int pending;
	const bool legacy = (sc->sc_chipid & 0xFFFF) != 0x4360;
	char diag[256];

	/*
	 * The recovery (whole-chip reset, then bwn_hw_restart) is the 4360's:
	 * the restart powers only that chip back up.
	 */
	if (sc->sc_resetting)
		return;
	bwn_b43_tx_progress(sc->sc_b43, &pending, &done);
	if (pending == 0 || done != sc->sc_txwd_done) {
		if (legacy && sc->sc_txwd_ticks >= BWN_TXWD_MS / BWN_INTRWD_MS) {
			bwn_b43_radio_diag(sc->sc_b43, diag, sizeof(diag));
			aprint_normal_dev(sc->sc_dev,
			    "TX goes on after %u ms: %s\n",
			    sc->sc_txwd_ticks * BWN_INTRWD_MS, diag);
		}
		sc->sc_txwd_done = done;
		sc->sc_txwd_ticks = 0;
		return;
	}
	if (++sc->sc_txwd_ticks < BWN_TXWD_MS / BWN_INTRWD_MS)
		return;
	if (legacy) {
		if (sc->sc_txwd_ticks == BWN_TXWD_MS / BWN_INTRWD_MS) {
			bwn_b43_radio_diag(sc->sc_b43, diag, sizeof(diag));
			aprint_normal_dev(sc->sc_dev,
			    "TX stalled (%u frames queued, no status for "
			    "%d ms): %s\n", pending, BWN_TXWD_MS, diag);
		}
		return;
	}
	sc->sc_txwd_ticks = 0;
	if (sc->sc_txwd_last != 0 &&
	    getticks() - sc->sc_txwd_last < mstohz(BWN_TXWD_GAP_MS))
		return;
	sc->sc_txwd_last = getticks();
	aprint_normal_dev(sc->sc_dev,
	    "TX stalled (%u frames queued, no status for %d ms): resetting\n",
	    pending, BWN_TXWD_MS);
	(void)bwn_reset_request(sc);
}

/* Start a chip reset (bwn_reset_thread) unless one is running. */
int
bwn_reset_request(struct bwn_pci_softc *sc)
{
	if (sc->sc_resetting || sc->sc_b43 == NULL)
		return EBUSY;
	sc->sc_resetting = true;
	if (kthread_create(PRI_NONE, 0, NULL, bwn_reset_thread, sc, NULL,
	    "bwnreset") != 0) {
		sc->sc_resetting = false;
		return EAGAIN;
	}
	return 0;
}

static void
bwn_intr_watchdog(void *arg)
{
	struct bwn_pci_softc *sc = arg;

	if (sc->sc_suspended)
		return;		/* bwn_resume_thread restarts it */
	if (sc->sc_b43 != NULL)
		bwn_b43_intr_watch(sc->sc_b43);
	if (sc->sc_b43 != NULL && sc->sc_attached)
		bwn_tx_watch(sc);
	callout_schedule(&sc->sc_intrwd_ch, mstohz(BWN_INTRWD_MS));
}

static const struct bwn_core *
bwn_find_core(struct bwn_pci_softc *sc, uint16_t id)
{
	for (u_int i = 0; i < sc->sc_ncores; i++)
		if (sc->sc_cores[i].id == id)
			return &sc->sc_cores[i];
	return NULL;
}

/*
 * Whole-chip reset through the ChipCommon watchdog, as Linux brcmfmac's
 * brcmf_pcie_reset_device() does on the same PCIe gen2 parts. ASPM is off
 * across it, and a PCIe2 core up to rev 13 needs its config shadow written
 * back afterwards. The chip then comes back as from power-on.
 */
#define BWN_CC_WATCHDOG		0x80
#define BWN_PCIE2_CONFIGADDR	0x120
#define BWN_PCIE2_CONFIGDATA	0x124

static void
bwn_chip_reset(struct bwn_pci_softc *sc)
{
	static const uint16_t cfg[] = { 0x004, 0x04c, 0x058, 0x05c, 0x060,
	    0x064, 0x0dc, 0x228, 0x248, 0x4e0, 0x4f4 };
	const struct bwn_core *pcie = bwn_find_core(sc, 0x83c);
	pcireg_t lcsr = 0;
	int cap = 0;
	u_int i;

	if (pci_get_capability(sc->sc_pc, sc->sc_tag, PCI_CAP_PCIEXPRESS,
	    &cap, NULL)) {
		lcsr = pci_conf_read(sc->sc_pc, sc->sc_tag, cap + PCIE_LCSR);
		pci_conf_write(sc->sc_pc, sc->sc_tag, cap + PCIE_LCSR,
		    lcsr & ~(PCIE_LCSR_ASPM_L0S | PCIE_LCSR_ASPM_L1));
	}
	pci_conf_write(sc->sc_pc, sc->sc_tag, BWN_PCI_BAR0_WIN, BWN_CC_BASE);
	bus_space_write_4(sc->sc_memt, sc->sc_memh, BWN_CC_WATCHDOG, 4);
	kpause("bwnrst", false, MAX(mstohz(100), 1), NULL);
	if (cap != 0)
		pci_conf_write(sc->sc_pc, sc->sc_tag, cap + PCIE_LCSR, lcsr);
	if (pcie != NULL && pcie->rev <= 13) {
		pci_conf_write(sc->sc_pc, sc->sc_tag, BWN_PCI_BAR0_WIN,
		    pcie->addr);
		for (i = 0; i < __arraycount(cfg); i++) {
			bus_space_write_4(sc->sc_memt, sc->sc_memh,
			    BWN_PCIE2_CONFIGADDR, cfg[i]);
			bus_space_write_4(sc->sc_memt, sc->sc_memh,
			    BWN_PCIE2_CONFIGDATA, bus_space_read_4(sc->sc_memt,
			    sc->sc_memh, BWN_PCIE2_CONFIGDATA));
		}
	}
	pci_conf_write(sc->sc_pc, sc->sc_tag, BWN_PCI_BAR0_WIN, BWN_CC_BASE);
}

/*
 * Secondary bus reset through the parent bridge (as Linux
 * pci_reset_secondary_bus()): resets the device as a power cycle does. The
 * config header is saved and written back; the MSI words are restored too.
 */
static int
bwn_bus_reset(struct bwn_pci_softc *sc)
{
	struct pci_softc *psc = device_private(device_parent(sc->sc_dev));
	struct pci_conf_state cs;
	pcitag_t br;
	pcireg_t ctl;
	int i;

	if (psc->sc_bridgetag == NULL)
		return ENXIO;
	br = *psc->sc_bridgetag;
	pci_conf_capture(sc->sc_pc, sc->sc_tag, &cs);
	ctl = pci_conf_read(sc->sc_pc, br, PCI_BRIDGE_CONTROL_REG);
	pci_conf_write(sc->sc_pc, br, PCI_BRIDGE_CONTROL_REG,
	    ctl | PCI_BRIDGE_CONTROL_SECBR);
	kpause("bwnsbr", false, MAX(mstohz(2), 1), NULL);
	pci_conf_write(sc->sc_pc, br, PCI_BRIDGE_CONTROL_REG,
	    ctl & ~PCI_BRIDGE_CONTROL_SECBR);
	/* the link retrains; the device answers config reads when ready */
	kpause("bwnsbr", false, MAX(mstohz(100), 1), NULL);
	for (i = 0; i < 90; i++) {
		if (PCI_VENDOR(pci_conf_read(sc->sc_pc, sc->sc_tag,
		    PCI_ID_REG)) == PCI_VENDOR_BROADCOM)
			break;
		kpause("bwnsbr", false, MAX(mstohz(10), 1), NULL);
	}
	if (i == 90)
		return ETIMEDOUT;
	pci_conf_restore(sc->sc_pc, sc->sc_tag, &cs);
	bwn_msi_restore(sc);
	return 0;
}

static void
bwn_cfg_core(struct bwn_b43_core *dst, const struct bwn_core *c)
{
	dst->addr = c->addr;
	dst->wrap = c->wrap;
	dst->id = c->id;
	dst->rev = c->rev;
}

int
bwn_b43_bringup(struct bwn_pci_softc *sc)
{
	struct bwn_b43_cfg cfg;
	const struct bwn_core *cc, *d11, *pcie;
	char desc[160];
	pcireg_t csr;
	int error;

	if (sc->sc_b43 != NULL)
		return 0;
	cc = bwn_find_core(sc, 0x800);
	d11 = bwn_find_core(sc, 0x812);
	/*
	 * The host bridge core: PCIe gen1 (0x820) on the 43224/4331, gen2
	 * (0x83c) on the 4360. b43 only needs it listed; the bcma_host_pci_*
	 * calls on it are stubs here.
	 */
	pcie = bwn_find_core(sc, 0x820);
	if (pcie == NULL)
		pcie = bwn_find_core(sc, 0x83c);
	if (cc == NULL || d11 == NULL || pcie == NULL ||
	    d11->wrap == 0 || cc->wrap == 0) {
		aprint_error_dev(sc->sc_dev, "b43: cores missing from the EROM\n");
		return ENXIO;
	}
	BWN_TRACE(sc, "b43: reading SPROM/OTP\n");
	if ((error = bwn_sprom_read(sc)) != 0)
		return error;
	BWN_TRACE(sc, "b43: SPROM/OTP read complete\n");

	memset(&cfg, 0, sizeof(cfg));
	cfg.memt = sc->sc_memt;
	cfg.memh = sc->sc_memh;
	cfg.cookie = sc;
	cfg.conf_write = bwn_b43_conf_write;
	cfg.conf_read = bwn_b43_conf_read;
	cfg.load_fw = bwn_b43_load_fw;
	cfg.free_fw = bwn_b43_free_fw;
	cfg.rx = bwn_b43_rx;
	cfg.tx_done = bwn_b43_tx_done;
	cfg.ampdu_drop = bwn_ampdu_drop;
	cfg.dmat = sc->sc_pa.pa_dmat;
	bwn_cfg_core(&cfg.cc, cc);
	bwn_cfg_core(&cfg.d11, d11);
	bwn_cfg_core(&cfg.pcie, pcie);
	cfg.chip_id = sc->sc_chipid & 0xFFFF;
	cfg.chip_rev = (sc->sc_chipid >> 16) & 0xF;
	cfg.chip_pkg = (sc->sc_chipid >> 20) & 0xF;
	cfg.pci_vendor = PCI_VENDOR(sc->sc_pci_id);
	cfg.pci_device = PCI_PRODUCT(sc->sc_pci_id);
	cfg.board_vendor = PCI_VENDOR(sc->sc_pci_subsys);
	cfg.board_type = PCI_PRODUCT(sc->sc_pci_subsys);
	cfg.sprom = sc->sc_sprom;
	cfg.sprom_words = sc->sc_sprom_words;

	BWN_TRACE(sc, "b43: chip 0x%04x rev %u pkg %u; d11 0x%08x/0x%08x "
	    "rev %u; attaching\n", cfg.chip_id, cfg.chip_rev, cfg.chip_pkg,
	    d11->addr, d11->wrap, d11->rev);
	/*
	 * The rev 40+ (d11ac) TX header encodes VHT rates and the hardware
	 * key; fw598 has neither, so older cores send legacy and HT rates and
	 * leave CCMP to net80211 (a hardware key there sent frames with a CCMP
	 * header and no encryption, which the AP acked and discarded).
	 */
	sc->sc_d11ac = d11->rev >= 40;
	if (!sc->sc_d11ac) {
		sc->sc_hwcrypto = 0;
		/*
		 * 20 MHz only: 40/80 MHz tuning is the AC-PHY's. Advertising
		 * 40 MHz (and VHT with it) let a 5 GHz AP send unicast data
		 * wide, which the N-PHY never decoded: associated, no traffic.
		 */
		sc->sc_bw = 20;
		/*
		 * A-MPDUs both ways where the host builds them. HT TX rates
		 * pay off with them only: single frames were no faster than
		 * at OFDM 54, so the other cores stay at legacy TX rates.
		 */
		sc->sc_hostagg = BWN_HOST_AMPDU(d11->rev);
		sc->sc_ampdu = sc->sc_ampdutx = sc->sc_hostagg;
		sc->sc_txmcs = sc->sc_hostagg ? BWN_TXMCS_ADAPT2 : -1;
	}
	/*
	 * The firmware leaves bus mastering off after a warm restart. Without
	 * it the radio runs but no frame gets to or from memory.
	 */
	csr = pci_conf_read(sc->sc_pc, sc->sc_tag, PCI_COMMAND_STATUS_REG);
	pci_conf_write(sc->sc_pc, sc->sc_tag, PCI_COMMAND_STATUS_REG,
	    (csr & 0xffff) | PCI_COMMAND_MASTER_ENABLE);
	sc->sc_b43 = bwn_b43_attach(&cfg);
	if (sc->sc_b43 == NULL) {
		BWN_TRACE(sc, "b43: attach failed\n");
		return EIO;
	}
	bwn_b43_describe(sc->sc_b43, desc, sizeof(desc));
	BWN_TRACE(sc, "b43: attached: %s\n", desc);

	BWN_TRACE(sc, "b43: init (firmware, chip, PHY, RX DMA)\n");
	error = bwn_b43_init(sc->sc_b43);
	BWN_TRACE(sc, "b43: init returned %d\n", error);
	if (error)
		return EIO;
	BWN_TRACE(sc, "b43: starting the MAC (promiscuous, channel 1)\n");
	bwn_b43_start(sc->sc_b43, true);
	BWN_TRACE(sc, "b43: MAC running\n");
	/*
	 * The interrupt only once the core is STARTED: before that the
	 * handler leaves the chip alone, so a level-triggered INTx line the
	 * chip already asserts would storm. An MSI raised in between is
	 * caught by the lost-MSI watchdog that bwn_intr_setup() starts.
	 */
	if ((error = bwn_intr_setup(sc)) != 0)
		return error;
	return 0;
}

MODULE(MODULE_CLASS_DRIVER, bwn_pci, NULL);

/*
 * Built into the kernel, config(1) generates the autoconf tables in the
 * kernel's own ioconf.c; including it here too would redefine them. Only the
 * module build uses the tables generated from if_bwn_pci.ioconf.
 */
#ifdef _MODULE
#include "ioconf.c"
#endif

static int
bwn_pci_modcmd(modcmd_t cmd, void *arg)
{
#ifdef _MODULE
	switch (cmd) {
	case MODULE_CMD_INIT:
		return config_init_component(cfdriver_ioconf_bwn_pci,
		    cfattach_ioconf_bwn_pci, cfdata_ioconf_bwn_pci);
	case MODULE_CMD_FINI:
		return config_fini_component(cfdriver_ioconf_bwn_pci,
		    cfattach_ioconf_bwn_pci, cfdata_ioconf_bwn_pci);
	default:
		return ENOTTY;
	}
#else
	return 0;
#endif
}
