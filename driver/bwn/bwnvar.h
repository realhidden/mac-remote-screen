/*	$NetBSD$	*/

/*
 * bwnvar.h -- softc for the bwn(4) BCM43xx PCI driver: bus resources, EROM
 * scan, chip/PHY identification, the net80211 interface and the data path
 * state above the b43 port.
 */

#ifndef _DEV_PCI_BWNVAR_H_
#define _DEV_PCI_BWNVAR_H_

#include <sys/param.h>
#include <sys/device.h>
#include <sys/mutex.h>

#include <net/if.h>
#include <net/if_ether.h>
#include <net80211/ieee80211.h>
#include <net80211/ieee80211_var.h>

#include <dev/pci/pcivar.h>

#include "bwn_rate11g.h"

struct bwn_node;
struct bwn_b43;

/*
 * Ladder entries: the eight 802.11a OFDM rates, or with HT TX MCS 0-7 and
 * the two-stream 12-15 above them (rate order).
 */
#define BWN_RATE_LADDER	16

/*
 * One RX block-ack session (A-MPDU from the AP on one TID): the reorder
 * window. Held frames sit at seq % BWN_BA_WIN; the window never exceeds
 * that, so a slot is never shared.
 */
#define BWN_BA_WIN	64
struct bwn_rxba {
	bool		active;
	uint16_t	start;			/* window start (802.11 seq) */
	uint16_t	size;			/* <= BWN_BA_WIN */
	u_int		nheld;
	u_int		oldrun;			/* consecutive frames before the window */
	struct mbuf	*m[BWN_BA_WIN];
	int		rssi[BWN_BA_WIN];
	int		held_at[BWN_BA_WIN];	/* getticks() when held */
};

/* One backplane core, from the EROM walk. */
struct bwn_core {
	uint16_t	id;
	uint8_t		rev;
	uint8_t		nmw;	/* master wrappers */
	uint32_t	addr;	/* registers */
	uint32_t	wrap;	/* agent */
};

struct bwn_pci_softc {
	device_t		sc_dev;

	pci_chipset_tag_t	sc_pc;
	pcitag_t		sc_tag;

	bus_space_tag_t		sc_memt;
	bus_space_handle_t	sc_memh;
	bus_size_t		sc_memsz;

	pcireg_t		sc_pci_id;
	pcireg_t		sc_pci_subsys;

	/* Filled by the EROM scan */
	uint32_t		sc_chipid;	/* chipcommon ID register */
	uint32_t		sc_d11_base;	/* 802.11 MAC core registers */
	struct bwn_core		sc_cores[16];
	u_int			sc_ncores;

	struct bwn_b43		*sc_b43;	/* the b43 port, once up */
	struct pci_attach_args	sc_pa;
	pci_intr_handle_t	*sc_pihp;
	void			*sc_ih;
	u_int			sc_rxlog;	/* frames logged before net80211 */
	/* 1 = log every received frame, not just the first 16. */
	bool			sc_rxdbg;
	struct callout		sc_scan_ch;
	struct callout		sc_heal_ch;
	struct callout		sc_intrwd_ch;	/* lost-MSI watchdog */
	u_int			sc_heal_fail;	/* unicast data frames unacked in a row */
	bool			sc_heal_done;	/* the one-shot restart was used */
	int			sc_curchan;
	/*
	 * Band of sc_curchan: a channel number alone does not tell whether a
	 * retune is needed, as b43 picks the PHY path from the band.
	 */
	bool			sc_curband5;
	/* hw.bwn.forcechan: tune here and stay, ignoring net80211; 0 = follow */
	int			sc_forcechan;
	int			sc_only5g;
	int			sc_txidx;
	int			sc_crsforce;
	unsigned long		sc_rx_mcast_up;
	u_int			sc_txrej_logged;	/* debug: TX rejections logged */

	/* Filled by the PHY identification */
	uint8_t			sc_phy_type;	/* B43_PHYTYPE_* */
	uint8_t			sc_phy_ver;
	uint8_t			sc_phy_rev;
	uint8_t			sc_nphy_rev;

	struct ieee80211com	sc_ic;
	/*
	 * ethercom, not a bare ifnet: ieee80211_ifattach() -> ether_ifattach()
	 * treats the ifnet as the head of a struct ethercom and writes the ec_*
	 * fields past it.
	 */
	struct ethercom		sc_ec;
#define sc_if			sc_ec.ec_if
	bool			sc_attached;
	bool			sc_if_up;
	/* S3: the chip lost firmware and state; interrupts are ignored */
	bool			sc_suspended;
	bool			sc_resume_up;	/* the interface was running when we went down */
	/* TX stall watchdog (bwn_tx_watch) and the chip reset it starts */
	bool			sc_resetting;
	u_int			sc_txwd_ticks;	/* watchdog periods without a TX status */
	unsigned long		sc_txwd_done;	/* TX statuses at the last check */
	int			sc_txwd_last;	/* getticks() of the last reset */
	/* MSI capability (ctl, address, data words), which pci(4) does not restore */
	int			sc_msi_off;
	pcireg_t		sc_msi_save[4];

	/*
	 * net80211's own defaults for the hooks we replace, saved so teardown can
	 * put them back. if_iwi.c does the same (sc_node_free, sc_newstate).
	 */
	int			(*sc_newstate)(struct ieee80211com *,
			    enum ieee80211_state, int);
	struct sysctllog	*sc_sysctllog;

	/* SPROM / OTP (read at runtime attach) */
	uint16_t		sc_sprom[234];
	uint8_t			sc_sprom_rev;
	size_t			sc_sprom_words;
	uint8_t			sc_macaddr[ETHER_ADDR_LEN];
	uint16_t		sc_boardrev;
	uint32_t		sc_boardflags;
	uint8_t			sc_antavail_bg;

	/*
	 * TX data rate adaptation; see bwn_data_rate(). The rate is a per-frame
	 * argument down to the TX header, so this state is only the choice of
	 * rate and the bookkeeping that keeps it conservative.
	 */
	uint8_t		sc_rate_rates[BWN_RATE_LADDER];	/* b43 units */
	uint8_t		sc_rate_ridx[BWN_RATE_LADDER];	/* index in ni_rates[] */
	uint8_t		sc_rate_nrates;	/* ladder entries in use, ascending */
	uint8_t		sc_rate_idx;	/* the entry in use */
	bool		sc_rate_valid;	/* the ladder is the current BSS's */
	bool		sc_rate_11g;	/* legacy rates: sc_11g decides */
	struct bwn_11g	sc_11g;
	unsigned int	sc_rate_wn;	/* frames in the current window */
	unsigned int	sc_rate_wsum;	/* tries in the current window */
	unsigned int	sc_rate_good;	/* consecutive clean windows */
	unsigned int	sc_rate_upneed;	/* acks needed for the next step up */
	unsigned int	sc_rate_quiet;	/* frames before a change is allowed */
	unsigned int	sc_rate_penalty;	/* 0..BWN_RATE_PENALTY_MAX */
	unsigned long	sc_rate_up;	/* step-up transitions */
	unsigned long	sc_rate_down;	/* step-down transitions */
	unsigned long	sc_rate_fb_done, sc_rate_fb_rate, sc_rate_fb_match;
	/* hw.bwn.txrate: pin the data rate instead of adapting. */
	int		sc_rate_force;

	/*
	 * 802.11n. net80211 here predates HT, so the driver adds the HT
	 * capability element to the association request, reads the AP's
	 * answer, answers ADDBA itself and reorders A-MPDU subframes before
	 * net80211 sees them. Each piece is a sysctl, effective on the next
	 * association (ifconfig down; up).
	 */
	int		sc_wme;		/* hw.bwn.wme: negotiate WME/QoS */
	int		sc_ht;		/* hw.bwn.ht: RX streams 1/2, |0x10 SGI */
	int		sc_ampdu;	/* hw.bwn.ampdu: accept RX A-MPDU */
	int		sc_txmcs;	/* hw.bwn.txmcs: -1 legacy, 0-15, 16/17 adapt */
	int		sc_txop;	/* hw.bwn.txop: TX burst TXOP, us; 0 off */
	int		sc_btcoex;	/* hw.bwn.btcoex */
	int		sc_ampdutx;	/* hw.bwn.ampdutx: TX A-MPDU on TID 0 */
	int		sc_bw;		/* hw.bwn.bw: widest 5 GHz channel, MHz */
	int		sc_vhttx;	/* hw.bwn.vhttx: VHT rates for A-MPDU TX */
	int		sc_vhtmax;	/* hw.bwn.vhtmax: highest VHT TX MCS */
	int		sc_hwcrypto;	/* hw.bwn.hwcrypto: CCMP in the MAC */
	unsigned long	sc_rx_hwdec, sc_rx_undec;	/* hw decrypted / dropped */
	/* per-TID CCMP replay counters for the pairwise hardware key (16 =
	 * non-QoS); net80211 keeps one per key */
	uint64_t	sc_rxpn[17];
	unsigned long	sc_rx_replay;
	bool		sc_link_wait;	/* RUN in a WPA BSS, no pairwise key yet */
	bool		sc_vht_assoc;	/* the AP answered with VHT Capabilities */
	uint8_t		sc_ap_vhtmax;	/* its highest one-stream RX MCS (7-9) */
	uint8_t		sc_ap_vhtmax2;	/* two streams: 7-9, 0 = no 2SS RX */
	int		sc_vhtnss;	/* hw.bwn.vhtnss: VHT TX streams 1-2 */
	uint8_t		sc_ap_htop1;	/* the AP's HT Operation byte 1 */
	/* HT Operation byte 1 (| 0x80) by BSSID, from beacons/probe resps */
	struct {
		uint8_t		bssid[IEEE80211_ADDR_LEN];
		uint8_t		htop1;
		uint8_t		vhtw, vhtc;	/* VHT Operation width, seg 0 */
	} sc_bcn[8];
	u_int		sc_bcn_next;
	uint8_t		sc_ap_density;	/* the AP's HT MPDU density code */
	/* our TX block-ack session (originator), TID BWN_TXBA_TID */
	struct {
		int		state;	/* BWN_TXBA_* */
		uint8_t		token;
		uint16_t	seq;	/* next 802.11 sequence number */
		uint16_t	win;
		u_int		waited;	/* frames since the request */
		uint16_t	barseq;	/* last BAR's start sequence */
		bool		fresh;	/* no request yet in this association */
		int		run_ticks;	/* getticks() at RUN */
		unsigned long	bars;
		u_int		fails;	/* rate-control frames unacked in a row */
		bool		acked;	/* the session has had an ack */
	} sc_txba;
	bool		sc_ht_assoc;	/* the AP took our HT capability */
	bool		sc_d11ac;	/* rev 40+: d11ac TX header and ucode */
	bool		sc_hostagg;	/* BWN_HOST_AMPDU(): the host builds A-MPDUs */
	uint8_t		sc_ap_mcs[2];	/* the AP's RX MCS bitmap, MCS 0-15 */
	struct bwn_rxba	sc_rxba[8];
	struct callout	sc_rxba_ch;
	unsigned long	sc_ba_addba, sc_ba_delba, sc_ba_old, sc_ba_dup,
			sc_ba_skip, sc_ba_held, sc_amsdu;

};

#endif /* !_DEV_PCI_BWNVAR_H_ */
