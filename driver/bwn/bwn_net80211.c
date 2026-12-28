/*	$NetBSD$	*/

/*
 * bwn_net80211.c -- the net80211 side of bwn(4): interface attach, the
 * state machine and scanning, RX hand-off, the TX path, ioctl and the
 * production hw.bwn sysctls.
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
 * The net80211 interface, on the old (ic_ifp) stack this tree carries. Order
 * and shape follow if_iwi.c: rates and channels, if_initialize,
 * ieee80211_ifattach, percpuq, if_register, then hook overrides and media.
 */
int
bwn_attach_net80211(struct bwn_pci_softc *sc)
{
	struct ieee80211com *ic = &sc->sc_ic;
	struct ifnet *ifp = &sc->sc_if;
	int ch;

	if (sc->sc_attached)
		return 0;

	ic->ic_ifp = ifp;
	ic->ic_phytype = IEEE80211_T_OFDM;
	ic->ic_opmode = IEEE80211_M_STA;
	ic->ic_state = IEEE80211_S_INIT;
	ic->ic_caps = IEEE80211_C_MONITOR | IEEE80211_C_SHPREAMBLE |
	    IEEE80211_C_SHSLOT | IEEE80211_C_WPA;
#ifdef IEEE80211_FEXT_LINKKEY
	/* a WPA link comes up at the pairwise key (bwn_key_set), not at RUN */
	ic->ic_flags_ext |= IEEE80211_FEXT_LINKKEY;
#endif

	/*
	 * Channels: both bands, the band following the channel. Channel 12 is
	 * left out; the 5 GHz DFS channels are listed. net80211 channels are
	 * 20 MHz, wider operation is the driver's (hw.bwn.bw).
	 * See docs/driver.md, "Channels".
	 */
	static const int chans_2g[] = {
		 1,  2,  3,  4,  5,  6,  7,  8,  9, 10, 11, 13, 14,
		/* AC-PHY 5 GHz tuning: UNII-1 and UNII-3 (no DFS) */
		36, 40, 44, 48, 149, 153, 157, 161, 165,
	};
	static const int chans_all[] = {
		 1,  2,  3,  4,  5,  6,  7,  8,  9, 10, 11, 13, 14,
		36, 40, 44, 48,
		52, 56, 60, 64,
		100, 104, 108, 112, 116, 120, 124, 128, 132, 136, 140, 144,
	       149, 153, 157, 161, 165,
	};
	/* The 4360 gets only the 5 GHz channels its AC-PHY tuning covers. */
	const int *chans;
	int nchans;

	if ((sc->sc_chipid & 0xffff) == 0x4360) {
		chans = chans_2g;
		nchans = __arraycount(chans_2g);
	} else {
		chans = chans_all;
		nchans = __arraycount(chans_all);
	}
	ic->ic_sup_rates[IEEE80211_MODE_11B] = ieee80211_std_rateset_11b;
	ic->ic_sup_rates[IEEE80211_MODE_11G] = ieee80211_std_rateset_11g;
	ic->ic_sup_rates[IEEE80211_MODE_11A] = ieee80211_std_rateset_11a;
	for (ch = 0; ch < nchans; ch++) {
		int c = chans[ch];

		if (c <= 14) {
			ic->ic_channels[c].ic_flags =
			    IEEE80211_CHAN_CCK | IEEE80211_CHAN_OFDM |
			    IEEE80211_CHAN_DYN | IEEE80211_CHAN_2GHZ;
		} else {
			/*
			 * IEEE80211_CHAN_DFS is informational: this net80211
			 * never reads it, so nothing does a CAC before
			 * transmitting. See bwn_b43_set_channel().
			 */
			ic->ic_channels[c].ic_flags =
			    IEEE80211_CHAN_OFDM | IEEE80211_CHAN_5GHZ |
			    (c >= 52 && c <= 144 ? IEEE80211_CHAN_DFS : 0);
		}
		ic->ic_channels[c].ic_freq =
		    ieee80211_ieee2mhz(c, ic->ic_channels[c].ic_flags);
	}

	if (bwn_sprom_read(sc) == 0) {
		memcpy(ic->ic_myaddr, sc->sc_macaddr, ETHER_ADDR_LEN);
	} else {
		/* No SPROM: a locally administered placeholder. */
		memset(ic->ic_myaddr, 0, ETHER_ADDR_LEN);
		ic->ic_myaddr[0] = 0x02;
	}

	ifp->if_softc = sc;
	ifp->if_flags = IFF_BROADCAST | IFF_SIMPLEX | IFF_MULTICAST;
	ifp->if_init = bwn_if_init;
	ifp->if_stop = bwn_if_stop;
	ifp->if_ioctl = bwn_if_ioctl;
	ifp->if_start = bwn_if_start;
	IFQ_SET_READY(&ifp->if_snd);
	memcpy(ifp->if_xname, device_xname(sc->sc_dev), IFNAMSIZ);

	BWN_TRACE(sc, "net80211: if_initialize\n");
	if_initialize(ifp);
	BWN_TRACE(sc, "net80211: ieee80211_ifattach\n");
	ieee80211_ifattach(ic);
	ic->ic_wme.wme_update = bwn_wme_update;	/* never NULL: see there */
	/* after ifattach, which installs net80211's defaults (crypto.c:182) */
	ic->ic_crypto.cs_key_alloc = bwn_key_alloc;
	ic->ic_crypto.cs_key_delete = bwn_key_delete;
	ic->ic_crypto.cs_key_set = bwn_key_set;
	ic->ic_crypto.cs_key_update_begin = bwn_key_update;
	ic->ic_crypto.cs_key_update_end = bwn_key_update;
	if (sc->sc_hwcrypto)
		ic->ic_caps |= IEEE80211_C_AES_CCM;
	bwn_wme_apply(sc);	/* the hw.bwn.wme/ht defaults */
	ifp->if_percpuq = if_percpuq_create(ifp);
	if_deferred_start_init(ifp, NULL);
	BWN_TRACE(sc, "net80211: if_register\n");
	if_register(ifp);

	sc->sc_newstate = ic->ic_newstate;
	ic->ic_newstate = bwn_newstate;
	ieee80211_media_init(ic, ieee80211_media_change, ieee80211_media_status);
	ieee80211_announce(ic);
	BWN_TRACE(sc, "net80211: attached\n");

	sc->sc_attached = true;
	return 0;
}

/* One frame to net80211, from the b43 softint (kernel lock, softnet). */
void
bwn_rx_deliver(struct bwn_pci_softc *sc, struct mbuf *m, int rssi)
{
	struct ieee80211com *ic = &sc->sc_ic;
	struct ieee80211_frame *wh;
	struct ieee80211_node *ni;

	m_set_rcvif(m, &sc->sc_if);
	wh = mtod(m, struct ieee80211_frame *);
	if (IEEE80211_IS_MULTICAST(wh->i_addr1))
		sc->sc_rx_mcast_up++;
	if (bwn_rx_replay(sc, m))
		return;
	/* raw 802.11 to bpf (tcpdump -y IEEE802_11) */
	bpf_mtap3(ic->ic_rawbpf, m, BPF_D_IN);
	ni = ieee80211_find_rxnode(ic, (struct ieee80211_frame_min *)wh);
	/* net80211 wants a positive strength; report dBm above -100 */
	ieee80211_input(ic, m, ni, MAX(rssi + 100, 0), 0);
	ieee80211_free_node(ni);
}

/* ---- 802.11n: HT capability, RX A-MPDU (ADDBA + reorder) ---- */

/*
 * A received frame from the b43 side, FCS stripped, from its softint
 * (kernel lock, IPL_SOFTNET; the hardware interrupt is MPSAFE). Before the
 * interface exists, log the first few so reception can be checked on its
 * own; afterwards it is net80211's.
 */
void
bwn_b43_rx(void *cookie, struct mbuf *m, int rssi, int chan, int flags)
{
	struct bwn_pci_softc *sc = cookie;
	struct ieee80211com *ic = &sc->sc_ic;
	struct ieee80211_frame *wh;

	/*
	 * Log the first 16 frames, and every frame while sc_rxdbg is set,
	 * before net80211 sees them: this tells a radio that hears nothing
	 * from frames net80211 throws away.
	 */
	if (m->m_len >= (int)sizeof(*wh) &&
	    (sc->sc_rxlog < 16 || sc->sc_rxdbg)) {
		char ssid[IEEE80211_NWID_LEN + 1] = "";
		uint8_t type, subtype;

		wh = mtod(m, struct ieee80211_frame *);
		type = wh->i_fc[0] & IEEE80211_FC0_TYPE_MASK;
		subtype = wh->i_fc[0] & IEEE80211_FC0_SUBTYPE_MASK;
		/* beacon body: timestamp 8, interval 2, capinfo 2, then IEs */
		if (type == IEEE80211_FC0_TYPE_MGT &&
		    subtype == IEEE80211_FC0_SUBTYPE_BEACON &&
		    m->m_len >= (int)sizeof(*wh) + 14) {
			const uint8_t *ie = (const uint8_t *)(wh + 1) + 12;
			if (ie[0] == IEEE80211_ELEMID_SSID &&
			    ie[1] <= IEEE80211_NWID_LEN &&
			    m->m_len >= (int)sizeof(*wh) + 14 + ie[1]) {
				memcpy(ssid, ie + 2, ie[1]);
				ssid[ie[1]] = '\0';
			}
		}
		BWN_DPRINTF(sc->sc_dev, "rx: type %u/%u from %s rssi %d "
		    "ch %d len %d%s%s\n", type >> 2, subtype >> 4,
		    ether_sprintf(wh->i_addr2), rssi, chan, m->m_pkthdr.len,
		    ssid[0] ? " ssid " : "", ssid);
		sc->sc_rxlog++;
	}

	if (sc->sc_attached && (sc->sc_if.if_flags & IFF_RUNNING)) {
		wh = mtod(m, struct ieee80211_frame *);
		/* hardware CCMP: header and MIC stay in, ccmp_decap checks
		 * the PN and strips both; a protected frame the MAC left
		 * alone under a hardware key is dropped (wl does the same) */
		if (m->m_len >= (int)sizeof(*wh) &&
		    (wh->i_fc[1] & IEEE80211_FC1_WEP) &&
		    !(flags & BWN_RXF_DECRYPTED) && bwn_rx_key_is_hw(sc, m)) {
			sc->sc_rx_undec++;
			m_freem(m);
			return;
		}
		if (flags & BWN_RXF_DECRYPTED)
			sc->sc_rx_hwdec++;
		if (m->m_len >= (int)sizeof(*wh) &&
		    ((wh->i_fc[0] & ~IEEE80211_FC0_VERSION_MASK) ==
		    (IEEE80211_FC0_TYPE_MGT | IEEE80211_FC0_SUBTYPE_BEACON) ||
		    (wh->i_fc[0] & ~IEEE80211_FC0_VERSION_MASK) ==
		    (IEEE80211_FC0_TYPE_MGT | IEEE80211_FC0_SUBTYPE_PROBE_RESP)))
			bwn_bcn_htop(sc, m);
		if (m->m_len >= (int)sizeof(*wh) &&
		    (wh->i_fc[0] & IEEE80211_FC0_TYPE_MASK) ==
		    IEEE80211_FC0_TYPE_MGT &&
		    IEEE80211_ADDR_EQ(wh->i_addr1, ic->ic_myaddr)) {
			switch (wh->i_fc[0] & IEEE80211_FC0_SUBTYPE_MASK) {
			case IEEE80211_FC0_SUBTYPE_ASSOC_RESP:
			case IEEE80211_FC0_SUBTYPE_REASSOC_RESP:
				bwn_ht_assocresp(sc, m);
				break;
			case IEEE80211_FC0_SUBTYPE_ACTION:
				bwn_ba_action(sc, m);
				break;
			}
		}
		if (bwn_rxba_input(sc, m, rssi))
			return;
		bwn_rx_deliver(sc, m, rssi);
		return;
	}
	m_freem(m);
}

static int
bwn_sysctl_rxstats(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	unsigned long f = 0, d = 0, q = 0, a = 0, x = 0, ms = 0, me = 0, md = 0;
	char buf[512];
	size_t o;

	if (sc->sc_b43 != NULL) {
		bwn_b43_rx_stats(sc->sc_b43, &f, &d);
		bwn_b43_tx_stats(sc->sc_b43, &q, &a, &x);
		bwn_b43_mcast_stats(sc->sc_b43, &ms, &me, &md);
	}
	snprintf(buf, sizeof(buf), "rx %lu frames, %lu dropped; tx %lu queued, "
	    "%lu acked, %lu failed; group rx %lu (hw decerr %lu, hw dec %lu, "
	    "to net80211 %lu)", f, d, q, a, x, ms, me, md, sc->sc_rx_mcast_up);
	o = strlen(buf);
	if (sc->sc_b43 != NULL)
		bwn_b43_tx_diag(sc->sc_b43, buf + o, sizeof(buf) - o);
	node.sysctl_data = buf;
	node.sysctl_size = strlen(buf) + 1;
	return sysctl_lookup(SYSCTLFN_CALL(&node));
}

static int
bwn_sysctl_radio(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	char buf[320] = "";

	if (sc->sc_b43 != NULL && !sc->sc_suspended)
		bwn_b43_radio_diag(sc->sc_b43, buf, sizeof(buf));
	node.sysctl_data = buf;
	node.sysctl_size = strlen(buf) + 1;
	return sysctl_lookup(SYSCTLFN_CALL(&node));
}

static int
bwn_sysctl_btcoex(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	int val = sc->sc_btcoex, error;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error != 0 || newp == NULL)
		return error;
	if (val < 0 || val > 1)
		return EINVAL;
	if (sc->sc_b43 == NULL || sc->sc_suspended)
		return ENXIO;
	sc->sc_btcoex = val;
	bwn_b43_btcoex(sc->sc_b43, val != 0);
	return 0;
}

static int
bwn_sysctl_net80211(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	int val = sc->sc_attached, error;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	if (val && !sc->sc_attached)
		error = kthread_create(PRI_NONE, 0, NULL, bwn_attach_thread, sc,
		    NULL, "bwnattach");
	return error;
}

/* The hw.bwn 802.11n knobs (wme, ht, ampdu, txmcs, txop, bw, ...): ints
 * with a range and a hook. */
int
bwn_sysctl_htknob(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct bwn_pci_softc *sc = node.sysctl_data;
	int *p, val, error, s, lo = 0, hi = 1;

	if (strcmp(rnode->sysctl_name, "wme") == 0)
		p = &sc->sc_wme;
	else if (strcmp(rnode->sysctl_name, "ht") == 0) {
		p = &sc->sc_ht;
		hi = 0x12;
	} else if (strcmp(rnode->sysctl_name, "ampdu") == 0)
		p = &sc->sc_ampdu;
	else if (strcmp(rnode->sysctl_name, "txop") == 0) {
		p = &sc->sc_txop;
		hi = 8160;	/* the largest TXOP an AP can advertise */
	} else if (strcmp(rnode->sysctl_name, "ampdutx") == 0)
		p = &sc->sc_ampdutx;
	else if (strcmp(rnode->sysctl_name, "vhttx") == 0)
		p = &sc->sc_vhttx;
	else if (strcmp(rnode->sysctl_name, "hwcrypto") == 0) {
		p = &sc->sc_hwcrypto;
		hi = 2;
	}
	else if (strcmp(rnode->sysctl_name, "vhtmax") == 0) {
		p = &sc->sc_vhtmax;
		hi = 9;
	}
	else if (strcmp(rnode->sysctl_name, "vhtnss") == 0) {
		p = &sc->sc_vhtnss;
		lo = 1;
		hi = 2;
	}
	else if (strcmp(rnode->sysctl_name, "bw") == 0) {
		p = &sc->sc_bw;
		lo = 20;
		hi = 80;
	} else {
		p = &sc->sc_txmcs;
		lo = -1;
		hi = BWN_TXMCS_VHT2 + 9;
	}
	val = *p;
	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	if (val < lo || val > hi ||
	    (p == &sc->sc_txmcs && ((val > BWN_TXMCS_ADAPT2 &&
	    val < BWN_TXMCS_VHT) || (val > BWN_TXMCS_VHT + 9 &&
	    val < BWN_TXMCS_VHT2))) ||
	    (p == &sc->sc_hwcrypto && val != 0 && !sc->sc_d11ac) ||
	    (p == &sc->sc_bw && val > 20 && !sc->sc_d11ac))
		return EINVAL;	/* fw598 cores: no hardware key, 20 MHz only */
	s = splnet();
	*p = val;
	bwn_wme_apply(sc);
	bwn_rate_reset(sc);
	if (p == &sc->sc_txop && !BWN_CHIP_OFF(sc) &&
	    sc->sc_ic.ic_state == IEEE80211_S_RUN)
		bwn_b43_txop(sc->sc_b43, val);
	/* read at key install time: takes effect with the next keys */
	if (p == &sc->sc_hwcrypto) {
		if (val)
			sc->sc_ic.ic_caps |= IEEE80211_C_AES_CCM;
		else
			sc->sc_ic.ic_caps &= ~IEEE80211_C_AES_CCM;
	}
	/* off: plain frames from now on; on: the next TID-0 frame asks */
	if (p == &sc->sc_ampdutx) {
		bwn_txba_stop(sc, BWN_TXBA_IDLE, true);
		/* the N-PHY: HT rates pay off with aggregation only */
		if (sc->sc_hostagg) {
			sc->sc_txmcs = val ? BWN_TXMCS_ADAPT2 : -1;
			bwn_rate_reset(sc);
		}
	}
	splx(s);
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

void
bwn_sysctl_attach(struct bwn_pci_softc *sc)
{
	const struct sysctlnode *rnode;

	if (sysctl_createv(&sc->sc_sysctllog, 0, NULL, &rnode, 0,
	    CTLTYPE_NODE, "bwn", SYSCTL_DESCR("bwn(4) controls"),
	    NULL, 0, NULL, 0, CTL_HW, CTL_CREATE, CTL_EOL) != 0)
		return;
#ifdef BWN_DEBUG
	bwn_sysctl_attach_debug(sc, rnode);
#endif
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READONLY,
	    CTLTYPE_STRING, "rxstats", SYSCTL_DESCR("receive counters"),
	    bwn_sysctl_rxstats, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READONLY,
	    CTLTYPE_STRING, "ampdustats",
	    SYSCTL_DESCR("TX A-MPDU session and counters"),
	    bwn_sysctl_ampdustats, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READONLY,
	    CTLTYPE_STRING, "radio", SYSCTL_DESCR("the microcode's counters"),
	    bwn_sysctl_radio, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sc->sc_btcoex = 1;
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "btcoex",
	    SYSCTL_DESCR("1: hold TX back while Bluetooth claims the air"),
	    bwn_sysctl_btcoex, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "net80211", SYSCTL_DESCR("1: create the interface"),
	    bwn_sysctl_net80211, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "txrate",
	    SYSCTL_DESCR("5 GHz data rate: 0: adapt, -1: fixed as before "
	    "rate control, n: pin at n/2 Mb/s"),
	    bwn_sysctl_txrate, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "wme",
	    SYSCTL_DESCR("1: negotiate WME/QoS (next association)"),
	    bwn_sysctl_htknob, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "ht",
	    SYSCTL_DESCR("802.11n RX: 1/2 spatial streams, |0x10 short GI; "
	    "0 off (next association)"),
	    bwn_sysctl_htknob, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "ampdu",
	    SYSCTL_DESCR("1: accept the AP's ADDBA (RX A-MPDU, reordered)"),
	    bwn_sysctl_htknob, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "ampdutx",
	    SYSCTL_DESCR("1: TX A-MPDU on TID 0 (ADDBA to the AP, MAC "
	    "aggregation)"),
	    bwn_sysctl_htknob, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "hwcrypto",
	    SYSCTL_DESCR("CCMP in the MAC: 0 off, 1 pairwise key, 2 also group "
	    "keys; next association"),
	    bwn_sysctl_htknob, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(&sc->sc_sysctllog, 0, &rnode, NULL, CTLFLAG_READWRITE,
	    CTLTYPE_INT, "bw",
	    SYSCTL_DESCR("widest channel to use on 5 GHz, MHz (20, 40, 80 "
	    "with VHT); "
	    "next association"),
	    bwn_sysctl_htknob, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
}

/*
 * Dwell per channel. The scan is active (net80211 sends a probe request on
 * every channel not marked passive) and APs answer within a few ms. DFS
 * channels get long enough to hear a beacon (102.4 ms apart).
 */
#define BWN_DWELL_MS		80
#define BWN_DWELL_DFS_MS	150

static void
bwn_next_scan(void *arg)
{
	struct bwn_pci_softc *sc = arg;
	struct ieee80211com *ic = &sc->sc_ic;
	int s;

	s = splnet();
	if (ic->ic_state == IEEE80211_S_SCAN)
		ieee80211_next_scan(ic);
	splx(s);
}

/*
 * The ath(4) shape: tune to ic_curchan on every transition but INIT, let
 * net80211 do its part, then arm the scan dwell timer.
 */
int
bwn_newstate(struct ieee80211com *ic, enum ieee80211_state nstate, int arg)
{
	struct bwn_pci_softc *sc = ic->ic_ifp->if_softc;
	struct ieee80211_channel *ic_ch;
	int chan, center, wbw, error;
	bool band5;

	callout_stop(&sc->sc_scan_ch);
	/* suspended: net80211 may go to INIT, the chip is not touched */
	if (sc->sc_suspended)
		return nstate == IEEE80211_S_INIT ? sc->sc_newstate(ic, nstate, arg) : EIO;
	switch (nstate) {
	case IEEE80211_S_SCAN: bwn_boot_mark("wifi: scan"); break;
	case IEEE80211_S_AUTH: bwn_boot_mark("wifi: auth"); break;
	case IEEE80211_S_ASSOC: bwn_boot_mark("wifi: assoc"); break;
	case IEEE80211_S_RUN: bwn_boot_mark("wifi: associated (RUN)"); break;
	default: break;
	}
	if (nstate != IEEE80211_S_INIT && sc->sc_b43 != NULL) {
		ic_ch = ic->ic_curchan;
		chan = ieee80211_chan2ieee(ic, ic_ch);
		/*
		 * The band comes from the channel net80211 handed us, not from
		 * the channel number: 1-14 are 2 GHz and everything else this
		 * driver enumerates is 5 GHz. ic_curchan can be NULL, in which
		 * case chan2ieee has already complained and returned 0.
		 */
		band5 = ic_ch != NULL &&
		    (ic_ch->ic_flags & IEEE80211_CHAN_5GHZ) != 0;
		if (sc->sc_forcechan != 0) {
			chan = sc->sc_forcechan;
			band5 = chan > 14;
		} else if (chan == 0)
			goto tuned;
		center = 0;
		wbw = 20;
		if (sc->sc_forcechan == 0 && band5 &&
		    (nstate == IEEE80211_S_AUTH ||
		    nstate == IEEE80211_S_ASSOC || nstate == IEEE80211_S_RUN))
			center = bwn_bw_center(sc, ic->ic_bss->ni_bssid, chan,
			    &wbw);
		if (band5 != sc->sc_curband5 ||
		    (chan != sc->sc_curchan && chan != 0) ||
		    (center == 0 && nstate != IEEE80211_S_RUN &&
		    bwn_b43_bw(sc->sc_b43) != 20) ||
		    (center != 0 && bwn_b43_bw(sc->sc_b43) != wbw)) {
			error = center != 0 ?
			    bwn_b43_set_channel_bw(sc->sc_b43, chan, band5, wbw,
			    center) : bwn_b43_set_channel(sc->sc_b43, chan,
			    band5);
			if (error == 0 && center != 0)
				BWN_DPRINTF(sc->sc_dev, "%d MHz: primary "
				    "%d, center %d (from the beacon)\n", wbw,
				    chan, center);
			if (error)
				aprint_error_dev(sc->sc_dev,
				    "channel %d (%d GHz): error %d\n", chan,
				    band5 ? 5 : 2, error);
			else {
				sc->sc_curchan = chan;
				sc->sc_curband5 = band5;
				/* a retune may change the band, and the ladder
				 * is 5 GHz rates: start it over */
				bwn_rate_reset(sc);
			}
		}
	}
tuned:
	if (nstate != ic->ic_state)
		BWN_DPRINTF(sc->sc_dev, "state %s -> %s, channel %d\n",
		    ieee80211_state_name[ic->ic_state],
		    ieee80211_state_name[nstate], sc->sc_curchan);
	error = sc->sc_newstate(ic, nstate, arg);
	/*
	 * In a WPA BSS carrier means the port is open (the pairwise key), not
	 * RUN, as Linux reports it: dhcpcd starts on link-up, and a REQUEST
	 * sent before the 4-way handshake is lost. bwn_key_set raises the link.
	 */
	sc->sc_link_wait = false;
	if (nstate == IEEE80211_S_RUN && error == 0 &&
	    (ic->ic_flags & IEEE80211_F_PRIVACY)) {
		sc->sc_link_wait = true;
		if_link_state_change(&sc->sc_if, LINK_STATE_DOWN);
	}
	/*
	 * (Re)association: the ladder was built from the previous BSS's rate
	 * set; forget it so the first data frame rebuilds it from the new node.
	 */
	if (nstate == IEEE80211_S_ASSOC || nstate == IEEE80211_S_RUN)
		bwn_rate_reset(sc);
	/* block-ack sessions and the HT association end with the association */
	if (nstate != IEEE80211_S_RUN) {
		bwn_rxba_reset(sc);
		bwn_txba_stop(sc, BWN_TXBA_IDLE, false);
		sc->sc_txba.fresh = true;
		sc->sc_txba.fails = 0;
	}
	/* the MAC takes group frames only from the programmed BSSID */
	if (sc->sc_b43 != NULL) {
		if (nstate == IEEE80211_S_RUN || nstate == IEEE80211_S_ASSOC ||
		    nstate == IEEE80211_S_AUTH)
			bwn_b43_bssid(sc->sc_b43, ic->ic_bss->ni_bssid);
		else
			bwn_b43_bssid(sc->sc_b43, NULL);
		if (nstate == IEEE80211_S_RUN) {
			bwn_b43_shortslot(sc->sc_b43,
			    (ic->ic_flags & IEEE80211_F_SHSLOT) != 0);
			bwn_b43_txop(sc->sc_b43, sc->sc_txop);
			bwn_bw_apply(sc);
			sc->sc_txba.run_ticks = getticks();
		}
	}
	if (nstate == IEEE80211_S_SCAN)
		callout_reset(&sc->sc_scan_ch, mstohz(ic->ic_curchan != NULL &&
		    (ic->ic_curchan->ic_flags & IEEE80211_CHAN_DFS) ?
		    BWN_DWELL_DFS_MS : BWN_DWELL_MS), bwn_next_scan, sc);
	return error;
}

/*
 * IFF_OACTIVE is cleared only in bwn_b43_tx_done(), on a TX completion. If
 * the ring stalls with frames in it and no completion coming, OACTIVE stays
 * set and nothing more is queued while net80211 keeps cycling its states.
 * bwn_if_init therefore re-arms the TX engine (bwn_dma_tx_init) before
 * clearing the flag; clearing it alone would latch again on the next frame.
 * See docs/driver.md, "TX stall recovery".
 */
#define BWN_HEAL_FAILS	12

void
bwn_heal(void *arg)
{
	struct bwn_pci_softc *sc = arg;
	struct ifnet *ifp = &sc->sc_if;
	int s;

	if (!sc->sc_attached)
		return;
	aprint_normal_dev(sc->sc_dev,
	    "unicast TX unacked %u times in a row: restarting\n",
	    sc->sc_heal_fail);
	sc->sc_heal_fail = 0;
	s = splnet();
	bwn_if_stop(ifp, 1);
	bwn_if_init(ifp);
	splx(s);
}

int
bwn_if_init(struct ifnet *ifp)
{
	struct bwn_pci_softc *sc = ifp->if_softc;
	struct ieee80211com *ic = &sc->sc_ic;

	if (sc->sc_b43 == NULL)
		return ENXIO;
	if (sc->sc_suspended)		/* resume brings it up when it was up */
		return EIO;
	bwn_boot_mark("wifi: interface up");
	if (bwn_dma_tx_init(sc->sc_b43) != 0)
		aprint_error_dev(sc->sc_dev,
		    "TX ring re-arm failed; TX will stay stalled\n");
	ifp->if_flags &= ~IFF_OACTIVE;
	ifp->if_flags |= IFF_RUNNING;
	if (ic->ic_opmode != IEEE80211_M_MONITOR)
		ieee80211_new_state(ic, IEEE80211_S_SCAN, -1);
	else
		ieee80211_new_state(ic, IEEE80211_S_RUN, -1);
	return 0;
}

void
bwn_if_stop(struct ifnet *ifp, int disable)
{
	struct bwn_pci_softc *sc = ifp->if_softc;
	struct mbuf *m;

	callout_stop(&sc->sc_scan_ch);
	/* the ladder belongs to a BSS we are leaving */
	bwn_rate_reset(sc);
	ieee80211_new_state(&sc->sc_ic, IEEE80211_S_INIT, -1);
	/*
	 * IF_DEQUEUE and IFQ_DEQUEUE are do/while(0) statement macros here,
	 * not expressions, so a queue cannot be tested in a while condition.
	 * IF_POLL is an expression that peeks the head, which makes the two
	 * queues drainable one at a time.
	 */
	for (;;) {
		struct ieee80211_node *ni;

		if (IF_POLL(&sc->sc_ic.ic_mgtq, m) != NULL)
			IF_DEQUEUE(&sc->sc_ic.ic_mgtq, m);
		else if (IF_POLL(&ifp->if_snd, m) != NULL)
			IFQ_DEQUEUE(&ifp->if_snd, m);
		else
			break;
		if (m == NULL)
			continue;
		ni = M_GETCTX(m, struct ieee80211_node *);
		if (ni != NULL) {
			M_CLEARCTX(m);
			ieee80211_free_node(ni);
		}
		m_freem(m);
	}
	ifp->if_flags &= ~(IFF_RUNNING | IFF_OACTIVE);
}

/* The shape of ath_start(): management queue first, then data once RUN. */
void
bwn_if_start(struct ifnet *ifp)
{
	struct bwn_pci_softc *sc = ifp->if_softc;
	struct ieee80211com *ic = &sc->sc_ic;
	struct ieee80211_node *ni;
	struct ieee80211_frame *wh;
	struct ether_header *eh;
	struct mbuf *m;
	int rate, error;
	bool agg;
	/*
	 * rc: the completion of the frame queued in this iteration feeds rate
	 * control. Only unicast data: group frames are never acked, and
	 * management frames go at the management rate.
	 */
	bool rc;
	int keyslot;
	uint64_t tstart, t0;

	if ((ifp->if_flags & (IFF_RUNNING | IFF_OACTIVE)) != IFF_RUNNING ||
	    sc->sc_b43 == NULL)
		return;
	tstart = cpu_counter();
	/* wl's rule: CTS-to-self only under ERP protection (2.4 GHz) */
	bwn_b43_set_prot(sc->sc_b43, !sc->sc_curband5 &&
	    (ic->ic_flags & IEEE80211_F_USEPROT) != 0);

	for (;;) {
		int s;

		/*
		 * Stop while the frame is still on the queue: dequeuing first
		 * and finding the ring full would drop it, a loss event for TCP.
		 */
		s = splnet();
		if (bwn_b43_tx_space(sc->sc_b43) <= 0) {
			ifp->if_flags |= IFF_OACTIVE;
			splx(s);
			break;
		}
		splx(s);
		IF_DEQUEUE(&ic->ic_mgtq, m);
		rc = false;
		agg = false;
		keyslot = -1;
		if (m != NULL) {
			ni = M_GETCTX(m, struct ieee80211_node *);
			M_CLEARCTX(m);
			rate = bwn_mgmt_rate(sc);
			if (sc->sc_ht != 0 && m->m_len >= 1 &&
			    (mtod(m, uint8_t *)[0] & (IEEE80211_FC0_TYPE_MASK |
			    (IEEE80211_FC0_SUBTYPE_MASK & ~0x20))) ==
			    (IEEE80211_FC0_TYPE_MGT | IEEE80211_FC0_SUBTYPE_ASSOC_REQ))
				m = bwn_ht_assocreq(sc, m);
		} else {
			if (ic->ic_state != IEEE80211_S_RUN)
				break;
			IFQ_DEQUEUE(&ifp->if_snd, m);
			if (m == NULL)
				break;
			if (m->m_len < (int)sizeof(*eh) &&
			    (m = m_pullup(m, sizeof(*eh))) == NULL) {
				if_statinc(ifp, if_oerrors);
				continue;
			}
			eh = mtod(m, struct ether_header *);
			ni = ieee80211_find_txnode(ic, eh->ether_dhost);
			if (ni == NULL) {
				m_freem(m);
				if_statinc(ifp, if_oerrors);
				continue;
			}
			bpf_mtap(ifp, m, BPF_D_OUT);
			t0 = cpu_counter();
			if ((m = ieee80211_encap(ic, m, ni)) == NULL) {
				ieee80211_free_node(ni);
				if_statinc(ifp, if_oerrors);
				continue;
			}
			wh = mtod(m, struct ieee80211_frame *);
			if (wh->i_fc[1] & IEEE80211_FC1_WEP) {
				struct ieee80211_key *k;

				if ((k = ieee80211_crypto_encap(ic, ni, m)) ==
				    NULL) {
					m_freem(m);
					ieee80211_free_node(ni);
					if_statinc(ifp, if_oerrors);
					continue;
				}
				/* a hardware key: net80211 wrote the CCMP
				 * header, the MAC encrypts and adds the MIC */
				if (!(k->wk_flags & IEEE80211_KEY_SWCRYPT) &&
				    k->wk_keyix != IEEE80211_KEYIX_NONE)
					keyslot = k->wk_keyix;
			}
			bwn_b43_prof_add(sc->sc_b43, BWN_PROF_ENCAP,
			    cpu_counter() - t0);
			rate = bwn_data_rate(sc, ni, m->m_pkthdr.len);
			/*
			 * Re-derive wh: crypto encap moves the 802.11 header
			 * (IV insert), so the earlier pointer is stale.
			 */
			wh = mtod(m, struct ieee80211_frame *);
			rc = !IEEE80211_IS_MULTICAST(wh->i_addr1);
			agg = bwn_txba_frame(sc, m);
			/* a VHT PPDU is always an A-MPDU: the rest go HT,
			 * two-stream VHT as MCS 8-15 */
			if (BWN_RATE_IS_VHT(rate) && !agg)
				rate = BWN_RATE_HT |
				    ((rate & BWN_RATE_VHT_NSS2) ? 8 : 0) |
				    MIN(rate & BWN_RATE_VHT_MCS, 7);
			if_statinc(ifp, if_opackets);
		}
		bpf_mtap3(ic->ic_rawbpf, m, BPF_D_OUT);
		wh = mtod(m, struct ieee80211_frame *);
		t0 = cpu_counter();
		if (agg)
			error = bwn_b43_tx_ampdu(sc->sc_b43, m, rate, rc,
			    keyslot);
		else
			error = bwn_b43_tx(sc->sc_b43, m, rate,
			    IEEE80211_IS_MULTICAST(wh->i_addr1), rc, keyslot);
		bwn_b43_prof_add(sc->sc_b43, BWN_PROF_QTX, cpu_counter() - t0);
#ifdef BWN_DEBUG
		if (error != 0 && error != ENOBUFS && sc->sc_txrej_logged < 16) {
			sc->sc_txrej_logged++;
			BWN_DPRINTF(sc->sc_dev, "TX rejected: error %d, fc %02x%02x, "
			    "rate 0x%02x, len %d, agg %d, keyslot %d\n", error,
			    wh->i_fc[0], wh->i_fc[1], rate, m->m_pkthdr.len, agg,
			    keyslot);
		}
#endif
		m_freem(m);
		if (ni != NULL)
			ieee80211_free_node(ni);
		if (error == ENOBUFS) {
			/* ring full: this frame is lost, wait for TX status */
			ifp->if_flags |= IFF_OACTIVE;
			if_statinc(ifp, if_oerrors);
			break;
		}
		if (error)
			if_statinc(ifp, if_oerrors);
	}
	bwn_b43_prof_add(sc->sc_b43, BWN_PROF_START, cpu_counter() - tstart);
}

/*
 * A frame completed: reopen the queue and hand the outcome to rate control
 * when it is a unicast data frame (`rate` is BWN_TXRC_NONE otherwise).
 * Runs from the b43 softint with the kernel lock (the MPSAFE hardware
 * interrupt only records the outcome), so it never runs concurrently with
 * bwn_data_rate() from if_start. The TX ring itself is under the b43 lock.
 */
void
bwn_b43_tx_done(void *cookie, bool acked, int attempts, int rate)
{
	struct bwn_pci_softc *sc = cookie;
	struct ifnet *ifp = &sc->sc_if;

	sc->sc_rate_fb_done++;
	if (rate != BWN_TXRC_NONE) {
		sc->sc_rate_fb_rate++;
		bwn_rate_feedback(sc, rate, acked, attempts);
		/*
		 * Some bring-ups miss nearly all acks although the AP answers,
		 * and `ifconfig down; up` cures it (cause unknown). Do that
		 * once after BWN_HEAL_FAILS unicast data frames in a row fail.
		 */
		if (acked) {
			/*
			 * An ack re-arms the restart: the dead-TX state also
			 * follows some reassociations, and a restart needs a
			 * working link in between.
			 */
			sc->sc_heal_fail = 0;
			sc->sc_heal_done = false;
			sc->sc_txba.fails = 0;
			if (sc->sc_txba.state == BWN_TXBA_ON)
				sc->sc_txba.acked = true;
		} else if (sc->sc_txba.state == BWN_TXBA_ON &&
		    ++sc->sc_txba.fails >= (sc->sc_txba.acked ?
		    BWN_TXBA_DEAD : BWN_TXBA_DEAD0)) {
			/*
			 * The AP accepted the session but block-acks none of
			 * our aggregates: no aggregation for the rest of this
			 * association. A session never acked gives up sooner.
			 */
			aprint_normal_dev(sc->sc_dev, "%u aggregated MPDUs in a "
			    "row unacked: TX aggregation off until the next "
			    "association\n", sc->sc_txba.fails);
			sc->sc_txba.fails = 0;
			bwn_txba_stop(sc, BWN_TXBA_REFUSED, true);
		} else if (!sc->sc_heal_done &&
		    /* an ADDBA response came back: the link acks; a lost
		     * aggregate is many MPDUs failing at once */
		    sc->sc_txba.state != BWN_TXBA_ON &&
		    ++sc->sc_heal_fail >= BWN_HEAL_FAILS) {
			sc->sc_heal_done = true;
			callout_schedule(&sc->sc_heal_ch, mstohz(100));
		}
	}
	if (!acked)
		if_statinc(ifp, if_oerrors);
	if (sc->sc_attached) {
		ifp->if_flags &= ~IFF_OACTIVE;
		if_schedule_deferred_start(ifp);
	}
}

int
bwn_if_ioctl(struct ifnet *ifp, u_long cmd, void *data)
{
	struct bwn_pci_softc *sc = ifp->if_softc;
	int s, error = 0;

	s = splnet();
	switch (cmd) {
	case SIOCSIFFLAGS:
		if ((error = ifioctl_common(ifp, cmd, data)) != 0)
			break;
		if (ifp->if_flags & IFF_UP) {
			if (!(ifp->if_flags & IFF_RUNNING))
				bwn_if_init(ifp);
		} else if (ifp->if_flags & IFF_RUNNING)
			bwn_if_stop(ifp, 1);
		break;
	case SIOCADDMULTI:
	case SIOCDELMULTI:
		if ((error = ether_ioctl(ifp, cmd, data)) == ENETRESET)
			error = 0;
		break;
	default: {
		struct ieee80211com *ic = &sc->sc_ic;
		enum ieee80211_state ostate = ic->ic_state;

		error = ieee80211_ioctl(ic, cmd, data);
		if (error == ENETRESET)
			error = 0;
		/*
		 * A user scan (ieee80211_setupscan) forces ic_state to INIT
		 * behind the state machine's back, so the association is gone
		 * but nobody hears of it: wpa_supplicant stays COMPLETED and
		 * dhcpcd keeps the lease on a dead link. Say it the way a real
		 * RUN -> INIT would (DISASSOC + link down), so both recover.
		 */
		if (ostate == IEEE80211_S_RUN && ic->ic_state != IEEE80211_S_RUN &&
		    ic->ic_opmode == IEEE80211_M_STA)
			ieee80211_notify_node_leave(ic, ic->ic_bss);
		break;
	}
	}
	splx(s);
	return error;
}
