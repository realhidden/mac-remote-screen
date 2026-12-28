/* SPDX-License-Identifier: GPL-2.0 */
/* b43-side declarations shared by the generated core and bwn_b43.c. */
#ifndef BWN_B43_PRIV_H
#define BWN_B43_PRIV_H

#include "b43.h"
#include "bwn_b43.h"
#include "bwn_os.h"

/*
 * One RX ring on DMA engine 0. The buffers are a single DMA area, one
 * fixed slot per descriptor; frames are copied out into mbufs, since a
 * frame (up to 38 + 2352 bytes) does not fit a cluster.
 */
#define BWN_RX_SLOTS		256	/* room for a few 64 KB A-MPDUs (~44 MPDUs each) */
#define BWN_RX_SLOTSIZE		4096
struct bwn_rxring {
	bus_dma_tag_t		dmat;
	bus_dmamap_t		descmap, bufmap;
	bus_dma_segment_t	descseg, bufseg;
	void			*desc;		/* struct b43_dmadesc64[] */
	uint8_t			*buf;
	uint16_t		mmio;		/* engine register base */
	int			cur;
	bool			ready;
};

/* One TX ring on DMA engine 1 (AC_BE); header + frame copied per slot. */
#define BWN_TX_SLOTS		64
#define BWN_TX_SLOTSIZE		4096
/* handler entries without a frame in one clock tick: an interrupt storm */
#define BWN_INTR_STORM		100
struct bwn_txring {
	bus_dma_tag_t		dmat;
	bus_dmamap_t		descmap, bufmap;
	bus_dma_segment_t	descseg, bufseg;
	void			*desc;
	uint8_t			*buf;
	uint16_t		mmio;
	int			head, tail, used;
	/*
	 * Given to the engine: `posted` of the `used` slots, up to
	 * `hw_head`, all VHT or all not (`hw_vht`); see bwn_tx_kick().
	 */
	int			hw_head, posted;
	bool			hw_vht;
	bool			vht[BWN_TX_SLOTS];
	bool			ready;
	/*
	 * Per-slot rate, indexed by the slot number the cookie carries.
	 * Driver memory only (no DMA sync); covered by `lock` like the rest
	 * of the ring.
	 */
	uint8_t			rc_rate[BWN_TX_SLOTS];
	/* A-MPDU TX: DMA byte count (a retransmit copies the slot), 0 = not
	 * aggregated else 1 + retransmits so far, and the 802.11 sequence */
	uint16_t		len[BWN_TX_SLOTS];
	uint8_t			agg[BWN_TX_SLOTS];
	uint16_t		aseq[BWN_TX_SLOTS];
	/* host A-MPDUs (BWN_HOST_AMPDU): the rate in the slot's header; on the
	 * first slot of an aggregate its MPDUs; aggregates in flight */
	uint8_t			hrate[BWN_TX_SLOTS];
	uint8_t			nagg[BWN_TX_SLOTS];
	int			nfly;
};

/*
 * A TX outcome the interrupt hands to the kernel-locked softint, which
 * passes it to the BSD side (rate control, OACTIVE, BARs): tx_done, or an
 * aggregated MPDU given up (ampdu_drop, seq).
 */
#define BWN_TXOUT_N		256
#define BWN_TXOUT_DONE		0
#define BWN_TXOUT_DROP		1
struct bwn_txout {
	uint8_t			type, acked, attempts, rate;
	uint16_t		seq;
};
#define BWN_RXQ_MAX		512	/* frames waiting for the softint */

/* A-MPDU TX session state and counters (hw.bwn.ampdustats) */
struct bwn_agg {
	bool			on;
	uint8_t			win;		/* BA window from the ADDBA response */
	uint8_t			density;	/* MPDU start spacing code */
	uint8_t			epoch;		/* TSO prefix byte 2 bit 1 */
	int			lastrate;
	unsigned long		hist[5];	/* aggregate size buckets */
	unsigned long		st, mpdu, acked, retried, dropped,
				badcnt, traced, queued;
};


struct b43_wldev;

int bwn_b43_dma_init(struct b43_wldev *);
int bwn_b43_wireless_core_attach(struct b43_wldev *);
int bwn_b43_wireless_core_init(struct b43_wldev *);
void bwn_b43_wireless_core_start(struct b43_wldev *);
void bwn_b43_adjust_opmode(struct b43_wldev *);
void bwn_b43_set_bssid(struct b43_wldev *, const u8 *);
void bwn_b43_set_slot(struct b43_wldev *, bool shortslot);
int bwn_ac_key_set(struct b43_wldev *, int slot, const u8 *key, const u8 *mac);
void bwn_b43_set_burst(struct b43_wldev *, int fifo, u16 txop_us);

/* bwn_dma.c */
struct bwn_b43;
struct bwn_b43 *bwn_b43_from_dev(struct b43_wldev *);
int bwn_dma_rx_init(struct bwn_b43 *);
void bwn_dma_rx(struct bwn_b43 *, bool uflow);
void bwn_dma_rx_post(struct bwn_b43 *);
u32 bwn_rx_reg_read(struct bwn_b43 *, u16);
void bwn_bmc_init(struct b43_wldev *);
extern int bwn_bmc_loopback;
extern int bwn_ac_elna_gain;
extern int bwn_frame_off;
extern int bwn_toe_prefix;
extern int bwn_frameid_wl;
extern int bwn_tx_force;
extern int bwn_tx_flushread;
extern int bwn_txpwr_loop;
extern int bwn_wlup_mask;
void bwn_b43_set_txidx(struct bwn_b43 *, int idx);
void bwn_b43_crs_apply(struct bwn_b43 *, uint8_t val);
void bwn_b43_pwrdbg(struct bwn_b43 *);
int bwn_dma_alloc(bus_dma_tag_t, bus_size_t, bus_size_t, bus_dmamap_t *,
    bus_dma_segment_t *, void **);
int bwn_dma_tx_init(struct bwn_b43 *);
void bwn_tx_status(struct bwn_b43 *);
void bwn_txout_add(struct bwn_b43 *, int type, bool acked, int attempts,
    int rate, uint16_t seq);
u32 bwn_tx_reg_read(struct bwn_b43 *, u16);
extern int bwn_pawatch_frames;
extern int bwn_pawatch_ms;
void bwn_pawatch_arm(int);
void bwn_pawatch_dump(char *, size_t);

struct bwn_b43 {
	struct b43_wldev	dev;
	struct b43_wl		wl;
	struct ieee80211_hw	hw;
	struct wiphy		wiphy;
	struct ieee80211_channel chan;
	struct b43_bus_dev	busdev;
	struct bcma_bus		bus;
	struct bwn_bcma_host	host;
	struct bwn_pci_ids	pci;
	struct bcma_device	cc, d11, pcie;
	struct bwn_b43_cfg	cfg;
	struct firmware		fw_ucode, fw_iv, fw_ivb;
	struct bwn_rxring	rx;
	struct bwn_txring	tx;
	unsigned long		rx_frames, rx_dropped;
	unsigned long		rx_fullring;	/* full-ring underflows (bwn_dma_rx) */
	unsigned long		irq_watch_entries, irq_lost;	/* intr watchdog */
	/* interrupt storm guard (bwn_b43_intr, bwn_b43_intr_watch) */
	int			storm_tick;
	u_int			storm_n;
	bool			storm_off;
	unsigned long		storms;
	u32			storm_reason, storm_dma[2];
	unsigned long		rx_mcast, rx_mcast_decerr, rx_mcast_dec;
	unsigned long		tx_queued, tx_acked, tx_failed, tx_rc_queued;
	/* TX status diagnosis: suppress reasons (single frames, aggregates)
	 * and outcomes by DMA length (< 300, < 1100, larger) */
	unsigned long		txd_supp[16], txd_aggsupp[16];
	unsigned long		txd_ok[3], txd_fail[3];
	unsigned long		rx_ft[4];	/* good frames by PHY frame type */
	unsigned long		rx_wide;	/* HT/VHT frames at 40 MHz and up */
	unsigned long		rx_htmcs[2][16];	/* HT RX by 20/40 MHz, MCS */
	unsigned long		rx_vhtmcs[3][10];	/* VHT RX by 20/40/80, MCS */
	unsigned long		rx_retry;	/* unicast data RX with Retry set */
	bool			tx_prot;	/* CTS-to-self ahead of OFDM/HT frames */
	/* MAC CRS subband select (0x6c6/0x6c8) as found before the first
	 * 40/80 MHz switch, restored on the way back to 20 */
	bool			ifs_saved;
	u16			ifs_6c6, ifs_6c8;
	struct bwn_agg		agg;
	/*
	 * MP: the interrupt is MPSAFE. `lock` (spin, IPL_NET) covers both
	 * rings, the A-MPDU state and the hand-off below; the interrupt holds
	 * it throughout, if_start's queueing takes it per frame. Received
	 * frames and TX outcomes go to the BSD side from `si`, a softint that
	 * runs with the kernel lock like the rest of net80211.
	 */
	struct bwn_spin		*lock;
	void			*si;
	struct mbuf		*rxq, **rxq_tail;	/* m_nextpkt list */
	u_int			rxq_len;
	unsigned long		rxq_drops;
	struct bwn_txout	txout[BWN_TXOUT_N];
	u_int			txout_head, txout_tail;
	unsigned long		txout_lost;
	/* hw.bwn.prof: TSC cycles and calls per path (BWN_PROF_*) */
	struct { uint64_t cyc; unsigned long n; } prof[BWN_PROF_N];
};

/*
 * Value for a DMA64 RXINDEX/TXINDEX (last-descriptor) register. The 13-bit
 * engines of the 4331 and older take the byte offset into the 8 KiB-aligned
 * ring; the rev 40+ engines compare 16 bits of the descriptor address, so
 * the ring base's low bits are added, as wl/brcmsmac do (ptrbase + offset).
 */
static inline u32
bwn_dma_index(struct b43_wldev *dev, uint64_t ringbase, u_int slot)
{
	u32 off = slot * 16;	/* sizeof(struct b43_dmadesc64); dma.h is not included everywhere */

	if (dev->dev->core_rev >= 40)
		off += lower_32_bits(ringbase);
	return off;
}

#endif
