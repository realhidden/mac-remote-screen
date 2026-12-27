/*	$NetBSD$	*/

/*
 * bwn_ht.c -- HT/VHT capabilities, association parsing, channel width
 * and WME for bwn(4).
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
 * The HT Capabilities element: SM power save off, optional SGI, 64 KB
 * A-MPDU with 4 us MPDU spacing, RX MCS 0-7 (one stream) or 0-15 (two).
 */
static void
bwn_ht_capie(const struct bwn_pci_softc *sc, uint8_t *p)
{
	uint16_t cap = 0x000c;		/* SM power save disabled */

	if (sc->sc_ht & 0x10)
		cap |= 0x0020;		/* short GI in 20 MHz */
	/* 40 MHz on 5 GHz only (wl clears it for a 20 MHz BSS; the driver
	 * never tunes wide on 2.4 GHz) */
	if (sc->sc_bw >= 40 && sc->sc_curband5) {
		cap |= 0x0002;		/* 20/40 MHz */
		if (sc->sc_ht & 0x10)
			cap |= 0x0040;	/* short GI in 40 MHz */
	}
	memset(p, 0, BWN_HTCAP_IELEN);
	p[0] = IEEE80211_ELEMID_HTCAP;
	p[1] = BWN_HTCAP_IELEN - 2;
	le16enc(p + 2, cap);
	p[4] = 0x03 | (5 << 2);
	p[5] = 0xff;			/* MCS 0-7 */
	if ((sc->sc_ht & 0x0f) >= 2)
		p[6] = 0xff;		/* MCS 8-15 */
}

/*
 * VHT Capabilities (hw.bwn.bw=80): max MPDU 3895 (the RX slots are 4 KB),
 * A-MPDU length exponent 3 (64 KB, wl's own is 7), SGI80 with the HT SGI
 * flag, no LDPC/STBC/beamforming; MCS 0-9 on the HT stream count. Only
 * with 80 MHz wanted: a VHT AP may otherwise send VHT frames at 80.
 */
static bool
bwn_vht_on(const struct bwn_pci_softc *sc)
{
	return sc->sc_bw >= 80 && sc->sc_ht != 0 && sc->sc_curband5;
}

static void
bwn_vht_capie(const struct bwn_pci_softc *sc, uint8_t *p)
{
	uint32_t cap = 3 << 23;
	uint16_t map = (sc->sc_ht & 0x0f) >= 2 ? 0xfffa : 0xfffe;

	if (sc->sc_ht & 0x10)
		cap |= 0x0020;		/* short GI in 80 MHz */
	memset(p, 0, BWN_VHTCAP_IELEN);
	p[0] = 191;			/* VHT Capabilities */
	p[1] = BWN_VHTCAP_IELEN - 2;
	le32enc(p + 2, cap);
	le16enc(p + 6, map);		/* RX MCS map */
	le16enc(p + 10, map);		/* TX MCS map */
}

/*
 * Put the HT Capabilities element into a (re)association request, after
 * the rates and before the vendor (WME) and RSN elements. Returns the
 * frame to send: a new contiguous copy, or the original if that fails.
 */
struct mbuf *
bwn_ht_assocreq(struct bwn_pci_softc *sc, struct mbuf *m)
{
	struct mbuf *n;
	uint8_t *b;
	int len = m->m_pkthdr.len, off, p;

	int ielen = BWN_HTCAP_IELEN + (bwn_vht_on(sc) ? BWN_VHTCAP_IELEN : 0);

	off = sizeof(struct ieee80211_frame) + 4;
	if ((mtod(m, uint8_t *)[0] & IEEE80211_FC0_SUBTYPE_MASK) ==
	    IEEE80211_FC0_SUBTYPE_REASSOC_REQ)
		off += IEEE80211_ADDR_LEN;
	if (len < off || len + ielen > MCLBYTES)
		return m;
	n = m_gethdr(M_DONTWAIT, MT_DATA);
	if (n == NULL)
		return m;
	MCLGET(n, M_DONTWAIT);
	if ((n->m_flags & M_EXT) == 0) {
		m_freem(n);
		return m;
	}
	b = mtod(n, uint8_t *);
	m_copydata(m, 0, len, b);
	for (p = off; p + 2 <= len; p += 2 + b[p + 1])
		if (b[p] == IEEE80211_ELEMID_VENDOR ||
		    b[p] == IEEE80211_ELEMID_RSN)
			break;
	if (p > len)
		p = len;
	memmove(b + p + ielen, b + p, len - p);
	bwn_ht_capie(sc, b + p);
	if (ielen > BWN_HTCAP_IELEN)
		bwn_vht_capie(sc, b + p + BWN_HTCAP_IELEN);
	n->m_len = n->m_pkthdr.len = len + ielen;
	m_freem(m);
	return n;
}

/*
 * The AP's (re)association response: are we associated as HT? Only when
 * we offered HT and the AP answered with its own HT Capabilities.
 */
void
bwn_ht_assocresp(struct bwn_pci_softc *sc, struct mbuf *m)
{
	const uint8_t *b = mtod(m, const uint8_t *);
	int len = m->m_len, p = sizeof(struct ieee80211_frame) + 6;

	bwn_rxba_reset(sc);
	sc->sc_ap_htop1 = 0;
	bwn_tx_sgi_ap = 0;
	if (sc->sc_ht == 0 || len < p || le16dec(b + p - 4) != 0)
		return;
	for (; p + 2 <= len && p + 2 + b[p + 1] <= len; p += 2 + b[p + 1])
		/* HT Operation byte 1: secondary channel offset 1:0
		 * (1 above, 3 below), STA channel width bit 2 */
		if (b[p] == 61 && b[p + 1] >= 22)
			sc->sc_ap_htop1 = b[p + 3];
		/* VHT Capabilities, when we offered ours: the AP's RX MCS
		 * map for one stream, 0/1/2 = MCS 0-7/8/9 */
		else if (b[p] == 191 && b[p + 1] >= 12 && bwn_vht_on(sc) &&
		    (b[p + 6] & 3) != 3) {
			sc->sc_vht_assoc = true;
			sc->sc_ap_vhtmax = 7 + (b[p + 6] & 3);
			sc->sc_ap_vhtmax2 = ((b[p + 6] >> 2) & 3) == 3 ? 0 :
			    7 + ((b[p + 6] >> 2) & 3);
			if (b[p + 2] & 0x20)		/* SGI-80 */
				bwn_tx_sgi_ap |= 4;
			BWN_DPRINTF(sc->sc_dev, "associated as VHT "
			    "(AP cap 0x%08x, RX MCS 0-%u, 2SS 0-%u)\n",
			    le32dec(b + p + 2), sc->sc_ap_vhtmax,
			    sc->sc_ap_vhtmax2);
		} else if (b[p] == IEEE80211_ELEMID_HTCAP && b[p + 1] >= 26) {
			sc->sc_ht_assoc = true;
			sc->sc_ap_density = (b[p + 4] >> 2) & 7;
			sc->sc_ap_mcs[0] = b[p + 5];
			sc->sc_ap_mcs[1] = b[p + 6];
			/* HT cap bits 5/6: SGI-20/40 */
			bwn_tx_sgi_ap |= (b[p + 2] >> 5) & 3;
			bwn_rate_reset(sc);
			BWN_DPRINTF(sc->sc_dev, "associated as HT "
			    "(AP cap 0x%04x, MCS %02x %02x)\n",
			    le16dec(b + p + 2), b[p + 5], b[p + 6]);
		}
}

/*
 * HT Operation byte 1 from beacons and probe responses, per BSSID (a few
 * entries, oldest replaced), so the wide tune can happen before
 * authentication as wl's join does: a retune between the association and
 * the AP's first EAPOL frame loses the 4-way handshake about one time in
 * three.
 */
void
bwn_bcn_htop(struct bwn_pci_softc *sc, struct mbuf *m)
{
	const struct ieee80211_frame *wh = mtod(m, struct ieee80211_frame *);
	const uint8_t *b = mtod(m, const uint8_t *);
	int len = m->m_len, p = sizeof(*wh) + 12, i;
	uint8_t htop1 = 0, vhtw = 0, vhtc = 0;

	/* HT Operation byte 1; VHT Operation channel width and segment 0
	 * center (width 1: 80 MHz around it) */
	for (; p + 2 <= len && p + 2 + b[p + 1] <= len; p += 2 + b[p + 1])
		if (b[p] == 61 && b[p + 1] >= 22)
			htop1 = b[p + 3] | 0x80;	/* 0x80: seen */
		else if (b[p] == 192 && b[p + 1] >= 5) {
			vhtw = b[p + 2];
			vhtc = b[p + 3];
		}
	if (htop1 == 0)
		return;
	for (i = 0; i < (int)__arraycount(sc->sc_bcn); i++)
		if (IEEE80211_ADDR_EQ(sc->sc_bcn[i].bssid, wh->i_addr3))
			break;
	if (i == (int)__arraycount(sc->sc_bcn)) {
		i = sc->sc_bcn_next;
		sc->sc_bcn_next = (i + 1) % __arraycount(sc->sc_bcn);
		IEEE80211_ADDR_COPY(sc->sc_bcn[i].bssid, wh->i_addr3);
	}
	sc->sc_bcn[i].htop1 = htop1;
	sc->sc_bcn[i].vhtw = vhtw;
	sc->sc_bcn[i].vhtc = vhtc;
}

/*
 * The wide channel for joining `bssid` on primary `chan`: its center, or
 * 0 for 20 MHz; *bw gets 40 or 80.
 */
int
bwn_bw_center(struct bwn_pci_softc *sc, const uint8_t *bssid, int chan,
    int *bw)
{
	int i, sec, c;

	if (sc->sc_bw < 40 || sc->sc_ht == 0 || chan <= 14)
		return 0;
	for (i = 0; i < (int)__arraycount(sc->sc_bcn); i++)
		if ((sc->sc_bcn[i].htop1 & 0x80) &&
		    IEEE80211_ADDR_EQ(sc->sc_bcn[i].bssid, bssid))
			break;
	if (i == (int)__arraycount(sc->sc_bcn))
		return 0;
	c = sc->sc_bcn[i].vhtc;
	if (sc->sc_bw >= 80 && sc->sc_bcn[i].vhtw == 1 && chan >= c - 6 &&
	    chan <= c + 6 && (chan - (c - 6)) % 4 == 0) {
		*bw = 80;
		return c;
	}
	*bw = 40;
	sec = sc->sc_bcn[i].htop1 & 3;
	if (!(sc->sc_bcn[i].htop1 & 0x04) || (sec != 1 && sec != 3))
		return 0;
	return chan + (sec == 1 ? 2 : -2);
}

/*
 * On RUN, when the join was not tuned wide (no beacon seen): a 40 MHz
 * channel when we offered it and the AP's association response says it
 * runs one (STA channel width and a secondary channel offset).
 */
void
bwn_bw_apply(struct bwn_pci_softc *sc)
{
	int sec = sc->sc_ap_htop1 & 3, center, err;

	if (BWN_CHIP_OFF(sc))
		return;
	if (sc->sc_bw < 40 || !sc->sc_ht_assoc || !sc->sc_curband5 ||
	    !(sc->sc_ap_htop1 & 0x04) || (sec != 1 && sec != 3) ||
	    bwn_b43_bw(sc->sc_b43) != 20)
		return;
	center = sc->sc_curchan + (sec == 1 ? 2 : -2);
	err = bwn_b43_set_channel_bw(sc->sc_b43, sc->sc_curchan, true, 40,
	    center);
	if (err)
		aprint_error_dev(sc->sc_dev, "40 MHz (center %d): error %d\n",
		    center, err);
	else
		BWN_DPRINTF(sc->sc_dev, "40 MHz: primary %d, center %d\n",
		    sc->sc_curchan, center);
}

/*
 * net80211 calls wme_update unconditionally (ieee80211_proto.c) when the
 * AP's WME parameters arrive, so with WME on a NULL hook panics at the
 * association response. The ucode keeps its own EDCA defaults.
 */
int
bwn_wme_update(struct ieee80211com *ic)
{
	return 0;
}

/* WME is needed for HT (an HT STA is a QoS STA); either knob turns it on. */
void
bwn_wme_apply(struct bwn_pci_softc *sc)
{
	struct ieee80211com *ic = &sc->sc_ic;

	ic->ic_wme.wme_update = bwn_wme_update;
	if (sc->sc_wme || sc->sc_ht) {
		ic->ic_caps |= IEEE80211_C_WME;
		ic->ic_flags |= IEEE80211_F_WME;
	} else {
		ic->ic_caps &= ~IEEE80211_C_WME;
		ic->ic_flags &= ~IEEE80211_F_WME;
	}
}
