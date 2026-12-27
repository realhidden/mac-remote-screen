/*	$NetBSD$	*/

/*
 * bwn_rate.c -- TX rate control for bwn(4): the rate ladder, its
 * feedback from TX status, and the data and management rates.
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

int	bwn_htrungs;	/* hw.bwn.htrungs: HT40 rungs under VHT80 */

/*
 * Rates, in b43's units of 500 kb/s. Management frames go at the band's
 * lowest rate: 1 Mb/s CCK does not exist on 5 GHz, and a frame queued at
 * it never leaves the hardware. Data without a ladder: the fastest BSS
 * rate up to 24 Mb/s (see bwn_data_rate()).
 */
#define BWN_MGMT_RATE_2G	2	/* 1 Mb/s, CCK, 2.4 GHz only */
#define BWN_MGMT_RATE_5G	12	/* 6 Mb/s, OFDM, lowest in 5 GHz */
#define BWN_MAX_RATE		48

int
bwn_mgmt_rate(struct bwn_pci_softc *sc)
{
	return sc->sc_curband5 ? BWN_MGMT_RATE_5G : BWN_MGMT_RATE_2G;
}

/*
 * The 802.11a OFDM rates, in b43's units, ascending. This is
 * ieee80211_std_rateset_11a numerically, but written out because the
 * b43-side constants are Linux-ABI types and do not belong on this side
 * of bwn_b43.h.
 */
static const uint8_t bwn_rate_11a[8] = {
	12,	/* 6 Mb/s */
	18,	/* 9 */
	24,	/* 12 */
	36,	/* 18 */
	48,	/* 24 */
	72,	/* 36 */
	96,	/* 48 */
	108,	/* 54 */
};

/*
 * The ladder's start (24 Mb/s, the fixed choice) and floor (6 Mb/s, a
 * mandatory rate, so a dying link ends where the AP must still answer).
 */
#define BWN_RATE_START		48
#define BWN_RATE_FLOOR		12

/*
 * Adaptation thresholds, counted in data frames, not time. A window is
 * BWN_RATE_WINDOW frames: down one step at 1.5 tries/frame or worse, up
 * after BWN_RATE_UP_OK clean windows (1.19 tries/frame or better), doubled
 * per penalty step. After a change no decision is taken for the quiet
 * count of frames. See docs/driver.md, "Rate control".
 */
#define BWN_RATE_WINDOW		48
#define BWN_RATE_DOWN_AVG	24	/* 1.5 tries per frame, x16 */
#define BWN_RATE_UP_AVG		19	/* 1.19 tries per frame, x16 */
#define BWN_RATE_UP_OK		2
#define BWN_RATE_QUIET_UP	32
#define BWN_RATE_QUIET_DOWN	16
#define BWN_RATE_PENALTY_MAX	3

/*
 * A ladder entry's bitrate in 500 kb/s units (HT: 20 MHz, VHT: 80 MHz,
 * long GI; only the order matters within a ladder).
 */
static u_int
bwn_rate_phy(uint8_t r)
{
	static const uint8_t ht[8] = { 13, 26, 39, 52, 78, 104, 117, 130 };
	static const uint16_t vht80[10] = { 58, 117, 175, 234, 351, 468, 526,
	    585, 702, 780 };

	if (BWN_RATE_IS_VHT(r))
		return vht80[(r & BWN_RATE_VHT_MCS) % 10] *
		    ((r & BWN_RATE_VHT_NSS2) ? 2 : 1);
	if (r & BWN_RATE_HT)
		return ht[r & 7] * (((r & BWN_RATE_HT_MCS) >> 3) + 1);
	return r;
}

static void
bwn_rate_upneed(struct bwn_pci_softc *sc)
{

	sc->sc_rate_upneed = BWN_RATE_UP_OK << sc->sc_rate_penalty;
}

/*
 * Forget the ladder and start again at BWN_RATE_START. Called at attach
 * and on every association, because the ladder is built from the rates
 * the BSS we are associated with advertised, and those change.
 */
void
bwn_rate_reset(struct bwn_pci_softc *sc)
{
	unsigned int i;

	sc->sc_rate_wn = 0;
	sc->sc_rate_wsum = 0;
	sc->sc_rate_good = 0;
	sc->sc_rate_penalty = 0;
	bwn_rate_upneed(sc);
	sc->sc_rate_quiet = 0;
	sc->sc_rate_up = 0;
	sc->sc_rate_down = 0;
	/*
	 * Start at the highest entry not faster than BWN_RATE_START (the
	 * fixed choice), or the lowest one if all are faster.
	 */
	sc->sc_rate_idx = 0;
	for (i = 0; i < sc->sc_rate_nrates; i++) {
		if (bwn_rate_phy(sc->sc_rate_rates[i]) > BWN_RATE_START)
			break;
		sc->sc_rate_idx = (uint8_t)i;
	}
	/*
	 * Keep the ladder but mark it stale: the next data frame rebuilds it
	 * from whichever node is current.
	 */
	sc->sc_rate_valid = false;
}

/*
 * Build the ladder (VHT MCSs, HT MCSs, or the 802.11a OFDM rates) from what
 * the AP advertised, ascending, remembering each entry's index in
 * ni_rates[] for ni_txrate. Returns false when fewer than two rates
 * survive; the caller then uses the fixed choice.
 */
static bool
bwn_rate_build(struct bwn_pci_softc *sc, struct ieee80211_node *ni)
{
	const struct ieee80211_rateset *rs = &ni->ni_rates;
	unsigned int n = 0, i, j, k;
	int r;

	sc->sc_rate_11g = false;
	/*
	 * VHT TX (hw.bwn.vhttx): associated as VHT on a 40/80 MHz tune, MCS
	 * 0 up to what the AP receives. A-MPDU frames only; if_start turns
	 * the rest into the HT MCS of the same index (at most 7). With
	 * hw.bwn.htrungs and hw.bwn.tx40 on an 80 MHz channel, HT40 MCS 0-7
	 * form the bottom of the ladder and VHT starts above HT40 MCS 7
	 * (see docs/driver.md, "Rate control").
	 */
	if (BWN_VHT_TX(sc) && sc->sc_vhttx && sc->sc_b43 != NULL &&
	    bwn_b43_bw(sc->sc_b43) >= 40 &&
	    sc->sc_txmcs >= BWN_TXMCS_ADAPT && !BWN_TXMCS_PINNED_VHT(sc)) {
		/* HT40 MCS 7 in the VHT80 table's units (500 kb/s) */
		u_int floor = 0;

		for (i = 0; bwn_htrungs && bwn_tx40 &&
		    bwn_b43_bw(sc->sc_b43) >= 80 && i < 8 &&
		    n < BWN_RATE_LADDER; i++) {
			if (!(sc->sc_ap_mcs[0] & (1 << i)))
				continue;
			sc->sc_rate_rates[n] = BWN_RATE_HT | i;
			sc->sc_rate_ridx[n] = rs->rs_nrates > 0 ?
			    rs->rs_nrates - 1 : 0;
			n++;
			floor = 270;
		}
		for (i = 0; i <= MIN(sc->sc_ap_vhtmax, sc->sc_vhtmax) &&
		    n < BWN_RATE_LADDER; i++) {
			r = BWN_RATE_HT | BWN_RATE_VHT | i;
			if (bwn_rate_phy(r) <= floor)
				continue;
			sc->sc_rate_rates[n] = r;
			sc->sc_rate_ridx[n] = rs->rs_nrates > 0 ?
			    rs->rs_nrates - 1 : 0;
			n++;
		}
		/* hw.bwn.vhtnss 2: then the two-stream MCSs faster than the
		 * top one-stream rung (MCS 4-7 above one-stream MCS 7) */
		for (i = 0; sc->sc_vhtnss >= 2 && n > 0 &&
		    i <= MIN(sc->sc_ap_vhtmax2, sc->sc_vhtmax) &&
		    sc->sc_ap_vhtmax2 != 0 && n < BWN_RATE_LADDER; i++) {
			r = BWN_RATE_HT | BWN_RATE_VHT | BWN_RATE_VHT_NSS2 | i;
			if (bwn_rate_phy(r) <=
			    bwn_rate_phy(sc->sc_rate_rates[n - 1]))
				continue;
			sc->sc_rate_rates[n] = r;
			sc->sc_rate_ridx[n] = sc->sc_rate_ridx[n - 1];
			n++;
		}
		sc->sc_rate_nrates = n > 1 ? (uint8_t)n : 0;
		bwn_rate_reset(sc);
		sc->sc_rate_valid = true;
		return sc->sc_rate_nrates != 0;
	}
	/*
	 * HT TX: the MCSs the AP receives, in rate order - one stream, then
	 * (BWN_TXMCS_ADAPT2) the two-stream 12-15, which are all faster
	 * than MCS 7.
	 */
	if (BWN_HT_TX(sc) && sc->sc_txmcs >= BWN_TXMCS_ADAPT &&
	    !BWN_TXMCS_PINNED_VHT(sc)) {
		for (i = 0; i < 16 && n < BWN_RATE_LADDER; i++) {
			if (i >= 8 && (sc->sc_txmcs < BWN_TXMCS_ADAPT2 || i < 12))
				continue;
			if (!(sc->sc_ap_mcs[i >> 3] & (1 << (i & 7))))
				continue;
			sc->sc_rate_rates[n] = BWN_RATE_HT | i;
			sc->sc_rate_ridx[n] = rs->rs_nrates > 0 ?
			    rs->rs_nrates - 1 : 0;
			n++;
		}
		sc->sc_rate_nrates = n > 1 ? (uint8_t)n : 0;
		bwn_rate_reset(sc);
		sc->sc_rate_valid = true;
		return sc->sc_rate_nrates != 0;
	}

	for (i = 0; i < rs->rs_nrates; i++) {
		r = rs->rs_rates[i] & IEEE80211_RATE_VAL;
		/*
		 * Membership of the 802.11a table, not a range test: CCK (up
		 * to 22) and OFDM (from 12) overlap in these units. It also
		 * keeps out anything the legacy TX header cannot encode.
		 */
		for (j = 0; j < __arraycount(bwn_rate_11a); j++)
			if ((int)bwn_rate_11a[j] == r)
				break;
		if (j == __arraycount(bwn_rate_11a))
			continue;
		for (j = 0; j < n; j++)
			if ((int)sc->sc_rate_rates[j] == r)
				break;
		if (j < n)
			continue;		/* already in the ladder */
		if (n == BWN_RATE_LADDER)
			break;
		/* insert in ascending order: a step is then one index */
		for (j = 0; j < n && (int)sc->sc_rate_rates[j] < r; j++)
			;
		for (k = n; k > j; k--) {
			sc->sc_rate_rates[k] = sc->sc_rate_rates[k - 1];
			sc->sc_rate_ridx[k] = sc->sc_rate_ridx[k - 1];
		}
		sc->sc_rate_rates[j] = (uint8_t)r;
		sc->sc_rate_ridx[j] = (uint8_t)i;
		n++;
	}
	sc->sc_rate_nrates = n > 1 ? (uint8_t)n : 0;
	bwn_rate_reset(sc);
	/* these go by air time (bwn_rate11g.h) */
	CTASSERT(__arraycount(bwn_rate_11a) == BWN_11G_N);
	sc->sc_11g.n = (uint8_t)n;
	memcpy(sc->sc_11g.rate, sc->sc_rate_rates, n);
	bwn_11g_reset(&sc->sc_11g, BWN_RATE_START);
	sc->sc_rate_11g = true;
	sc->sc_rate_valid = true;
	return sc->sc_rate_nrates != 0;
}

/* Is there a ladder to adapt over right now? */
static bool
bwn_rate_usable(const struct bwn_pci_softc *sc)
{

	return sc->sc_rate_valid && sc->sc_rate_nrates > 1;
}

/*
 * One completed unicast data frame's feedback. `rate` is the rate it went
 * out at: frames queued before a rate change complete after it, and those
 * are ignored rather than counted against the new rate.
 */
void
bwn_rate_feedback(struct bwn_pci_softc *sc, int rate, bool acked, int attempts)
{
	unsigned int idx, avg;

	if (!bwn_rate_usable(sc))
		return;
	idx = sc->sc_rate_idx;
	if (sc->sc_rate_11g) {
		bwn_11g_done(&sc->sc_11g, rate,
		    !acked || attempts > 8 ? 8 : MAX(attempts, 1));
		sc->sc_rate_up += sc->sc_11g.idx > idx;
		sc->sc_rate_down += sc->sc_11g.idx < idx;
		sc->sc_rate_idx = sc->sc_11g.idx;
		return;
	}
	if (idx >= sc->sc_rate_nrates || rate != sc->sc_rate_rates[idx])
		return;
	sc->sc_rate_fb_match++;

	/*
	 * Judge the rate by tries per frame, not by whether a frame got
	 * through: the MAC retries a frame up to seven times, so a rate
	 * that loses a third of its tries still delivers nearly every frame
	 * (and is several times slower than the next rate down). A frame
	 * that never got an acknowledgement counts as the full eight.
	 */
	if (!acked || attempts > 8)
		attempts = 8;
	else if (attempts < 1)
		attempts = 1;
	sc->sc_rate_wsum += attempts;
	sc->sc_rate_wn++;

	/*
	 * The quiet window after a change: frames are counted into the next
	 * window but no decision is taken until it has run out. It is longer
	 * than the TX ring, so a change is never judged by frames that were
	 * already in the hardware when it was made, and two changes are
	 * never closer together than the window. Failures still count: a
	 * rate that loses its frames goes down at once (below) instead of
	 * waiting out a window that, with the sender backed off, could take
	 * minutes to pass.
	 */
	if (sc->sc_rate_quiet > 0) {
		sc->sc_rate_quiet--;
		if (sc->sc_rate_wsum * 16 < BWN_RATE_DOWN_AVG * BWN_RATE_WINDOW)
			return;
		sc->sc_rate_quiet = 0;
	}
	/*
	 * Decide early once the window can only end in a step down: its tries
	 * already exceed what BWN_RATE_DOWN_AVG allows for a whole window. A
	 * rate that loses long frames (small ones still get through) would
	 * otherwise stay while the sender backs off and the window never
	 * fills: TCP uploads stall at the top of the ladder.
	 */
	if (sc->sc_rate_wn < BWN_RATE_WINDOW &&
	    sc->sc_rate_wsum * 16 < BWN_RATE_DOWN_AVG * BWN_RATE_WINDOW)
		return;

	avg = sc->sc_rate_wsum * 16 / sc->sc_rate_wn;	/* tries/frame * 16 */
	sc->sc_rate_wn = 0;
	sc->sc_rate_wsum = 0;

	if (avg >= BWN_RATE_DOWN_AVG) {
		/*
		 * Too many retries. At the floor there is nowhere lower to
		 * go - 6 Mb/s is in the 802.11 mandatory rate set - so stay.
		 */
		sc->sc_rate_good = 0;
		if (idx == 0 ||
		    bwn_rate_phy(sc->sc_rate_rates[idx]) <= BWN_RATE_FLOOR)
			return;
		idx--;
		sc->sc_rate_down++;
		/* Climbing back into a rate that just failed takes longer. */
		if (sc->sc_rate_penalty < BWN_RATE_PENALTY_MAX) {
			sc->sc_rate_penalty++;
			bwn_rate_upneed(sc);
		}
		sc->sc_rate_quiet = BWN_RATE_QUIET_DOWN;
	} else if (avg <= BWN_RATE_UP_AVG) {
		if (++sc->sc_rate_good < sc->sc_rate_upneed)
			return;
		sc->sc_rate_good = 0;
		if (idx + 1 >= sc->sc_rate_nrates)
			return;			/* at the top of the ladder */
		idx++;
		sc->sc_rate_up++;
		/*
		 * The rate we just left was clean for a whole run of
		 * windows, so the AP can reach it: one step less penalty.
		 */
		if (sc->sc_rate_penalty > 0) {
			sc->sc_rate_penalty--;
			bwn_rate_upneed(sc);
		}
		sc->sc_rate_quiet = BWN_RATE_QUIET_UP;
	} else {
		sc->sc_rate_good = 0;		/* in between: stay, no credit */
		return;
	}

	sc->sc_rate_idx = (uint8_t)idx;
}

/*
 * The rate for the next data frame, in b43's units: a pinned HT/VHT MCS or
 * hw.bwn.txrate, else the ladder, else the fixed choice (the fastest BSS
 * rate up to 24 Mb/s, CCK skipped on 5 GHz).
 */
int
bwn_data_rate(struct bwn_pci_softc *sc, struct ieee80211_node *ni, int len)
{
	const struct ieee80211_rateset *rs = &ni->ni_rates;
	int i, best = -1, r;

	/*
	 * The ladder and hw.bwn.txrate apply on both bands: the OFDM rates
	 * are the same 802.11a/g set, and CCK is never part of the ladder.
	 */
	if (sc->sc_rate_force > 0)
		return sc->sc_rate_force;
	if (BWN_HT_TX(sc) && sc->sc_txmcs >= 0 &&
	    sc->sc_txmcs < BWN_TXMCS_ADAPT)
		return BWN_RATE_HT | sc->sc_txmcs;
	if (BWN_VHT_TX(sc) && BWN_TXMCS_PINNED_VHT(sc))
		return sc->sc_txmcs >= BWN_TXMCS_VHT2 && sc->sc_ap_vhtmax2 ?
		    BWN_RATE_HT | BWN_RATE_VHT | BWN_RATE_VHT_NSS2 |
		    MIN(sc->sc_txmcs - BWN_TXMCS_VHT2, sc->sc_ap_vhtmax2) :
		    BWN_RATE_HT | BWN_RATE_VHT |
		    MIN((sc->sc_txmcs - BWN_TXMCS_VHT) & 15, sc->sc_ap_vhtmax);
	/* (a pin is for experiments: it ignores hw.bwn.vhtmax) */
	if (sc->sc_rate_force == 0) {
		if (!sc->sc_rate_valid)
			(void)bwn_rate_build(sc, ni);
		if (bwn_rate_usable(sc)) {
			ni->ni_txrate = sc->sc_rate_ridx[sc->sc_rate_idx];
			return sc->sc_rate_rates[sc->sc_rate_11g ?
			    bwn_11g_pick(&sc->sc_11g, len) : sc->sc_rate_idx];
		}
	}

	for (i = 0; i < rs->rs_nrates; i++) {
		r = rs->rs_rates[i] & IEEE80211_RATE_VAL;
		/* CCK rates do not exist in 5 GHz; skip them there. */
		if (sc->sc_curband5 && r <= 22)
			continue;
		if (r <= BWN_MAX_RATE && (best < 0 ||
		    r > (rs->rs_rates[best] & IEEE80211_RATE_VAL)))
			best = i;
	}
	if (best < 0)
		return bwn_mgmt_rate(sc);
	ni->ni_txrate = best;
	return rs->rs_rates[best] & IEEE80211_RATE_VAL;
}

/* hw.bwn.txrate: 0 adapt, -1 fixed choice, n > 0 pin at n/2 Mb/s. */
int
bwn_sysctl_txrate(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	unsigned int i;
	int val = sc->sc_rate_force, error, s;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	/*
	 * Only 802.11a OFDM rates are accepted, anything else is refused
	 * rather than clamped. The value is kept whatever the band.
	 */
	if (val > 0) {
		for (i = 0; i < __arraycount(bwn_rate_11a); i++)
			if (bwn_rate_11a[i] == val)
				break;
		if (i == __arraycount(bwn_rate_11a)) {
			aprint_error_dev(sc->sc_dev, "txrate: %d is not an "
			    "802.11a OFDM rate\n", val);
			return EINVAL;
		}
	}
	/*
	 * The other writers of this state are the TX completion path and
	 * if_start; splnet() keeps out of their way. The reads in
	 * bwn_sysctl_txratestate() are a diagnostic string and take no lock.
	 */
	s = splnet();
	sc->sc_rate_force = val;
	/* a pinned rate, or adaptation off, starts the ladder over */
	bwn_rate_reset(sc);
	splx(s);
	return 0;
}

#ifdef BWN_DEBUG
/* Where the ladder is, and what it thinks. Read-only. */
int
bwn_sysctl_txratestate(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	char buf[320];
	int i, n = 0;

	if (sc->sc_ht_assoc && sc->sc_txmcs >= 0 &&
	    sc->sc_txmcs < BWN_TXMCS_ADAPT)
		snprintf(buf, sizeof(buf), "pinned at MCS %d", sc->sc_txmcs);
	else if (sc->sc_vht_assoc && BWN_TXMCS_PINNED_VHT(sc))
		snprintf(buf, sizeof(buf), "pinned at VHT MCS %d, %d stream(s)",
		    (sc->sc_txmcs - BWN_TXMCS_VHT) & 15,
		    sc->sc_txmcs >= BWN_TXMCS_VHT2 ? 2 : 1);
	else if (sc->sc_rate_force > 0)
		snprintf(buf, sizeof(buf), "pinned at %d (%d%s Mb/s)",
		    sc->sc_rate_force, sc->sc_rate_force / 2,
		    (sc->sc_rate_force & 1) ? ".5" : "");
	else if (sc->sc_rate_force < 0)
		snprintf(buf, sizeof(buf),
		    "off (fixed rate, as before rate control)");
	else if (!bwn_rate_usable(sc))
		snprintf(buf, sizeof(buf), "no ladder (fixed rate)");
	else {
		for (i = 0; i < sc->sc_rate_nrates; i++) {
			/* no floating point in the kernel: 500 kb/s units by hand */
			uint8_t rt = sc->sc_rate_rates[i];
			int w = BWN_RATE_IS_VHT(rt) ?
			    snprintf(buf + n, sizeof(buf) - n, "%s%sv%d%s",
			    i > 0 ? " " : "",
			    i == (int)sc->sc_rate_idx ? "*" : "",
			    rt & BWN_RATE_VHT_MCS,
			    (rt & BWN_RATE_VHT_NSS2) ? "x2" : "") :
			    (rt & BWN_RATE_HT) ?
			    snprintf(buf + n, sizeof(buf) - n, "%s%sm%d",
			    i > 0 ? " " : "",
			    i == (int)sc->sc_rate_idx ? "*" : "",
			    rt & BWN_RATE_HT_MCS) :
			    snprintf(buf + n, sizeof(buf) - n, "%s%s%d%s",
			    i > 0 ? " " : "",
			    i == (int)sc->sc_rate_idx ? "*" : "",
			    rt / 2, (rt & 1) ? ".5" : "");

			if (w < 0 || n + w >= (int)sizeof(buf))
				break;
			n += w;
		}
		snprintf(buf + n, sizeof(buf) - n,
		    " Mb/s; window %u/%u frames, %u tries; good %u/%u quiet %u "
		    "penalty %u; %lu up, %lu down; fb %lu rate %lu match %lu rcq %lu",
		    sc->sc_rate_wn, (unsigned int)BWN_RATE_WINDOW,
		    sc->sc_rate_wsum, sc->sc_rate_good, sc->sc_rate_upneed,
		    sc->sc_rate_quiet, sc->sc_rate_penalty, sc->sc_rate_up,
		    sc->sc_rate_down, sc->sc_rate_fb_done, sc->sc_rate_fb_rate,
		    sc->sc_rate_fb_match, sc->sc_b43 != NULL ?
		    bwn_b43_tx_rc_queued(sc->sc_b43) : 0UL);
	}
	node.sysctl_data = buf;
	node.sysctl_size = strlen(buf) + 1;
	return sysctl_lookup(SYSCTLFN_CALL(&node));
}
#endif /* BWN_DEBUG */
