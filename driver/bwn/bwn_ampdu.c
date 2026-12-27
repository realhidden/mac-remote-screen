/*	$NetBSD$	*/

/*
 * bwn_ampdu.c -- 802.11n block ack for bwn(4): the RX reorder buffer
 * (ADDBA from the AP) and TX A-MPDU sessions on TID 0.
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

static void bwn_bar_send(struct bwn_pci_softc *, uint16_t);

/*
 * Hand the reorder queue `q` (m_nextpkt chain, rssi in the csum_data
 * field) to net80211. Called with no reorder state in flux, so a frame
 * that changes state on the way up cannot pull held frames from under us.
 */
static void
bwn_rxba_deliver(struct bwn_pci_softc *sc, struct mbuf *q)
{
	struct mbuf *m;

	while ((m = q) != NULL) {
		q = m->m_nextpkt;
		m->m_nextpkt = NULL;
		bwn_rx_deliver(sc, m, (int)m->m_pkthdr.csum_data);
	}
}

/* Move the window start one step, queueing the frame held there, if any. */
static void
bwn_rxba_step(struct bwn_rxba *ba, struct mbuf ***tail)
{
	u_int i = ba->start % BWN_BA_WIN;
	struct mbuf *m = ba->m[i];

	if (m != NULL) {
		m->m_pkthdr.csum_data = (uint32_t)ba->rssi[i];
		**tail = m;
		*tail = &m->m_nextpkt;
		ba->m[i] = NULL;
		ba->nheld--;
	}
	ba->start = BWN_SEQ(ba->start + 1);
}

/* Queue the in-order run that starts at the window start. */
static void
bwn_rxba_run(struct bwn_rxba *ba, struct mbuf ***tail)
{
	while (ba->m[ba->start % BWN_BA_WIN] != NULL)
		bwn_rxba_step(ba, tail);
}

/* End a session: everything held goes up, in order, holes skipped. */
static void
bwn_rxba_stop(struct bwn_pci_softc *sc, struct bwn_rxba *ba,
    struct mbuf ***tail)
{
	u_int n;

	for (n = 0; ba->nheld > 0 && n < BWN_BA_WIN; n++)
		bwn_rxba_step(ba, tail);
	ba->active = false;
}

/* All sessions gone (disassociation, interface down): free what is held. */
void
bwn_rxba_reset(struct bwn_pci_softc *sc)
{
	u_int t, i;
	int s;

	s = splnet();
	for (t = 0; t < __arraycount(sc->sc_rxba); t++) {
		struct bwn_rxba *ba = &sc->sc_rxba[t];

		for (i = 0; i < BWN_BA_WIN; i++)
			if (ba->m[i] != NULL) {
				m_freem(ba->m[i]);
				ba->m[i] = NULL;
			}
		ba->nheld = 0;
		ba->active = false;
	}
	sc->sc_ht_assoc = false;
	sc->sc_vht_assoc = false;
	splx(s);
	callout_stop(&sc->sc_rxba_ch);
}

/*
 * A frame held behind a hole for BWN_BA_TIMEOUT_MS: the hole is not
 * coming (the AP gave up, or its BAR did not reach us). Skip to it and
 * release the run behind it.
 */
void
bwn_rxba_timeout(void *arg)
{
	struct bwn_pci_softc *sc = arg;
	struct mbuf *q = NULL, **tail = &q;
	int s, now = getticks(), to = MAX(mstohz(BWN_BA_TIMEOUT_MS), 1);
	bool more = false;
	u_int t, d;

	s = splnet();
	for (t = 0; t < __arraycount(sc->sc_rxba); t++) {
		struct bwn_rxba *ba = &sc->sc_rxba[t];

		while (ba->active && ba->nheld > 0) {
			for (d = 0; d < ba->size; d++)
				if (ba->m[(ba->start + d) % BWN_BA_WIN] != NULL)
					break;
			if (d == ba->size)
				break;		/* cannot happen: nheld > 0 */
			if (now - ba->held_at[(ba->start + d) % BWN_BA_WIN] < to) {
				more = true;
				break;
			}
			sc->sc_ba_skip += d;
			while (d-- > 0)
				bwn_rxba_step(ba, &tail);
			bwn_rxba_run(ba, &tail);
		}
	}
	if (more)
		callout_schedule(&sc->sc_rxba_ch, to);
	bwn_rxba_deliver(sc, q);
	splx(s);
}

/*
 * A QoS data frame from the AP on a TID with an RX block-ack session goes
 * through the reorder window: subframes of an A-MPDU arrive out of order
 * whenever one is retried, and net80211 here would drop the late one as a
 * duplicate (and CCMP as a replay), which TCP sees as loss. Returns true
 * when the frame was taken (held, delivered or dropped).
 */
bool
bwn_rxba_input(struct bwn_pci_softc *sc, struct mbuf *m, int rssi)
{
	struct ieee80211com *ic = &sc->sc_ic;
	struct ieee80211_frame *wh = mtod(m, struct ieee80211_frame *);
	struct mbuf *q = NULL, **tail = &q;
	struct bwn_rxba *ba;
	uint16_t seq, d;
	uint8_t tid;
	u_int i;

	if (m->m_len < (int)sizeof(struct ieee80211_qosframe) ||
	    (wh->i_fc[0] & (IEEE80211_FC0_TYPE_MASK | IEEE80211_FC0_SUBTYPE_MASK)) !=
	    (IEEE80211_FC0_TYPE_DATA | IEEE80211_FC0_SUBTYPE_QOS) ||	/* not QoS-Null */
	    (wh->i_fc[1] & IEEE80211_FC1_DIR_MASK) != IEEE80211_FC1_DIR_FROMDS ||
	    (wh->i_fc[1] & IEEE80211_FC1_MORE_FRAG) ||
	    !IEEE80211_ADDR_EQ(wh->i_addr1, ic->ic_myaddr))
		return false;
	if (((struct ieee80211_qosframe *)wh)->i_qos[0] & IEEE80211_QOS_AMSDU)
		sc->sc_amsdu++;
	tid = ((struct ieee80211_qosframe *)wh)->i_qos[0] & IEEE80211_QOS_TID;
	if (tid >= __arraycount(sc->sc_rxba) || !sc->sc_rxba[tid].active)
		return false;
	seq = le16toh(*(uint16_t *)wh->i_seq);
	if (seq & IEEE80211_SEQ_FRAG_MASK)
		return false;
	seq >>= IEEE80211_SEQ_SEQ_SHIFT;
	ba = &sc->sc_rxba[tid];

	d = BWN_SEQ(seq - ba->start);
	if (d >= 2048) {			/* before the window: delivered */
		sc->sc_ba_old++;
		/*
		 * A long run of these is not retries: the AP restarted its
		 * sequence without telling us. Follow it.
		 */
		if (++ba->oldrun < BWN_BA_WIN / 2) {
			m_freem(m);
			return true;
		}
		bwn_rxba_stop(sc, ba, &tail);
		ba->active = true;
		ba->start = seq;
		d = 0;
	}
	ba->oldrun = 0;
	if (d >= ba->size) {			/* past it: slide the window */
		uint16_t nstart = BWN_SEQ(seq - ba->size + 1);

		while (ba->start != nstart) {
			if (ba->m[ba->start % BWN_BA_WIN] == NULL)
				sc->sc_ba_skip++;
			bwn_rxba_step(ba, &tail);
		}
	}
	i = seq % BWN_BA_WIN;
	if (ba->m[i] != NULL) {
		sc->sc_ba_dup++;
		m_freem(m);
	} else {
		ba->m[i] = m;
		ba->rssi[i] = rssi;
		ba->held_at[i] = getticks();
		ba->nheld++;
	}
	bwn_rxba_run(ba, &tail);
	if (ba->nheld > 0) {
		sc->sc_ba_held++;
		if (!callout_pending(&sc->sc_rxba_ch))
			callout_schedule(&sc->sc_rxba_ch,
			    MAX(mstohz(BWN_BA_TIMEOUT_MS), 1));
	}
	bwn_rxba_deliver(sc, q);
	return true;
}

/*
 * Block Ack action frames (category 3) from the AP. net80211 here drops
 * action frames, so an ADDBA request would go unanswered: answer it,
 * accepting when hw.bwn.ampdu is on and we are associated as HT, declining
 * (status 37) otherwise. The MAC's ucode (rev 40+) sends the block acks.
 */
void
bwn_ba_action(struct bwn_pci_softc *sc, struct mbuf *m)
{
	struct ieee80211com *ic = &sc->sc_ic;
	struct ieee80211_frame *wh = mtod(m, struct ieee80211_frame *), *rh;
	const uint8_t *a = (const uint8_t *)(wh + 1);
	int alen = m->m_len - (int)sizeof(*wh);
	struct mbuf *r, *q = NULL, **tail = &q;
	uint16_t param, timeout, ssn, size;
	uint8_t tid, *b;
	bool accept;
	int i;

	if (alen < 2 || a[0] != 3 || ic->ic_state != IEEE80211_S_RUN ||
	    !IEEE80211_ADDR_EQ(wh->i_addr2, ic->ic_bss->ni_bssid))
		return;
	if (a[1] == 2 && alen >= 6) {		/* DELBA */
		param = le16dec(a + 2);
		tid = param >> 12;
		sc->sc_ba_delba++;
		if (!(param & 0x0800)) {
			/* from the recipient: our TX session ends */
			if (tid == BWN_TXBA_TID &&
			    sc->sc_txba.state == BWN_TXBA_ON) {
				bwn_txba_stop(sc, BWN_TXBA_REFUSED, false);
				BWN_DPRINTF(sc->sc_dev,
				    "DELBA tid %u: TX aggregation off\n", tid);
			}
			return;
		}
		if (tid < __arraycount(sc->sc_rxba) && sc->sc_rxba[tid].active)
			bwn_rxba_stop(sc, &sc->sc_rxba[tid], &tail);
		bwn_rxba_deliver(sc, q);
		return;
	}
	if (a[1] == 1 && alen >= 9) {		/* ADDBA response */
		uint16_t status = le16dec(a + 3);

		param = le16dec(a + 5);
		tid = (param >> 2) & 0xf;
		size = param >> 6;
		if (tid != BWN_TXBA_TID || a[2] != sc->sc_txba.token ||
		    sc->sc_txba.state != BWN_TXBA_REQUESTED)
			return;
		if (status != 0 || !sc->sc_ampdutx) {
			sc->sc_txba.state = BWN_TXBA_REFUSED;
			BWN_DPRINTF(sc->sc_dev, "ADDBA response tid %u: "
			    "status %u, TX aggregation off\n", tid, status);
			return;
		}
		if (size == 0 || size > 64)
			size = 64;
		sc->sc_txba.win = size;
		sc->sc_txba.barseq = sc->sc_txba.seq;
		sc->sc_txba.state = BWN_TXBA_ON;
		sc->sc_txba.fails = 0;
		sc->sc_txba.acked = false;
		if (sc->sc_b43 != NULL)
			bwn_b43_ampdu_set(sc->sc_b43, true, size,
			    sc->sc_ap_density);
		/*
		 * Move the AP's window to the session's start. An AP can keep
		 * the reorder window of an earlier session across a
		 * reassociation (DELBA or not) and take the ADDBA's start for
		 * an update; a new start behind that window makes every MPDU
		 * old, block-acked and discarded. A BAR moves the window only
		 * forward (start within 2048 ahead), so the sweep goes the
		 * long way round in quarter steps: from any window one of the
		 * first three is ahead of it, and each later one is 1024 ahead
		 * of the last.
		 */
		for (i = 1; i <= 4; i++)
			bwn_bar_send(sc, (sc->sc_txba.seq + i * 1024) & 0xfff);
		BWN_DPRINTF(sc->sc_dev, "ADDBA response tid %u: win %u, "
		    "density %u, TX aggregation on\n", tid, size,
		    sc->sc_ap_density);
		return;
	}
	if (a[1] != 0 || alen < 9)		/* ADDBA request only */
		return;
	sc->sc_ba_addba++;
	param = le16dec(a + 3);
	timeout = le16dec(a + 5);
	ssn = le16dec(a + 7) >> IEEE80211_SEQ_SEQ_SHIFT;
	tid = (param >> 2) & 0xf;
	size = param >> 6;
	if (size == 0 || size > BWN_BA_WIN)
		size = BWN_BA_WIN;
	/*
	 * Pre-rev-40 cores decline: their fw598 ucode sends no block ack, so
	 * the AP retried every aggregate until it gave up on the station
	 * (BCM43224 on 5 GHz HT: 77% of frames retries, reassociation every
	 * few seconds; declined, MCS 12-15 and 28/22 Mbit/s down/up).
	 */
	accept = sc->sc_ampdu && sc->sc_ht_assoc && sc->sc_d11ac &&
	    tid < __arraycount(sc->sc_rxba);
	if (accept) {
		struct bwn_rxba *ba = &sc->sc_rxba[tid];

		if (ba->active)
			bwn_rxba_stop(sc, ba, &tail);
		ba->start = ssn;
		ba->size = size;
		ba->oldrun = 0;
		ba->active = true;
	}

	r = m_gethdr(M_DONTWAIT, MT_DATA);
	if (r != NULL) {
		rh = mtod(r, struct ieee80211_frame *);
		memset(rh, 0, sizeof(*rh));
		rh->i_fc[0] = IEEE80211_FC0_VERSION_0 | IEEE80211_FC0_TYPE_MGT |
		    IEEE80211_FC0_SUBTYPE_ACTION;
		IEEE80211_ADDR_COPY(rh->i_addr1, wh->i_addr2);
		IEEE80211_ADDR_COPY(rh->i_addr2, ic->ic_myaddr);
		IEEE80211_ADDR_COPY(rh->i_addr3, ic->ic_bss->ni_bssid);
		*(uint16_t *)rh->i_seq = htole16(ic->ic_bss->ni_txseqs[0]++ <<
		    IEEE80211_SEQ_SEQ_SHIFT);
		b = (uint8_t *)(rh + 1);
		b[0] = 3;				/* Block Ack */
		b[1] = 1;				/* ADDBA response */
		b[2] = a[2];				/* dialog token */
		le16enc(b + 3, accept ? 0 : 37);	/* success / declined */
		/* immediate policy, same TID, our window; no A-MSDU */
		le16enc(b + 5, (tid << 2) | 0x0002 | (size << 6));
		le16enc(b + 7, timeout);
		r->m_len = r->m_pkthdr.len = sizeof(*rh) + 9;
		M_SETCTX(r, ieee80211_ref_node(ic->ic_bss));
		IF_ENQUEUE(&ic->ic_mgtq, r);
		if_schedule_deferred_start(&sc->sc_if);
	}
	bwn_rxba_deliver(sc, q);
	BWN_DPRINTF(sc->sc_dev, "ADDBA tid %u ssn %u win %u: %s\n",
	    tid, ssn, size, accept ? "accepted" : "declined");
}

/*
 * TX A-MPDU (hw.bwn.ampdutx), originator side, TID 0 only (best
 * effort). The first QoS data frame on the
 * TID asks the AP for a session (ADDBA request); from the accepted
 * response on, the TID's frames carry our own contiguous sequence numbers
 * (net80211 shares ni_txseqs[0] with management frames, and any gap would
 * stall the AP's reorder window) and go out aggregated by the MAC.
 */
/* An action/control frame of ours onto the management queue. */
static void
bwn_mgt_enqueue(struct bwn_pci_softc *sc, struct mbuf *r)
{
	struct ieee80211com *ic = &sc->sc_ic;

	M_SETCTX(r, ieee80211_ref_node(ic->ic_bss));
	IF_ENQUEUE(&ic->ic_mgtq, r);
	if_schedule_deferred_start(&sc->sc_if);
}

static void
bwn_txba_request(struct bwn_pci_softc *sc)
{
	struct ieee80211com *ic = &sc->sc_ic;
	struct ieee80211_frame *rh;
	struct mbuf *r;
	uint8_t *b;

	/*
	 * The first request of an association is preceded by a DELBA: an AP
	 * still holding a session from the previous association takes the
	 * ADDBA as an update, keeps its old reorder window and drops the new
	 * sequence numbers (EAPOL message 4 among them) as old.
	 */
	if (sc->sc_txba.fresh) {
		sc->sc_txba.fresh = false;
		bwn_delba_send(sc);
	}
	r = m_gethdr(M_DONTWAIT, MT_DATA);
	if (r == NULL)
		return;
	sc->sc_txba.seq = ic->ic_bss->ni_txseqs[BWN_TXBA_TID] & 0xfff;
	sc->sc_txba.token++;
	sc->sc_txba.waited = 0;
	sc->sc_txba.state = BWN_TXBA_REQUESTED;
	rh = mtod(r, struct ieee80211_frame *);
	memset(rh, 0, sizeof(*rh));
	rh->i_fc[0] = IEEE80211_FC0_VERSION_0 | IEEE80211_FC0_TYPE_MGT |
	    IEEE80211_FC0_SUBTYPE_ACTION;
	IEEE80211_ADDR_COPY(rh->i_addr1, ic->ic_bss->ni_bssid);
	IEEE80211_ADDR_COPY(rh->i_addr2, ic->ic_myaddr);
	IEEE80211_ADDR_COPY(rh->i_addr3, ic->ic_bss->ni_bssid);
	*(uint16_t *)rh->i_seq = htole16(ic->ic_bss->ni_txseqs[0]++ <<
	    IEEE80211_SEQ_SEQ_SHIFT);
	b = (uint8_t *)(rh + 1);
	b[0] = 3;				/* Block Ack */
	b[1] = 0;				/* ADDBA request */
	b[2] = sc->sc_txba.token;
	/* immediate policy, the TID, a 64-frame buffer; no A-MSDU */
	le16enc(b + 3, (BWN_TXBA_TID << 2) | 0x0002 | (64 << 6));
	le16enc(b + 5, 0);			/* no timeout */
	le16enc(b + 7, sc->sc_txba.seq << IEEE80211_SEQ_SEQ_SHIFT);
	r->m_len = r->m_pkthdr.len = sizeof(*rh) + 9;
	bwn_mgt_enqueue(sc, r);
	BWN_DPRINTF(sc->sc_dev, "ADDBA request tid %u ssn %u\n",
	    BWN_TXBA_TID, sc->sc_txba.seq);
}

/*
 * End the TX session. net80211 takes the TID's sequence numbers back from
 * where the session left them: the AP's reorder state is at the session's
 * sequence, and frames from behind it are dropped as old. `delba` tells
 * the AP (we are the initiator) when it is us ending it while associated.
 */
void
bwn_txba_stop(struct bwn_pci_softc *sc, int state, bool delba)
{
	struct ieee80211com *ic = &sc->sc_ic;
	bool was_on = sc->sc_txba.state == BWN_TXBA_ON;

	sc->sc_txba.state = state;
	if (sc->sc_b43 != NULL)
		bwn_b43_ampdu_set(sc->sc_b43, false, 1, 0);
	if (!was_on)
		return;
	ic->ic_bss->ni_txseqs[BWN_TXBA_TID] = sc->sc_txba.seq;
	if (delba && ic->ic_state == IEEE80211_S_RUN)
		bwn_delba_send(sc);
}

/* An initiator DELBA for our TX TID to the AP. */
void
bwn_delba_send(struct bwn_pci_softc *sc)
{
	struct ieee80211com *ic = &sc->sc_ic;
	struct ieee80211_frame *rh;
	struct mbuf *r;
	uint8_t *b;

	if ((r = m_gethdr(M_DONTWAIT, MT_DATA)) == NULL)
		return;
	rh = mtod(r, struct ieee80211_frame *);
	memset(rh, 0, sizeof(*rh));
	rh->i_fc[0] = IEEE80211_FC0_VERSION_0 | IEEE80211_FC0_TYPE_MGT |
	    IEEE80211_FC0_SUBTYPE_ACTION;
	IEEE80211_ADDR_COPY(rh->i_addr1, ic->ic_bss->ni_bssid);
	IEEE80211_ADDR_COPY(rh->i_addr2, ic->ic_myaddr);
	IEEE80211_ADDR_COPY(rh->i_addr3, ic->ic_bss->ni_bssid);
	*(uint16_t *)rh->i_seq = htole16(ic->ic_bss->ni_txseqs[0]++ <<
	    IEEE80211_SEQ_SEQ_SHIFT);
	b = (uint8_t *)(rh + 1);
	b[0] = 3;				/* Block Ack */
	b[1] = 2;				/* DELBA */
	le16enc(b + 2, (BWN_TXBA_TID << 12) | 0x0800);	/* initiator */
	le16enc(b + 4, 1);			/* unspecified reason */
	r->m_len = r->m_pkthdr.len = sizeof(*rh) + 6;
	bwn_mgt_enqueue(sc, r);
	BWN_DPRINTF(sc->sc_dev, "DELBA tid %u sent, seq %u\n",
	    BWN_TXBA_TID, sc->sc_txba.seq);
}

/*
 * A frame leaving if_start: is it a QoS data frame of the session? Then it
 * gets the session's next sequence number and goes out aggregated. The
 * first one on the TID asks for the session; a request the AP never
 * answers is repeated after 2000 frames.
 */
bool
bwn_txba_frame(struct bwn_pci_softc *sc, struct mbuf *m)
{
	struct ieee80211_frame *wh = mtod(m, struct ieee80211_frame *);
	uint8_t *p = (uint8_t *)wh;

	/*
	 * Never the 4-way handshake (wl also waits for authorization): its
	 * EAPOL frames are TID 0 QoS data and do not survive a new session.
	 * Neither net80211's authorized flag nor the unicast key is reliable
	 * this early, so in a privacy BSS only protected frames aggregate or
	 * start the session.
	 */
	if (!sc->sc_ampdutx || !BWN_HT_TX(sc) || !sc->sc_d11ac ||
	    m->m_len < 26 ||
	    ((sc->sc_ic.ic_flags & IEEE80211_F_PRIVACY) &&
	    !(wh->i_fc[1] & IEEE80211_FC1_WEP)) ||
	    p[0] != 0x88 ||			/* QoS data, nothing else */
	    (wh->i_fc[1] & (IEEE80211_FC1_DIR_MASK |
	    IEEE80211_FC1_MORE_FRAG)) != IEEE80211_FC1_DIR_TODS ||
	    (le16dec(p + 22) & IEEE80211_SEQ_FRAG_MASK) != 0 ||
	    (p[24] & 0x0f) != BWN_TXBA_TID)
		return false;
	switch (sc->sc_txba.state) {
	case BWN_TXBA_IDLE:
		/*
		 * Not in the first BWN_TXBA_HOLDOFF_S after RUN: an ADDBA while
		 * the AP is still installing keys and opening its own session
		 * can leave it BA-acking our aggregates without forwarding them.
		 */
		if (getticks() - sc->sc_txba.run_ticks <
		    BWN_TXBA_HOLDOFF_S * hz)
			return false;
		bwn_txba_request(sc);
		return false;
	case BWN_TXBA_REQUESTED:
		if (++sc->sc_txba.waited >= 2000)
			sc->sc_txba.state = BWN_TXBA_IDLE;
		return false;
	case BWN_TXBA_ON:
		le16enc(p + 22, sc->sc_txba.seq << IEEE80211_SEQ_SEQ_SHIFT);
		sc->sc_txba.seq = (sc->sc_txba.seq + 1) & 0xfff;
		return true;
	default:
		return false;
	}
}

/*
 * b43's TX status gave an aggregated MPDU up: a Block Ack Request moves
 * the AP's window past it (compressed, start = seq + 1), so the frames
 * behind it are released instead of waiting out the AP's timeout. Runs at
 * IPL_NET from the TX status path, hence the queue rather than a direct
 * transmit.
 */
void
bwn_ampdu_drop(void *cookie, uint16_t seq)
{
	struct bwn_pci_softc *sc = cookie;
	uint16_t ssn = (seq + 1) & 0xfff;

	if (sc->sc_txba.state != BWN_TXBA_ON || sc->sc_ic.ic_state !=
	    IEEE80211_S_RUN || ((ssn - sc->sc_txba.barseq) & 0xfff) == 0 ||
	    ((ssn - sc->sc_txba.barseq) & 0xfff) >= 2048)
		return;			/* not newer than the last BAR */
	sc->sc_txba.barseq = ssn;
	bwn_bar_send(sc, ssn);
}

/* A compressed Block Ack Request for our TX TID, starting at ssn. */
static void
bwn_bar_send(struct bwn_pci_softc *sc, uint16_t ssn)
{
	struct ieee80211com *ic = &sc->sc_ic;
	struct mbuf *r;
	uint8_t *b;

	r = m_gethdr(M_DONTWAIT, MT_DATA);
	if (r == NULL)
		return;
	sc->sc_txba.bars++;
	b = mtod(r, uint8_t *);
	memset(b, 0, 20);
	b[0] = IEEE80211_FC0_VERSION_0 | IEEE80211_FC0_TYPE_CTL | 0x80; /* BAR */
	IEEE80211_ADDR_COPY(b + 4, ic->ic_bss->ni_bssid);
	IEEE80211_ADDR_COPY(b + 10, ic->ic_myaddr);
	le16enc(b + 16, (BWN_TXBA_TID << 12) | 0x0004);	/* compressed */
	le16enc(b + 18, ssn << IEEE80211_SEQ_SEQ_SHIFT);
	r->m_len = r->m_pkthdr.len = 20;
	bwn_mgt_enqueue(sc, r);
}
