/*	$NetBSD$	*/

/*
 * bwn_debug.c -- the diagnostic hw.bwn.* sysctls of bwn(4), compiled with
 * options BWN_DEBUG (docs/debugging.md).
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

static int
bwn_sysctl_bmcloop(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	int val = bwn_bmc_loopback, error;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	bwn_bmc_loopback = val;
	/* Re-run the BMC init: the loopback bit only sticks through the
	 * INITREQ handshake, a plain register RMW reads back unchanged. */
	if (sc->sc_b43 != NULL) {
		bwn_b43_bmc_reinit(sc->sc_b43);
		aprint_normal_dev(sc->sc_dev, "BMC re-init with loopback=%d\n",
		    val);
	}
	return 0;
}

static void
bwn_b43_thread(void *arg)
{
	(void)bwn_b43_bringup(arg);
	kthread_exit(0);
}

/*
 * hw.bwn.intrstats: interrupt counters, the last IRQ and DMA reasons and
 * the TX engine state as the handler saw them.
 */
static int
bwn_sysctl_intrstats(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	struct bwn_irq_stats s;
	char buf[512];

	bwn_b43_irq_stats(sc->sc_b43, &s);
	snprintf(buf, sizeof(buf),
	    "entries %lu, early %lu, lost %lu; reason %08x mask %08x; dma "
	    "%08x %08x %08x %08x %08x %08x\n"
	    "hw mask %08x; TX ctl %08x index %08x status %08x error %08x; "
	    "xmitstat %08x %08x %08x %08x; ring h%u t%u used %u\n"
	    "RX status %08x index %08x; slot %u, full-ring underflows %lu",
	    s.entries, s.early, s.lost, s.reason, s.mask,
	    s.dma_reason[0], s.dma_reason[1], s.dma_reason[2],
	    s.dma_reason[3], s.dma_reason[4], s.dma_reason[5],
	    s.mask_read, s.txctl, s.txindex, s.txstatus, s.txerror,
	    s.xmitstat[0], s.xmitstat[1], s.xmitstat[2], s.xmitstat[3],
	    s.ring_head, s.ring_tail, s.ring_used,
	    s.rxstatus, s.rxindex, s.rx_cur, s.rx_fullring);
	node.sysctl_data = buf;
	node.sysctl_size = strlen(buf) + 1;
	return sysctl_lookup(SYSCTLFN_CALL(&node));
}

static int
bwn_sysctl_b43(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	int val = sc->sc_b43 != NULL, error;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	if (val && sc->sc_b43 == NULL)
		error = kthread_create(PRI_NONE, 0, NULL, bwn_b43_thread, sc,
		    NULL, "bwnb43");
	return error;
}

/*
 * hw.bwn.only5g: limit net80211's active channels so the next scan
 * (ifconfig down; up) can only pick a BSS there: 1 = every 5 GHz channel,
 * > 14 = just that one, 0 = everything. Otherwise the AP choice is the
 * first match, as every scan result reports the same signal.
 */
static int
bwn_sysctl_only5g(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	struct ieee80211com *ic = &sc->sc_ic;
	int val = sc->sc_only5g, error, c;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	sc->sc_only5g = val;
	for (c = 1; c < IEEE80211_CHAN_MAX; c++) {
		bool on;

		if (ic->ic_channels[c].ic_freq == 0)
			continue;
		if (val == 0)
			on = true;
		else if (val == 1)
			on = c > 14;
		else
			on = c == val;
		if (on) {
			setbit(ic->ic_chan_active, c);
			setbit(ic->ic_chan_avail, c);
		} else {
			clrbit(ic->ic_chan_active, c);
			clrbit(ic->ic_chan_avail, c);
		}
	}
	return 0;
}

static int
bwn_sysctl_forcechan(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	int val = sc->sc_forcechan, error, chan;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	sc->sc_forcechan = val;
	if (val == 0 || sc->sc_b43 == NULL)
		return 0;

	chan = bwn_b43_set_channel(sc->sc_b43, val, val > 14);
	aprint_normal_dev(sc->sc_dev, "force channel %d (%d GHz): %d\n", val,
	    val > 14 ? 5 : 2, chan);
	if (chan == 0) {
		sc->sc_curchan = val;
		sc->sc_curband5 = val > 14;
	}
	return 0;
}

static int
bwn_sysctl_rxdbg(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	int val = sc->sc_rxdbg, error;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	sc->sc_rxdbg = val != 0;
	sc->sc_rxlog = 0;
	return 0;
}

/* hw.bwn.txstrace: the TX status trace cap, which lives in bwn_tx.c. */
static int
bwn_sysctl_txstrace(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	int val = bwn_txs_trace_limit, error;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	bwn_txs_trace_limit = val;
	return 0;
}

/*
 * hw.bwn.pawatch = N: arm the PA-keying watch for the next N frames (see
 * bwn_tx.c).  Writing clears the accumulated stats first so one reading
 * covers exactly the armed run; the formatted result is hw.bwn.pawatch_stats.
 */
static int
bwn_sysctl_pawatch(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	int val = bwn_pawatch_frames, error;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	if (val < 0)
		return EINVAL;
	bwn_pawatch_arm(val);
	return 0;
}

static int
bwn_sysctl_pawatch_ms(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	int val = bwn_pawatch_ms, error;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	if (val < 1 || val > 100)
		return EINVAL;
	bwn_pawatch_ms = val;
	return 0;
}

static int
bwn_sysctl_pawatch_stats(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	char buf[640];

	bwn_pawatch_dump(buf, sizeof(buf));
	node.sysctl_data = buf;
	node.sysctl_size = strlen(buf) + 1;
	return sysctl_lookup(SYSCTLFN_CALL(&node));
}

/*
 * hw.bwn.mcl: replace the AC TX header's MacTxControlLow for the next
 * frames (-1 = built-in wl-exact STMSDU|IACK|0x800).  Pairs with
 * hw.bwn.pawatch to A/B whether any MCL bit makes the ucode key the PA.
 */
static int
bwn_sysctl_mcl(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	int val = bwn_mcl, error;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	if (val < -1 || val > 0xffff)
		return EINVAL;
	bwn_mcl = val;
	return 0;
}

/*
 * hw.bwn.series: OR-mask for the series-control word's protection field
 * (bit3 0x8 / bit2 0x4; -1 = the built-in wl-exact choice, 0 = none).
 */
static int
bwn_sysctl_series(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	int val = bwn_series, error;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	if (val < -1 || val > 0xc || (val >= 0 && (val & 3)))
		return EINVAL;
	bwn_series = val;
	return 0;
}

/* hw.bwn.wlshm: apply wl's non-default init SHM writes on the next init */
static int
bwn_sysctl_wlshm(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	int val = bwn_wlshm, error;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	bwn_wlshm = val != 0;
	return 0;
}

static int
bwn_sysctl_txidx(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	int val = sc->sc_txidx, error;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	if (val < 0 || val > 127)
		return EINVAL;
	sc->sc_txidx = val;
	if (sc->sc_b43 != NULL)
		bwn_b43_set_txidx(sc->sc_b43, val);
	return 0;
}

static int
bwn_sysctl_txiq5g(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	int val = bwn_ac_txiq5g_a, error;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	if (val < -512 || val > 511)
		return EINVAL;
	if (sc->sc_b43 != NULL)
		bwn_b43_txiq5g(sc->sc_b43, val);
	else
		bwn_ac_txiq5g_a = val;
	return 0;
}

static int
bwn_sysctl_crsforce(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	int val = sc->sc_crsforce, error;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	if (val <= 0 || val > 255)
		return EINVAL;
	sc->sc_crsforce = val;
	if (sc->sc_b43 != NULL)
		bwn_b43_crs_apply(sc->sc_b43, (uint8_t)val);
	return 0;
}

/* Write N: dump the TX power control state (loop regs, per-path
 * PA power-detector estimate, targets); the value itself is unused. */
static int
bwn_sysctl_pwrdbg(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	static int runs;
	int error;

	node.sysctl_data = &runs;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	if (sc->sc_b43 == NULL)
		return ENXIO;
	bwn_b43_pwrdbg(sc->sc_b43);
	runs++;
	return 0;
}

static int
bwn_sysctl_ampdustats(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	static const char *const st[] = { "idle", "requested", "on",
	    "refused" };
	char buf[320];
	size_t n;

	n = snprintf(buf, sizeof(buf), "session %s seq %u, BARs %lu; ",
	    st[sc->sc_txba.state & 3], sc->sc_txba.seq, sc->sc_txba.bars);
	if (sc->sc_b43 != NULL && n < sizeof(buf))
		bwn_b43_ampdu_stats(sc->sc_b43, buf + n, sizeof(buf) - n);
	node.sysctl_data = buf;
	node.sysctl_size = strlen(buf) + 1;
	return sysctl_lookup(SYSCTLFN_CALL(&node));
}

static int
bwn_sysctl_htstats(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	struct ieee80211com *ic = &sc->sc_ic;
	unsigned long ft[4] = { 0, 0, 0, 0 };
	char buf[384];
	u_int t, n = 0;

	if (sc->sc_b43 != NULL)
		bwn_b43_rx_ft(sc->sc_b43, ft);
	for (t = 0; t < __arraycount(sc->sc_rxba); t++)
		if (sc->sc_rxba[t].active)
			n |= 1 << t;
	snprintf(buf, sizeof(buf), "assoc %s qos %d ap-mcs %02x %02x; "
	    "ba tids 0x%02x addba %lu delba %lu held %lu old %lu dup %lu "
	    "skip %lu amsdu %lu; rx ft cck %lu ofdm %lu ht %lu vht %lu "
	    "(40+ MHz %lu); bw %d ap-htop %02x; "
	    "net80211 dup %u ccmp-replay %u",
	    sc->sc_ht_assoc ? "ht" : "legacy",
	    ic->ic_bss != NULL && (ic->ic_bss->ni_flags & IEEE80211_NODE_QOS),
	    sc->sc_ap_mcs[0], sc->sc_ap_mcs[1], n, sc->sc_ba_addba,
	    sc->sc_ba_delba, sc->sc_ba_held, sc->sc_ba_old, sc->sc_ba_dup,
	    sc->sc_ba_skip, sc->sc_amsdu, ft[0], ft[1], ft[2], ft[3],
	    sc->sc_b43 != NULL ? bwn_b43_rx_wide(sc->sc_b43) : 0,
	    sc->sc_b43 != NULL ? bwn_b43_bw(sc->sc_b43) : 0, sc->sc_ap_htop1,
	    ic->ic_stats.is_rx_dup, ic->ic_stats.is_rx_ccmpreplay);
	node.sysctl_data = buf;
	node.sysctl_size = strlen(buf) + 1;
	return sysctl_lookup(SYSCTLFN_CALL(&node));
}

static int
bwn_sysctl_cryptostats(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	struct ieee80211com *ic = &sc->sc_ic;
	struct ieee80211_key *uk = ic->ic_bss != NULL ?
	    &ic->ic_bss->ni_ucastkey : NULL;
	char buf[256];

	snprintf(buf, sizeof(buf), "hwcrypto %d; ptk %s slot %d; rx hwdec "
	    "%lu undec-dropped %lu tid-replay %lu; ccmp replay %u format %u "
	    "mic %u; swfallback %u",
	    sc->sc_hwcrypto,
	    uk == NULL || IEEE80211_KEY_UNDEFINED(*uk) ? "none" :
	    (uk->wk_flags & IEEE80211_KEY_SWCRYPT) ? "sw" : "hw",
	    uk != NULL ? (int)(int16_t)uk->wk_keyix : -1,
	    sc->sc_rx_hwdec, sc->sc_rx_undec, sc->sc_rx_replay,
	    ic->ic_stats.is_rx_ccmpreplay, ic->ic_stats.is_rx_ccmpformat,
	    ic->ic_stats.is_rx_ccmpmic, ic->ic_stats.is_crypto_swfallback);
	node.sysctl_data = buf;
	node.sysctl_size = strlen(buf) + 1;
	return sysctl_lookup(SYSCTLFN_CALL(&node));
}

/* hw.bwn.prof: "path calls microseconds" per path, cumulative */
static int
bwn_sysctl_prof(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	char buf[320] = "";

	if (sc->sc_b43 != NULL)
		bwn_b43_prof(sc->sc_b43, buf, sizeof(buf), false);
	node.sysctl_data = buf;
	node.sysctl_size = strlen(buf) + 1;
	return sysctl_lookup(SYSCTLFN_CALL(&node));
}

static int
bwn_sysctl_rxmcs(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	char buf[512] = "";

	if (sc->sc_b43 != NULL)
		bwn_b43_rx_mcs(sc->sc_b43, buf, sizeof(buf));
	node.sysctl_data = buf;
	node.sysctl_size = strlen(buf) + 1;
	return sysctl_lookup(SYSCTLFN_CALL(&node));
}

/* hw.bwn.reset: write 1 to reset the chip as the TX stall watchdog does. */
static int
bwn_sysctl_reset(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	int val = 0, error;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL || val == 0)
		return error;
	return bwn_reset_request(sc);
}

/* The diagnostic hw.bwn.* nodes, under bwn_sysctl_attach()'s root. */
void
bwn_sysctl_attach_debug(struct bwn_pci_softc *sc,
    const struct sysctlnode *rnode)
{
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "reset", SYSCTL_DESCR("write 1: reset the chip now"),
	    bwn_sysctl_reset, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "b43", SYSCTL_DESCR("1: bring the core and PHY up"),
	    bwn_sysctl_b43, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READONLY,
	    CTLTYPE_STRING, "intrstats",
	    SYSCTL_DESCR("interrupt handler entries/early-exits and last "
	    "reason, mask and DMA reasons"),
	    bwn_sysctl_intrstats, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "txstrace",
	    SYSCTL_DESCR("how many TX status packages to log (default 16)"),
	    bwn_sysctl_txstrace, 0, NULL, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "pawatch",
	    SYSCTL_DESCR("watch the PA regs of the next N frames' TX"),
	    bwn_sysctl_pawatch, 0, NULL, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "pawatch_ms",
	    SYSCTL_DESCR("PA watch spin window per frame (ms, default 4)"),
	    bwn_sysctl_pawatch_ms, 0, NULL, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READONLY,
	    CTLTYPE_STRING, "pawatch_stats",
	    SYSCTL_DESCR("PA watch accumulated result"),
	    bwn_sysctl_pawatch_stats, 0, NULL, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "mcl",
	    SYSCTL_DESCR("AC TX MacTxControlLow override (-1 = built-in)"),
	    bwn_sysctl_mcl, 0, NULL, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "series",
	    SYSCTL_DESCR("series word protection OR bits 0x4/0x8 (-1 = wl-exact)"),
	    bwn_sysctl_series, 0, NULL, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "wlshm",
	    SYSCTL_DESCR("apply wl's non-default init SHM writes"),
	    bwn_sysctl_wlshm, 0, NULL, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "forcechan",
	    SYSCTL_DESCR("tune here and stay; 0 = follow net80211"),
	    bwn_sysctl_forcechan, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "only5g", SYSCTL_DESCR("scan 5 GHz channels only"),
	    bwn_sysctl_only5g, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	/* wl's bmc_init loopback argument: the BMC loops transmitted frames
	 * back into RX (tests the RX chain without RF). */
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "bmcloop",
	    SYSCTL_DESCR("BMC loopback: re-inits, TX frames return as RX"),
	    bwn_sysctl_bmcloop, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "txidx",
	    SYSCTL_DESCR("fixed TX power index; 0 = per bandwidth (90 at 20/40, "
	    "52 at 80 MHz)"),
	    bwn_sysctl_txidx, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "crsforce",
	    SYSCTL_DESCR("force crs_min_pwr (applies live; 0 = leave alone)"),
	    bwn_sysctl_crsforce, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "pwrdbg",
	    SYSCTL_DESCR("write: dump TX power control + PA detector state"),
	    bwn_sysctl_pwrdbg, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "frameoff",
	    SYSCTL_DESCR("TX frame offset in slot; 0 = default 128 (hdr 4 + txh 124)"),
	    NULL, 0, &bwn_frame_off, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "rateshift",
	    SYSCTL_DESCR("move the RateInfo[0] block in the TX header by N "
	    "bytes (-16..16), 0 = as built"),
	    NULL, 0, &bwn_rate_shift, 0, CTL_CREATE, CTL_EOL);
	{
		static const char *const pn[4] =
		    { "poke0", "poke1", "poke2", "poke3" };
		int i;

		for (i = 0; i < 4; i++)
			sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL,
			    CTLFLAG_READWRITE, CTLTYPE_INT, pn[i],
			    SYSCTL_DESCR("TX header u16 poke: (byte offset << "
			    "16) | value, -1 = unused"),
			    NULL, 0, &bwn_hdr_poke[i], 0, CTL_CREATE, CTL_EOL);
	}
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READONLY,
	    CTLTYPE_STRING, "hdrdump",
	    SYSCTL_DESCR("DMA slot head of the last TX frame, 16-bit words"),
	    NULL, 0, bwn_hdr_dump, sizeof(bwn_hdr_dump), CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "toe",
	    SYSCTL_DESCR("byte 0 of the 4-byte TX DMA prefix; 2 = wl parity "
	    "(wlc_toe_add_hdr), 0 = legacy zeros"),
	    NULL, 0, &bwn_toe_prefix, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "frameid",
	    SYSCTL_DESCR("TxFrameID layout; 1 = wl (seq << 5) | fifo with "
	    "bits 3-4/15 zero, 0 = legacy (slot << 3) | fifo (switch idle only)"),
	    NULL, 0, &bwn_frameid_wl, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "txforce",
	    SYSCTL_DESCR("write RFSEQ trigger around TX doorbell; "
	    "1 = wl commit 0x491D after, 2 = rx2tx 0x0001 after, "
	    "3 = 0x491D before AND after, 0 = off"),
	    NULL, 0, &bwn_tx_force, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "txflush",
	    SYSCTL_DESCR("wl 4360 per-frame WAR: discarded MACCTL read after "
	    "the TX doorbell (PCIe posted-write flush); 1 = wl parity, 0 = off"),
	    NULL, 0, &bwn_tx_flushread, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "wlupmask",
	    SYSCTL_DESCR("wl up-path register parity bitmask: 1 = 0xa00 bit0 "
	    "clear at up end, 2 = SHM[0x78c-0x790] = MAC, 4 = 0x24 = 0x10000, "
	    "8 = 0x688 &= 0xfff; 0 = none, 0xf = all (wl parity); "
	    "set before net80211=1"),
	    NULL, 0, &bwn_wlup_mask, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "txloop",
	    SYSCTL_DESCR("closed TX power loop; 0 = keep off (dead detector makes ucode rail PwrIdx to 0)"),
	    NULL, 0, &bwn_txpwr_loop, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "txiq5g",
	    SYSCTL_DESCR("5 GHz TX IQ compensation a (table 0x0c, all cores); "
	    "measured window -64..-256"),
	    bwn_sysctl_txiq5g, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "elnagain",
	    SYSCTL_DESCR("external LNA gain dB; 0 = synthesized no-elna board"),
	    NULL, 0, &bwn_ac_elna_gain, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "rxdbg", SYSCTL_DESCR("1: log every received frame"),
	    bwn_sysctl_rxdbg, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READONLY,
	    CTLTYPE_STRING, "txratestate",
	    SYSCTL_DESCR("the rate ladder and its counters"),
	    bwn_sysctl_txratestate, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "txmcs",
	    SYSCTL_DESCR("HT TX: -1 legacy, 0-15 pin MCS, 16 adapt MCS 0-7, "
	    "17 adapt incl. 12-15, 32+n pin VHT MCS n (aggregates), 48+n "
	    "the same with two streams"),
	    bwn_sysctl_htknob, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "txop",
	    SYSCTL_DESCR("TX burst TXOP in us (EDCF, SIFS-spaced frames); "
	    "0 = plain DCF"),
	    bwn_sysctl_htknob, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READONLY,
	    CTLTYPE_STRING, "cryptostats",
	    SYSCTL_DESCR("hardware CCMP counters"),
	    bwn_sysctl_cryptostats, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "vhtmax",
	    SYSCTL_DESCR("highest VHT TX MCS (8/9 fail on this board so far)"),
	    bwn_sysctl_htknob, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "htrungs",
	    SYSCTL_DESCR("1: HT40 MCS 0-7 under the VHT80 ladder (next association)"),
	    NULL, 0, &bwn_htrungs, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "vhtnss",
	    SYSCTL_DESCR("VHT TX streams: 2 adds two-stream MCSs to the ladder"),
	    bwn_sysctl_htknob, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "vhttx",
	    SYSCTL_DESCR("1: VHT rates for aggregated TX when associated as "
	    "VHT on a 40/80 MHz channel"),
	    bwn_sysctl_htknob, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READONLY,
	    CTLTYPE_STRING, "prof",
	    SYSCTL_DESCR("cumulative calls and microseconds per path (intr, "
	    "rx, txs, if_start, encap, queue)"),
	    bwn_sysctl_prof, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READONLY,
	    CTLTYPE_STRING, "rxmcs",
	    SYSCTL_DESCR("HT RX frames by bandwidth and MCS; unicast data "
	    "received with the Retry bit"),
	    bwn_sysctl_rxmcs, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READONLY,
	    CTLTYPE_STRING, "ampdustats",
	    SYSCTL_DESCR("TX A-MPDU session and counters"),
	    bwn_sysctl_ampdustats, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "aggmclclr",
	    SYSCTL_DESCR("MacTxControlLow bits cleared on aggregated frames"),
	    NULL, 0, &bwn_agg_mcl_clr, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "aggmclset",
	    SYSCTL_DESCR("MacTxControlLow bits set on aggregated frames"),
	    NULL, 0, &bwn_agg_mcl_set, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "aggmpdumax",
	    SYSCTL_DESCR("MPDUs per aggregate (header cache field)"),
	    NULL, 0, &bwn_agg_mpdumax, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "aggretries",
	    SYSCTL_DESCR("retransmits of an unacked aggregated MPDU"),
	    NULL, 0, &bwn_agg_retries, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "tx40",
	    SYSCTL_DESCR("1: HT frames 40 MHz wide on a 40 MHz channel"),
	    NULL, 0, &bwn_tx40, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "sgi",
	    SYSCTL_DESCR("1: short GI on TX where the AP supports it"),
	    NULL, 0, &bwn_sgi, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READONLY,
	    CTLTYPE_INT, "sgi_ap",
	    SYSCTL_DESCR("the AP's SGI: 1 HT-20, 2 HT-40, 4 VHT-80"),
	    NULL, 0, &bwn_tx_sgi_ap, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "aggtrace",
	    SYSCTL_DESCR("aggregate TX statuses to log to dmesg"),
	    NULL, 0, &bwn_agg_trace, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READONLY,
	    CTLTYPE_STRING, "htstats",
	    SYSCTL_DESCR("802.11n state: HT association, block-ack sessions, "
	    "reorder and RX frame-type counters"),
	    bwn_sysctl_htstats, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
}
