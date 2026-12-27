/*	$NetBSD$	*/

/*
 * bwn_crypto.c -- hardware CCMP for bwn(4): net80211 key slots and the
 * RX checks for frames the MAC decrypted.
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
 * Hardware CCMP (hw.bwn.hwcrypto 1 = pairwise, 2 = also group keys).
 * net80211 asks for a slot per key (cs_key_alloc), then sets it; a key
 * whose alloc returns 0 falls back to software (crypto.c:398-409), which
 * is how group keys stay software at 1. Slots: group key id k -> k, the
 * pairwise key -> 4 (bound to the AP in AMT 0). A software key clears its
 * slot so the MAC leaves those frames alone.
 */
#define BWN_KEYIX_PAIRWISE	4

int
bwn_key_alloc(struct ieee80211com *ic, const struct ieee80211_key *k,
    ieee80211_keyix *txix, ieee80211_keyix *rxix)
{
	struct bwn_pci_softc *sc = ic->ic_ifp->if_softc;

	if (k >= &ic->ic_nw_keys[0] && k < &ic->ic_nw_keys[IEEE80211_WEP_NKID]) {
		if (!(k->wk_flags & IEEE80211_KEY_SWCRYPT) &&
		    sc->sc_hwcrypto < 2)
			return 0;
		*txix = *rxix = k - ic->ic_nw_keys;
		return 1;
	}
	*txix = *rxix = BWN_KEYIX_PAIRWISE;
	return 1;
}

int
bwn_key_set(struct ieee80211com *ic, const struct ieee80211_key *k,
    const uint8_t mac[IEEE80211_ADDR_LEN])
{
	struct bwn_pci_softc *sc = ic->ic_ifp->if_softc;

	/* the pairwise key opens the port: carrier now (see bwn_newstate) */
	if (sc->sc_link_wait && ic->ic_bss != NULL &&
	    k == &ic->ic_bss->ni_ucastkey) {
		sc->sc_link_wait = false;
		if_link_state_change(&sc->sc_if, LINK_STATE_UP);
		bwn_boot_mark("wifi: carrier (port open)");
	}
	/* keys installed during a reset come again with the reassociation */
	if (BWN_CHIP_OFF(sc) || k->wk_keyix == IEEE80211_KEYIX_NONE)
		return 1;
	if ((k->wk_flags & IEEE80211_KEY_SWCRYPT) ||
	    k->wk_cipher->ic_cipher != IEEE80211_CIPHER_AES_CCM ||
	    k->wk_keylen != 16) {
		bwn_b43_key_clear(sc->sc_b43, k->wk_keyix);
		return 1;
	}
	if (k->wk_keyix >= IEEE80211_WEP_NKID)	/* a new pairwise key */
		memset(sc->sc_rxpn, 0, sizeof(sc->sc_rxpn));
	bwn_boot_mark(k->wk_keyix >= IEEE80211_WEP_NKID ?
	    "wifi: pairwise key (4-way done)" : "wifi: group key");
	return bwn_b43_key_set(sc->sc_b43, k->wk_keyix, k->wk_key,
	    k->wk_keyix < IEEE80211_WEP_NKID ? NULL : mac) == 0;
}

int
bwn_key_delete(struct ieee80211com *ic, const struct ieee80211_key *k)
{
	struct bwn_pci_softc *sc = ic->ic_ifp->if_softc;

	if (!BWN_CHIP_OFF(sc) && k->wk_keyix != IEEE80211_KEYIX_NONE)
		bwn_b43_key_clear(sc->sc_b43, k->wk_keyix);
	return 1;
}

/* the kernel lock already keeps if_start out while keys change */
void
bwn_key_update(struct ieee80211com *ic)
{
}

/*
 * Does the key net80211 will pick for this protected frame live in
 * hardware? (ieee80211_crypto_decap's choice, ieee80211_crypto.c:631-638.)
 * Such a key has no software AES state, so a frame the MAC did not
 * decrypt must not reach ccmp_decap: it would pass ciphertext up and
 * advance the replay counter.
 */
bool
bwn_rx_key_is_hw(struct bwn_pci_softc *sc, struct mbuf *m)
{
	struct ieee80211com *ic = &sc->sc_ic;
	struct ieee80211_frame *wh = mtod(m, struct ieee80211_frame *);
	struct ieee80211_node *ni = ic->ic_bss;
	struct ieee80211_key *k;
	int hdrlen = ieee80211_hdrspace(ic, wh);

	if (ni == NULL || m->m_len < hdrlen + 4)
		return false;
	k = (IEEE80211_IS_MULTICAST(wh->i_addr1) ||
	    IEEE80211_KEY_UNDEFINED(ni->ni_ucastkey)) ?
	    &ic->ic_nw_keys[mtod(m, uint8_t *)[hdrlen + 3] >> 6] :
	    &ni->ni_ucastkey;
	return !IEEE80211_KEY_UNDEFINED(*k) &&
	    !(k->wk_flags & IEEE80211_KEY_SWCRYPT);
}

/*
 * Per-TID CCMP replay check (802.11-2016 12.5.3.4.4) for unicast frames
 * under the hardware pairwise key, whose PN the MAC has authenticated.
 * net80211 keeps one counter per key, so a TID 6 frame overtaking TID 0
 * frames held for reordering would turn those into replays. A passing
 * frame leaves wk_keyrsc just below its PN, so ccmp_decap's check passes
 * too. Returns true when the frame was dropped.
 */
bool
bwn_rx_replay(struct bwn_pci_softc *sc, struct mbuf *m)
{
	struct ieee80211com *ic = &sc->sc_ic;
	struct ieee80211_frame *wh = mtod(m, struct ieee80211_frame *);
	struct ieee80211_node *ni = ic->ic_bss;
	const uint8_t *iv;
	uint64_t pn;
	int hdrlen;
	u_int tid;

	if (ni == NULL || m->m_len < (int)sizeof(*wh) ||
	    !(wh->i_fc[1] & IEEE80211_FC1_WEP) ||
	    (wh->i_fc[0] & IEEE80211_FC0_TYPE_MASK) != IEEE80211_FC0_TYPE_DATA ||
	    IEEE80211_IS_MULTICAST(wh->i_addr1) ||
	    IEEE80211_KEY_UNDEFINED(ni->ni_ucastkey) ||
	    (ni->ni_ucastkey.wk_flags & IEEE80211_KEY_SWCRYPT) ||
	    ni->ni_ucastkey.wk_cipher->ic_cipher != IEEE80211_CIPHER_AES_CCM)
		return false;
	hdrlen = ieee80211_hdrspace(ic, wh);
	if (m->m_len < hdrlen + IEEE80211_WEP_IVLEN + IEEE80211_WEP_KIDLEN + 4)
		return false;
	iv = mtod(m, const uint8_t *) + hdrlen;
	pn = (uint64_t)iv[0] | (uint64_t)iv[1] << 8 | (uint64_t)iv[4] << 16 |
	    (uint64_t)iv[5] << 24 | (uint64_t)iv[6] << 32 |
	    (uint64_t)iv[7] << 40;
	tid = (wh->i_fc[0] & IEEE80211_FC0_SUBTYPE_QOS) ?
	    ((struct ieee80211_qosframe *)wh)->i_qos[0] & IEEE80211_QOS_TID : 16;
	if (pn <= sc->sc_rxpn[tid]) {
		sc->sc_rx_replay++;
		m_freem(m);
		return true;
	}
	sc->sc_rxpn[tid] = pn;
	ni->ni_ucastkey.wk_keyrsc = pn - 1;
	return false;
}
