/*	$NetBSD$	*/

/*
 * bwn_priv.h -- shared between the files of the bwn(4) NetBSD side
 * (if_bwn_pci.c, bwn_*.c): constants, the b43-side knobs and the
 * cross-file functions.
 */

#ifndef _DEV_PCI_BWN_PRIV_H_
#define _DEV_PCI_BWN_PRIV_H_

/*
 * Bring-up and link details: printed in a BWN_DEBUG kernel, otherwise only
 * with boot -x. Same arguments as aprint_normal_dev().
 */
#ifdef BWN_DEBUG
#define BWN_DPRINTF(...)	aprint_normal_dev(__VA_ARGS__)
#else
#define BWN_DPRINTF(...)	aprint_debug_dev(__VA_ARGS__)
#endif

/*
 * aprint plus a cache write-back, so the message buffer that survives a
 * hard reset ends at the last line logged instead of mid-word.
 */
#ifdef BWN_DEBUG
#define BWN_TRACE(sc, ...) do {						\
	aprint_normal_dev((sc)->sc_dev, __VA_ARGS__);			\
	wbinvd();							\
} while (0)
#else
#define BWN_TRACE(sc, ...)	aprint_debug_dev((sc)->sc_dev, __VA_ARGS__)
#endif

/* Defined in b43/ (its headers reach linux/kernel.h, which only the
 * bwn_b43-attribute files may include). */
extern int bwn_bmc_loopback;
extern int bwn_ac_elna_gain;
extern int bwn_frame_off;
extern int bwn_toe_prefix;
extern int bwn_rate_shift;
extern int bwn_hdr_poke[4];
extern char bwn_hdr_dump[512];
extern int bwn_frameid_wl;
extern int bwn_tx_force;
extern int bwn_tx_flushread;
extern int bwn_txpwr_loop;
extern int bwn_ac_txiq5g_a;
extern int bwn_agg_mcl_clr, bwn_agg_mcl_set, bwn_agg_mpdumax,
    bwn_agg_retries, bwn_agg_trace, bwn_tx40, bwn_sgi, bwn_tx_sgi_ap;
extern int bwn_wlup_mask;
void bwn_b43_crs_apply(struct bwn_b43 *, uint8_t val);
void bwn_b43_set_txidx(struct bwn_b43 *, int idx);
void bwn_b43_txiq5g(struct bwn_b43 *, int a);
void bwn_b43_pwrdbg(struct bwn_b43 *);
int bwn_dma_tx_init(struct bwn_b43 *);
extern int bwn_txs_trace_limit;
extern int bwn_pawatch_frames;
extern int bwn_pawatch_ms;
extern void bwn_pawatch_arm(int);
extern void bwn_pawatch_dump(char *, size_t);
extern int bwn_mcl;
extern int bwn_series;
extern int bwn_wlshm;

/* hw.bwn.txmcs values above the pinned MCS 0-15 */
#define BWN_TXMCS_ADAPT		16	/* ladder over MCS 0-7 */
/* TX block-ack session (bwn_txba_*): TID and states */
#define BWN_TXBA_TID		0
#define BWN_TXBA_IDLE		0
#define BWN_TXBA_REQUESTED	1
#define BWN_TXBA_ON		2
#define BWN_TXBA_REFUSED	3
#define BWN_TXBA_HOLDOFF_S	3	/* seconds after RUN before an ADDBA */
#define BWN_TXBA_DEAD		128	/* unacked in a row: give the session up */
#define BWN_TXBA_DEAD0		16	/* the same, a session never acked */
#define BWN_TXMCS_ADAPT2	17	/* ... and two-stream MCS 12-15 */
#define BWN_TXMCS_VHT		32	/* 32 + n: pin VHT MCS n (aggregates) */
#define BWN_TXMCS_VHT2		48	/* 48 + n: the same, two streams */
#define BWN_TXMCS_PINNED_VHT(sc) ((sc)->sc_txmcs >= BWN_TXMCS_VHT)
/*
 * HT/VHT TX rates: only when the association has them. Both TX headers
 * encode HT; VHT and TX aggregation need the rev 40+ (d11ac) header.
 */
#define BWN_HT_TX(sc)	((sc)->sc_ht_assoc)
#define BWN_VHT_TX(sc)	((sc)->sc_vht_assoc && (sc)->sc_d11ac)
/* this net80211 predates action frames */
#ifndef IEEE80211_FC0_SUBTYPE_ACTION
#define IEEE80211_FC0_SUBTYPE_ACTION	0xd0
#endif

#define BWN_HTCAP_IELEN		28	/* id, len, 26 bytes */
#define BWN_VHTCAP_IELEN	14	/* id, len, 12 bytes */
#define BWN_BA_TIMEOUT_MS	30	/* hold a frame behind a hole this long */
#define BWN_SEQ(s)		((s) & 0xfff)

#define BWN_INTRWD_MS	250

#define BWN_CC_BASE			0x18000000	/* chipcommon page */
#define BWN_PCI_BAR0_WIN	0x80

/*
 * The chip is off limits: not brought up, or suspended / being reset (the
 * reset thread sleeps with the chip mid-reset, and net80211, ioctls and
 * timers run meanwhile). Paths that touch registers check this first.
 */
#define BWN_CHIP_OFF(sc)	((sc)->sc_b43 == NULL || (sc)->sc_suspended)

extern int	bwn_htrungs;

int	bwn_reset_request(struct bwn_pci_softc *);

void	bwn_ampdu_drop(void *cookie, uint16_t seq);
int	bwn_b43_bringup(struct bwn_pci_softc *sc);
void	bwn_ba_action(struct bwn_pci_softc *sc, struct mbuf *m);
void	bwn_bcn_htop(struct bwn_pci_softc *sc, struct mbuf *m);
void	bwn_boot_mark(const char *label);
void	bwn_bw_apply(struct bwn_pci_softc *sc);
int	bwn_bw_center(struct bwn_pci_softc *sc, const uint8_t *bssid, int chan, int *bw);
int	bwn_data_rate(struct bwn_pci_softc *sc, struct ieee80211_node *ni, int len);
void	bwn_delba_send(struct bwn_pci_softc *sc);
struct mbuf *	bwn_ht_assocreq(struct bwn_pci_softc *sc, struct mbuf *m);
void	bwn_ht_assocresp(struct bwn_pci_softc *sc, struct mbuf *m);
int	bwn_key_alloc(struct ieee80211com *ic, const struct ieee80211_key *k, ieee80211_keyix *txix, ieee80211_keyix *rxix);
int	bwn_key_delete(struct ieee80211com *ic, const struct ieee80211_key *k);
int	bwn_key_set(struct ieee80211com *ic, const struct ieee80211_key *k, const uint8_t mac[IEEE80211_ADDR_LEN]);
void	bwn_key_update(struct ieee80211com *ic);
int	bwn_mgmt_rate(struct bwn_pci_softc *sc);
int	bwn_newstate(struct ieee80211com *ic, enum ieee80211_state nstate, int arg);
void	bwn_rate_feedback(struct bwn_pci_softc *sc, int rate, bool acked, int attempts);
void	bwn_rate_reset(struct bwn_pci_softc *sc);
void	bwn_rx_deliver(struct bwn_pci_softc *sc, struct mbuf *m, int rssi);
bool	bwn_rx_key_is_hw(struct bwn_pci_softc *sc, struct mbuf *m);
bool	bwn_rx_replay(struct bwn_pci_softc *sc, struct mbuf *m);
bool	bwn_rxba_input(struct bwn_pci_softc *sc, struct mbuf *m, int rssi);
void	bwn_rxba_reset(struct bwn_pci_softc *sc);
void	bwn_rxba_timeout(void *arg);
void	bwn_sysctl_attach_debug(struct bwn_pci_softc *sc, const struct sysctlnode *rnode);
int	bwn_sysctl_htknob(SYSCTLFN_ARGS);
int	bwn_sysctl_txrate(SYSCTLFN_ARGS);
int	bwn_sysctl_txratestate(SYSCTLFN_ARGS);
bool	bwn_txba_frame(struct bwn_pci_softc *sc, struct mbuf *m);
void	bwn_txba_stop(struct bwn_pci_softc *sc, int state, bool delba);
void	bwn_wme_apply(struct bwn_pci_softc *sc);
int	bwn_wme_update(struct ieee80211com *ic);

int	bwn_attach_net80211(struct bwn_pci_softc *sc);
void	bwn_attach_thread(void *arg);
void	bwn_b43_rx(void *cookie, struct mbuf *m, int rssi, int chan, int flags);
void	bwn_b43_tx_done(void *cookie, bool acked, int attempts, int rate);
void	bwn_heal(void *arg);
int	bwn_if_init(struct ifnet *ifp);
int	bwn_if_ioctl(struct ifnet *ifp, u_long cmd, void *data);
void	bwn_if_start(struct ifnet *ifp);
void	bwn_if_stop(struct ifnet *ifp, int disable);
int	bwn_sprom_read(struct bwn_pci_softc *sc);
void	bwn_sysctl_attach(struct bwn_pci_softc *sc);

#endif /* _DEV_PCI_BWN_PRIV_H_ */
