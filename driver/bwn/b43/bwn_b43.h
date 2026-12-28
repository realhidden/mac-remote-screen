/*	$NetBSD$	*/
/*
 * bwn_b43.h - the boundary between the NetBSD driver (if_bwn_pci.c, BSD) and
 * the b43 port (GPL-2.0). NetBSD types only; no Linux compat types cross it.
 */
#ifndef _DEV_PCI_BWN_B43_H_
#define _DEV_PCI_BWN_B43_H_

#include <sys/types.h>
#include <sys/bus.h>

struct bwn_b43;

/*
 * The rate a completion reports when its frame's outcome says nothing
 * about the link: a group address, which is never acknowledged, or a
 * frame the caller did not mark as rate-control feedback. Rates are
 * 2..108 in 500 kb/s units, so 0 is not a rate and cannot be read as one.
 */
#define BWN_TXRC_NONE		0
/* RX flags: the MAC decrypted the frame (CCMP header and MIC left in) */
#define BWN_RXF_DECRYPTED	0x01
/*
 * An HT rate: BWN_RATE_HT | MCS (0-15, 20 MHz, long GI). Legacy rates end
 * at 108, so the bit cannot collide with one.
 */
#define BWN_RATE_HT		0x80
#define BWN_RATE_HT_MCS		0x7f
/*
 * A VHT rate: BWN_RATE_HT | BWN_RATE_VHT | [BWN_RATE_VHT_NSS2] | MCS
 * (0-9), at the tuned channel's bandwidth. Only ever handed down for an
 * aggregated frame (a VHT PPDU is always an A-MPDU); HT MCS stop at 15,
 * so 0xc0 is free.
 */
#define BWN_RATE_VHT		0x40
#define BWN_RATE_IS_VHT(r)	(((r) & 0xc0) == 0xc0)
#define BWN_RATE_VHT_MCS	0x0f
#define BWN_RATE_VHT_NSS2	0x10	/* two spatial streams */
struct mbuf;

struct bwn_b43_core {
	uint32_t	addr;	/* core registers */
	uint32_t	wrap;	/* agent (wrapper) registers */
	uint16_t	id;
	uint8_t		rev;
};

struct bwn_b43_cfg {
	bus_space_tag_t		memt;
	bus_space_handle_t	memh;
	void			*cookie;	/* passed back to the callbacks */
	void	(*conf_write)(void *cookie, int reg, uint32_t val);
	uint32_t (*conf_read)(void *cookie, int reg);
	int	(*load_fw)(void *cookie, const char *name, uint8_t **data,
		    size_t *len);
	void	(*free_fw)(void *cookie, uint8_t *data, size_t len);
	/* a received 802.11 frame (FCS stripped), from a kernel-locked
	 * softint (the hardware interrupt is MPSAFE); flags BWN_RXF_* */
	void	(*rx)(void *cookie, struct mbuf *m, int rssi, int chan,
		    int flags);
/*
 * A transmitted frame's final status, from the same softint. `rate` (500 kb/s
 * units) is the rate this frame went out at, not necessarily the current one,
 * and BWN_TXRC_NONE when the outcome says nothing about the link.
 */
void	(*tx_done)(void *cookie, bool acked, int attempts, int rate);
	/* an aggregated MPDU given up after its retransmits: `seq` is its
	 * 802.11 sequence number, for the BAR that moves the AP's window */
	void	(*ampdu_drop)(void *cookie, uint16_t seq);
	bus_dma_tag_t		dmat;

	struct bwn_b43_core	cc, d11, pcie;
	uint16_t		chip_id;
	uint8_t			chip_rev;
	uint8_t			chip_pkg;
	uint16_t		pci_vendor;
	uint16_t		pci_device;
	uint16_t		board_vendor;	/* PCI subsystem vendor */
	uint16_t		board_type;	/* PCI subsystem device */
	const uint16_t		*sprom;		/* raw SPROM/OTP words */
	size_t			sprom_words;
};

/* Gather hardware info, reset the core, allocate the PHY. */
struct bwn_b43 *bwn_b43_attach(const struct bwn_b43_cfg *);
/* Firmware, chip init, PHY init on the current channel. */
int	bwn_b43_init(struct bwn_b43 *);
/* After S3: the core is powered but empty; init and start again. */
int	bwn_b43_resume(struct bwn_b43 *, bool promisc);
void	bwn_b43_quiesce(struct bwn_b43 *);
/*
 * Tune to a channel. `ghz5` selects the band: 1-14 are 2 GHz, and the 5 GHz
 * UNII channels (36-165) need `ghz5` set. Returns -EINVAL for a channel
 * outside the requested band.
 */
int	bwn_b43_set_channel(struct bwn_b43 *, int ch, bool ghz5);
/*
 * The same on a 40 or 80 MHz channel (5 GHz, corerev >= 40): primary `ch`
 * inside the block centered on `center` (e.g. 36 in 38 or 42). bw 20
 * ignores `center`.
 */
int	bwn_b43_set_channel_bw(struct bwn_b43 *, int ch, bool ghz5, int bw,
	    int center);
/* The tuned chanspec's bandwidth in MHz (20/40/80). */
int	bwn_b43_bw(struct bwn_b43 *);
/* Good HT/VHT RX frames at 40 MHz and wider (PLCP CBW bits). */
unsigned long	bwn_b43_rx_wide(struct bwn_b43 *);
/* hw.bwn.prof slots: the interrupt handler, its RX and TX-status parts,
 * if_start's whole loop, net80211's encap+encrypt, and bwn_b43_tx() */
#define BWN_PROF_INTR	0
#define BWN_PROF_RX	1
#define BWN_PROF_TXS	2
#define BWN_PROF_START	3
#define BWN_PROF_ENCAP	4
#define BWN_PROF_QTX	5
#define BWN_PROF_N	6

/* hw.bwn.prof: per-path TSC timing; text, optionally reset after. */
void	bwn_b43_prof_add(struct bwn_b43 *, int slot, uint64_t cyc);
void	bwn_b43_prof(struct bwn_b43 *, char *, size_t, bool reset);
/* HT RX MCS histogram by bandwidth and the Retry-bit count, as text. */
void	bwn_b43_rx_mcs(struct bwn_b43 *, char *, size_t);
void	bwn_b43_bmc_reinit(struct bwn_b43 *);
/* Start the MAC: RX filter (promisc: every BSS), IRQ mask, MAC enable. */
void	bwn_b43_start(struct bwn_b43 *, bool promisc);
/* Program the BSSID the MAC filters group frames by (NULL clears it). */
void	bwn_b43_bssid(struct bwn_b43 *, const uint8_t *);
/* Interrupt handler; returns 1 when the interrupt was ours. */
int	bwn_b43_intr(struct bwn_b43 *);
void	bwn_b43_intr_watch(struct bwn_b43 *);
/* Queue an 802.11 frame (no FCS) at a rate in 500 kb/s units; copied.
 * `rc` marks the frame as rate-control feedback: the caller wants to know
 * whether it was acknowledged. Only true for unicast data frames - a
 * group address is never acknowledged, so its outcome is not evidence of
 * anything, and a management frame is not evidence about the data rate. */
int	bwn_b43_tx(struct bwn_b43 *, struct mbuf *, int rate,
	    bool noack, bool rc, int keyslot);
/*
 * A-MPDU TX (hw.bwn.ampdutx): a QoS data frame of the block-ack session,
 * its 802.11 sequence number already set by the caller. The MAC aggregates
 * consecutive ones; the TX status reports a block-ack bitmap, and missing
 * MPDUs are retransmitted (same sequence) or given up (ampdu_drop).
 */
int	bwn_b43_tx_ampdu(struct bwn_b43 *, struct mbuf *, int rate, bool rc,
	    int keyslot);
/* Session up (win = the AP's BA window, density = MPDU spacing code) or down. */
void	bwn_b43_ampdu_set(struct bwn_b43 *, bool on, int win, int density);
void	bwn_b43_ampdu_stats(struct bwn_b43 *, char *, size_t);
/* Free TX ring slots: if_start stops dequeuing at 0 instead of dropping. */
int	bwn_b43_tx_space(struct bwn_b43 *);
/* ERP protection in use: OFDM/HT frames get CTS-to-self (wl's rule). */
void	bwn_b43_set_prot(struct bwn_b43 *, bool);
/*
 * Hardware CCMP keys (corerev >= 40): a 16-byte key into slot 0-3 (group,
 * slot = key id, mac NULL) or 4+ (pairwise, bound to `mac`); clear empties
 * a slot. Frames name the slot in bwn_b43_tx*(keyslot), -1 for none.
 */
int	bwn_b43_key_set(struct bwn_b43 *, int slot, const uint8_t *key,
	    const uint8_t *mac);
void	bwn_b43_key_clear(struct bwn_b43 *, int slot);
/* BSS allows the short slot (2.4 GHz ERP); 5 GHz is always short. */
void	bwn_b43_shortslot(struct bwn_b43 *, bool);
/* TX burst TXOP in us (EDCF on, frames SIFS-spaced); 0 = plain DCF. */
void	bwn_b43_txop(struct bwn_b43 *, int txop_us);
/* Hold TX back while the Bluetooth radio claims the air. */
void	bwn_b43_btcoex(struct bwn_b43 *, bool);
/* The microcode's own counters (16 bits each, they wrap), for hw.bwn.radio. */
void	bwn_b43_radio_diag(struct bwn_b43 *, char *, size_t);
/* Good RX frames by PHY frame type (CCK, OFDM, HT, VHT). */
void	bwn_b43_rx_ft(struct bwn_b43 *, unsigned long *);
/* RX counters. */
void	bwn_b43_rx_stats(struct bwn_b43 *, unsigned long *, unsigned long *);
void	bwn_b43_mcast_stats(struct bwn_b43 *, unsigned long *, unsigned long *,
	    unsigned long *);
unsigned long	bwn_b43_tx_rc_queued(struct bwn_b43 *);
void	bwn_b43_tx_stats(struct bwn_b43 *, unsigned long *, unsigned long *,
	    unsigned long *);
void	bwn_b43_tx_diag(struct bwn_b43 *, char *, size_t);
/* TX stall watch: frames on the ring, TX statuses processed so far. */
void	bwn_b43_tx_progress(struct bwn_b43 *, u_int *, unsigned long *);
/*
 * Snapshot of the interrupt path, exported as hw.bwn.intrstats. `entries`
 * counts every call that got far enough to read the IRQ reason register;
 * `early` counts the calls that returned before dispatching anything
 * (device not started, reason 0xffffffff, or nothing set in reason & mask).
 */
/*
 * The N-PHY cores whose A-MPDUs the host builds (brcmsmac's AMPDU_AGG_HOST,
 * tried on the BCM43224, rev 23); from rev 40 the MAC does.
 */
#define BWN_HOST_AMPDU(rev)	((rev) == 17 || (rev) == 20 || (rev) == 22 || \
				 (rev) == 23)

struct bwn_irq_stats {
	unsigned long entries;
	unsigned long early;
	unsigned long lost;	/* lost MSIs the watchdog ran the handler for */
	uint32_t reason;
	uint32_t mask;
	uint32_t dma_reason[6];
	/*
	 * Live chip state, read through the driver's window-switching path (a
	 * userland BAR0 mmap reads whatever core the movable window maps).
	 * `mask_read` is the hardware mask, `mask` what the driver wrote.
	 */
	uint32_t mask_read;
	uint32_t txctl;
	uint32_t txindex;
	uint32_t txstatus;
	uint32_t txerror;
	uint32_t xmitstat[4];
	uint32_t ring_head;	/* driver's next slot to fill */
	uint32_t ring_tail;	/* driver's next slot to retire */
	uint32_t ring_used;
	uint32_t rxstatus;
	uint32_t rxindex;
	uint32_t rx_cur;	/* driver's next RX slot to consume */
	unsigned long rx_fullring;
};
void	bwn_b43_irq_stats(struct bwn_b43 *, struct bwn_irq_stats *);
/* Bus-level identity after attach, for logging. */
void	bwn_b43_describe(struct bwn_b43 *, char *, size_t);

#endif /* !_DEV_PCI_BWN_B43_H_ */
