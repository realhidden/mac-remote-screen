// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * bwn_dma.c - the 64-bit DMA receive path and the interrupt handler, on
 * NetBSD bus_dma(9) and mbufs. Register layout, descriptor format, address
 * translation and RX header parsing follow Linux b43 dma.c / xmit.c /
 * main.c (v6.6.151); the buffer management is native.
 *
 *  Copyright (C) 2005-2007 Michael Buesch <m@bues.ch>
 *  Copyright (C) 2005 Stefano Brivio <st3@riseup.net>
 *  Copyright (C) 2005, 2006 Danny van Dyk <kugelfang@gentoo.org>
 */

#ifdef _KERNEL_OPT
#include "opt_bwn.h"
#endif
#include "b43.h"
#include "main.h"
#include "dma.h"
#include "xmit.h"
#include "bwn_b43_priv.h"

#include <sys/mbuf.h>
#include <machine/cpufunc.h>
#include <machine/cpu_counter.h>

/* BWN_DEBUG: printed and flushed, so it survives a hard reset in the kept message buffer. */
#ifdef BWN_DEBUG
#define BWN_DTRACE(...) do { printf("bwn: " __VA_ARGS__); wbinvd(); } while (0)
#else
#define BWN_DTRACE(...) do { } while (0)
#endif
static u_int bwn_intr_traced;

/*
 * Frame offset = the hardware RX header the engine skips in each buffer.
 * wl wlc_bmac_attach: hwrxoff = D11REV_GE(corerev, 40) ? WL_HWRXOFF_AC(40)
 * : WL_HWRXOFF(38); b43's FW598 constant is the pre-AC value.
 */
#define BWN_RX_FO	(dev->dev->core_rev >= 40 ? 40 : B43_DMA0_RX_FW598_FO)
#define BWN_FCS_LEN	4

/* b43_dma_address(): 64-bit engines on a BCMA PCIe host take the
 * translation bits in the high address word. */
static inline u32 bwn_dma_lo(struct b43_wldev *dev, uint64_t a)
{
	return lower_32_bits(a);
}

static inline u32 bwn_dma_hi(struct b43_wldev *dev, uint64_t a)
{
	return (upper_32_bits(a) & ~SSB_DMA_TRANSLATION_MASK) |
	    dev->dma.translation;
}

static inline void bwn_rx_write(struct bwn_b43 *b, u16 off, u32 val)
{
	b43_write32(&b->dev, b->rx.mmio + off, val);
}

static inline u32 bwn_rx_read(struct bwn_b43 *b, u16 off)
{
	return b43_read32(&b->dev, b->rx.mmio + off);
}

static void bwn_rx_fill(struct bwn_b43 *b, int slot)
{
	struct b43_dmadesc64 *d = (struct b43_dmadesc64 *)b->rx.desc + slot;
	uint64_t pa = b->rx.bufmap->dm_segs[0].ds_addr +
	    (uint64_t)slot * BWN_RX_SLOTSIZE;
	u32 ctl0 = 0, ctl1;
	struct b43_rxhdr_fw4 *hdr;

	/* b43_poison_rx_buffer(): a zero length marks "not written yet" */
	hdr = (struct b43_rxhdr_fw4 *)(b->rx.buf + slot * BWN_RX_SLOTSIZE);
	hdr->frame_len = 0;

	if (slot == BWN_RX_SLOTS - 1)
		ctl0 |= B43_DMA64_DCTL0_DTABLEEND;
	ctl1 = (BWN_RX_SLOTSIZE - 16) & B43_DMA64_DCTL1_BYTECNT;
	d->control0 = cpu_to_le32(ctl0);
	d->control1 = cpu_to_le32(ctl1);
	d->address_low = cpu_to_le32(bwn_dma_lo(&b->dev, pa));
	d->address_high = cpu_to_le32(bwn_dma_hi(&b->dev, pa));
}

int bwn_dma_alloc(bus_dma_tag_t dmat, bus_size_t size, bus_size_t align,
			 bus_dmamap_t *map, bus_dma_segment_t *seg, void **kva)
{
	int nseg, err;

	if ((err = bus_dmamem_alloc(dmat, size, align, 0, seg, 1, &nseg,
	    BUS_DMA_WAITOK)) != 0)
		return err;
	if ((err = bus_dmamem_map(dmat, seg, 1, size, kva,
	    BUS_DMA_WAITOK | BUS_DMA_COHERENT)) != 0)
		return err;
	if ((err = bus_dmamap_create(dmat, size, 1, size, 0, BUS_DMA_WAITOK,
	    map)) != 0)
		return err;
	return bus_dmamap_load(dmat, *map, *kva, size, NULL, BUS_DMA_WAITOK);
}

/* b43_dmacontroller_rx_reset() */
static int bwn_rx_reset(struct bwn_b43 *b)
{
	int i;

	bwn_rx_write(b, B43_DMA64_RXCTL, 0);
	for (i = 0; i < 10; i++) {
		if ((bwn_rx_read(b, B43_DMA64_RXSTATUS) & B43_DMA64_RXSTAT) ==
		    B43_DMA64_RXSTAT_DISABLED)
			return 0;
		DELAY(1000);
	}
	b43err(b->dev.wl, "DMA RX reset timed out\n");
	return -ENODEV;
}

/*
 * b43_dma_init() for the receive side: the translation bits, one ring on
 * engine 0 with 8K-aligned descriptor memory (the address-bit-12 errata),
 * then dmacontroller_setup().
 */
int bwn_dma_rx_init(struct bwn_b43 *b)
{
	struct b43_wldev *dev = &b->dev;
	struct bwn_rxring *r = &b->rx;
	u32 value;
	int i, err;

	if (!(bcma_aread32(dev->dev->bdev, BCMA_IOST) & BCMA_IOST_DMA64)) {
		b43err(dev->wl, "no 64-bit DMA engine\n");
		return -ENODEV;
	}
	dev->dma.translation = bcma_core_dma_translation(dev->dev->bdev);
	dev->dma.translation_in_low = false;
	/* b43_dma_init(): parity is disabled on BCMA ("find out which SSB
	 * devices need disabling parity"); with it on, the descriptor fetch
	 * fails with a PCI descriptor error. */
	dev->dma.parity = false;

	r->mmio = B43_MMIO_DMA64_BASE0;
	if (!r->ready) {
		r->dmat = b->cfg.dmat;
		if ((err = bwn_dma_alloc(r->dmat, B43_DMA64_RINGMEMSIZE,
		    B43_DMA64_RINGMEMSIZE, &r->descmap, &r->descseg,
		    &r->desc)) != 0 ||
		    (err = bwn_dma_alloc(r->dmat,
		    BWN_RX_SLOTS * BWN_RX_SLOTSIZE, PAGE_SIZE, &r->bufmap,
		    &r->bufseg, (void **)&r->buf)) != 0) {
			b43err(dev->wl, "RX DMA allocation failed: %d\n", err);
			return -err;
		}
		r->ready = true;
	}

	if ((err = bwn_rx_reset(b)) != 0)
		return err;

	memset(r->desc, 0, B43_DMA64_RINGMEMSIZE);
	for (i = 0; i < BWN_RX_SLOTS; i++)
		bwn_rx_fill(b, i);
	bus_dmamap_sync(r->dmat, r->bufmap, 0, BWN_RX_SLOTS * BWN_RX_SLOTSIZE,
	    BUS_DMASYNC_PREREAD);
	bus_dmamap_sync(r->dmat, r->descmap, 0, B43_DMA64_RINGMEMSIZE,
	    BUS_DMASYNC_PREWRITE);
	r->cur = 0;

	value = (BWN_RX_FO << B43_DMA64_RXFROFF_SHIFT) | B43_DMA64_RXENABLE;
	if (!dev->dma.parity)
		value |= B43_DMA64_RXPARITYDISABLE;
	if (dev->dev->core_rev >= 40) {
		/*
		 * Ring base and index before enable, as wl's _dma_rxinit():
		 * the rev 40+ engine prefetches descriptors as soon as it is
		 * enabled. The index is the last slot; wl never points past
		 * nrxd - 1. dmactl for the 4360 on PCI: PC_16, PT_8, BL_128.
		 */
		bwn_rx_write(b, B43_DMA64_RXRINGLO,
		    bwn_dma_lo(dev, r->descmap->dm_segs[0].ds_addr));
		bwn_rx_write(b, B43_DMA64_RXRINGHI,
		    bwn_dma_hi(dev, r->descmap->dm_segs[0].ds_addr));
		bwn_rx_write(b, B43_DMA64_RXINDEX,
		    bwn_dma_index(dev, r->descmap->dm_segs[0].ds_addr,
		    BWN_RX_SLOTS - 1));
		value |= (3 << 18) | (3 << 21) | (3 << 24);
		bwn_rx_write(b, B43_DMA64_RXCTL, value);
	} else {
		/*
		 * The 13-bit engines as b43's dmacontroller_setup(): enable,
		 * then ring base, then the index one past the end (every
		 * descriptor free). The rev 40+ order and index left the
		 * BCM43224 with no descriptor at all: RX
		 * underflowed for good, an interrupt storm.
		 */
		bwn_rx_write(b, B43_DMA64_RXCTL, value);
		bwn_rx_write(b, B43_DMA64_RXRINGLO,
		    bwn_dma_lo(dev, r->descmap->dm_segs[0].ds_addr));
		bwn_rx_write(b, B43_DMA64_RXRINGHI,
		    bwn_dma_hi(dev, r->descmap->dm_segs[0].ds_addr));
		bwn_rx_write(b, B43_DMA64_RXINDEX,
		    bwn_dma_index(dev, r->descmap->dm_segs[0].ds_addr,
		    BWN_RX_SLOTS));
	}
	/* See docs/core.md, "DMA rings". */

	b43info(dev->wl, "RX DMA: %d slots, ring at 0x%08llx, translation "
	    "0x%08x\n", BWN_RX_SLOTS,
	    (unsigned long long)r->descmap->dm_segs[0].ds_addr,
	    dev->dma.translation);
	return 0;
}

/* b43_rx(): header to (mbuf, rssi, channel), handed to the NetBSD side. */
static void bwn_rx_frame(struct bwn_b43 *b, const uint8_t *slotbuf, u16 len)
{
	struct b43_wldev *dev = &b->dev;
	const struct b43_rxhdr_fw4 *rxhdr = (const void *)slotbuf;
	const uint8_t *frame = slotbuf + BWN_RX_FO;
	u16 phystat0, chanstat, chanid;
	u32 macstat;
	int padding, rssi, flen;
	struct mbuf *m;

	phystat0 = le16_to_cpu(rxhdr->phy_status0);
	macstat = le32_to_cpu(rxhdr->format_598.mac_status);
	chanstat = le16_to_cpu(rxhdr->format_598.channel);

	{
		/* group-addressed: addr1 (after PLCP + padding) has the I/G bit */
		int pad0 = (macstat & B43_RX_MAC_PADDING) ? 2 : 0;
		const uint8_t *a1 = frame + pad0 + sizeof(struct b43_plcp_hdr6) + 4;
		if (len >= pad0 + sizeof(struct b43_plcp_hdr6) + 10 && (a1[0] & 1)) {
			b->rx_mcast++;
			if (macstat & B43_RX_MAC_DECERR)
				b->rx_mcast_decerr++;
			if (macstat & B43_RX_MAC_DEC)
				b->rx_mcast_dec++;
		}
	}
	if (macstat & (B43_RX_MAC_FCSERR | B43_RX_MAC_DECERR) ||
	    phystat0 & (B43_RX_PHYST0_PLCPHCF | B43_RX_PHYST0_PLCPFV)) {
		b->rx_dropped++;
		return;
	}
	padding = (macstat & B43_RX_MAC_PADDING) ? 2 : 0;
	flen = (int)len - padding - (int)sizeof(struct b43_plcp_hdr6) -
	    BWN_FCS_LEN;
	if (flen < 2 + 2 + 6) {
		b->rx_dropped++;
		return;
	}
	/* PhyRxStatus_0 frame type: CCK, OFDM, HT (mixed), VHT */
	b->rx_ft[phystat0 & 3]++;
	/* frame bandwidth from the PLCP (wl wlc_recv_compute_rspec): HT-SIG
	 * byte 0 bit 7 = 40 MHz, VHT-SIG-A1 bits 1:0 = 20/40/80/160 */
	if (((phystat0 & 3) == 2 && (frame[padding] & 0x80)) ||
	    ((phystat0 & 3) == 3 && (frame[padding] & 3) != 0))
		b->rx_wide++;
	/* HT MCS 0-15 by bandwidth (hw.bwn.rxmcs) */
	if ((phystat0 & 3) == 2 && (frame[padding] & 0x7f) < 16)
		b->rx_htmcs[frame[padding] >> 7][frame[padding] & 0x0f]++;
	/* VHT: SIG-A1 bits 1:0 bandwidth, SIG-A2 byte (PLCP byte 3) MCS 7:4;
	 * only an A-MPDU's first subframe has the PLCP, the rest read 0 */
	if ((phystat0 & 3) == 3 && (frame[padding] & 3) < 3 &&
	    (frame[padding + 3] >> 4) < 10)
		b->rx_vhtmcs[frame[padding] & 3][frame[padding + 3] >> 4]++;
	frame += padding + sizeof(struct b43_plcp_hdr6);
	/* unicast data with the Retry bit: the sender resending, i.e. our
	 * ACK or block ack did not reach it */
	if ((frame[0] & 0x0c) == 0x08 && (frame[1] & 0x08) &&
	    !(frame[4] & 0x01))
		b->rx_retry++;

	if (dev->phy.type == B43_PHYTYPE_HT)
		rssi = max_t(__s8, max(rxhdr->phy_ht_power0,
		    rxhdr->phy_ht_power1), rxhdr->phy_ht_power2);
	else if (rxhdr->power0 == 16 || rxhdr->power0 == 32)
		rssi = max(rxhdr->power1, rxhdr->power2);
	else
		rssi = max(rxhdr->power0, rxhdr->power1);
	chanid = (chanstat & B43_RX_CHAN_ID) >> B43_RX_CHAN_ID_SHIFT;

	/*
	 * One contiguous mbuf, never a chain: net80211's beacon parser takes
	 * the frame end from m_len, so a chained 5 GHz beacon (> MHLEN) is
	 * dropped as "ie too short". Not m_devget(): it dereferences rcvif,
	 * which the NetBSD side sets. See docs/core.md, "RX path".
	 */
	m = m_gethdr(M_DONTWAIT, MT_DATA);
	if (m != NULL && flen > M_TRAILINGSPACE(m))
		MCLGET(m, M_DONTWAIT);
	if (m != NULL && flen > M_TRAILINGSPACE(m)) {
		m_freem(m);
		m = NULL;
	}
	if (m != NULL) {
		m->m_len = m->m_pkthdr.len = flen;
		memcpy(mtod(m, uint8_t *), frame, flen);
		m->m_flags |= M_PKTHDR;
	}
	if (m == NULL) {
		b->rx_dropped++;
		return;
	}
	/* to the softint (bwn_b43_softint): net80211 needs the kernel lock;
	 * rssi and channel ride in csum_data */
	if (b->rxq_len >= BWN_RXQ_MAX) {
		m_freem(m);
		b->rxq_drops++;
		b->rx_dropped++;
		return;
	}
	/* flags 31:24 (BWN_RXF_*), channel 23:16, rssi 15:0 */
	m->m_pkthdr.csum_data =
	    ((macstat & B43_RX_MAC_DEC) ? (uint32_t)BWN_RXF_DECRYPTED << 24 : 0) |
	    ((uint32_t)(chanid & 0xff) << 16) | ((uint32_t)rssi & 0xffff);
	m->m_nextpkt = NULL;
	*b->rxq_tail = m;
	b->rxq_tail = &m->m_nextpkt;
	b->rxq_len++;
	b->rx_frames++;
}

u32 bwn_rx_reg_read(struct bwn_b43 *b, u16 off)
{
	return bwn_rx_read(b, off);
}

/*
 * b43_dma_rx() / dma_rx(). `uflow`: the engine reported a descriptor
 * underflow, i.e. it stopped for want of a descriptor.
 */
void bwn_dma_rx(struct bwn_b43 *b, bool uflow)
{
	struct b43_wldev *dev = &b->dev;
	struct bwn_rxring *r = &b->rx;
	int slot, current_slot, i, n;
	u16 len;

	current_slot = (bwn_rx_read(b, B43_DMA64_RXSTATUS) &
	    B43_DMA64_RXSTATDPTR) / sizeof(struct b43_dmadesc64);
	if (current_slot >= BWN_RX_SLOTS)
		return;
	n = (current_slot - r->cur + BWN_RX_SLOTS) % BWN_RX_SLOTS;
	/*
	 * Until the first bwn_dma_rx_post() a 13-bit engine may fill the whole
	 * ring: stopped on an underflow with its pointer back on r->cur, the
	 * ring is full, not empty.
	 */
	if (n == 0 && uflow && dev->dev->core_rev < 40) {
		bus_dmamap_sync(r->dmat, r->bufmap, r->cur * BWN_RX_SLOTSIZE,
		    BWN_RX_SLOTSIZE, BUS_DMASYNC_POSTREAD);
		if (((struct b43_rxhdr_fw4 *)(r->buf +
		    r->cur * BWN_RX_SLOTSIZE))->frame_len != 0) {
			n = BWN_RX_SLOTS;
			b->rx_fullring++;
		}
	}

	for (slot = r->cur, i = 0; i < n;
	    slot = (slot + 1) % BWN_RX_SLOTS, i++) {
		uint8_t *sb = r->buf + slot * BWN_RX_SLOTSIZE;
		struct b43_rxhdr_fw4 *hdr = (void *)sb;

		bus_dmamap_sync(r->dmat, r->bufmap, slot * BWN_RX_SLOTSIZE,
		    BWN_RX_SLOTSIZE, BUS_DMASYNC_POSTREAD);
		len = le16_to_cpu(hdr->frame_len);
		for (int k = 0; len == 0 && k < 5; k++) {
			DELAY(2);
			len = le16_to_cpu(hdr->frame_len);
		}
		if (b->rx_frames + b->rx_dropped < 8)
			BWN_DTRACE("rx slot %d len %u macstat %08x chan %04x\n",
			    slot, len, le32_to_cpu(hdr->format_598.mac_status),
			    le16_to_cpu(hdr->format_598.channel));
		if (len != 0 && len + BWN_RX_FO <= BWN_RX_SLOTSIZE)
			bwn_rx_frame(b, sb, len);
		else
			b->rx_dropped++;
		hdr->frame_len = 0;
		bus_dmamap_sync(r->dmat, r->bufmap, slot * BWN_RX_SLOTSIZE,
		    BWN_RX_SLOTSIZE, BUS_DMASYNC_PREREAD);
	}
	wmb();
	r->cur = slot;
	bwn_dma_rx_post(b);
}

/*
 * Hand the engine every RX descriptor it may fill. It stops where the index
 * equals its current descriptor, so like wl/brcmsmac (rxout, one short of
 * the consumer) the index is the slot before r->cur. b43 writes r->cur to
 * the 13-bit engines: after a full lap that is where the engine stopped, so
 * it saw no free descriptor and RX was dead for good, with an underflow
 * interrupt storm (BCM43224 with RX A-MPDU, once a second).
 */
void bwn_dma_rx_post(struct bwn_b43 *b)
{
	struct b43_wldev *dev = &b->dev;
	struct bwn_rxring *r = &b->rx;
	u_int slot = (r->cur + BWN_RX_SLOTS - 1) % BWN_RX_SLOTS;

	bwn_rx_write(b, B43_DMA64_RXINDEX,
	    bwn_dma_index(dev, r->descmap->dm_segs[0].ds_addr, slot));
}

static int bwn_b43_intr1(struct bwn_b43 *);

/*
 * b43_do_interrupt() + b43_do_interrupt_thread(), in one pass at IPL_NET:
 * read and ack the reasons, then act on RX and the error bits.
 */
int bwn_b43_intr(struct bwn_b43 *b)
{
	struct b43_wldev *dev = &b->dev;
	int r = 0, r1, n, rx0, tx0;
	bool kick;
	uint64_t t0 = cpu_counter();

	bwn_spin_enter(b->lock);
	/*
	 * Storm guard. On a level-triggered INTx line a reason
	 * the acks below do not clear re-enters the handler at once, forever,
	 * until the heartbeat panics. Past BWN_INTR_STORM entries in one tick
	 * without a frame received or sent the chip's interrupts are masked;
	 * bwn_b43_intr_watch() reports the reasons and unmasks them again.
	 * Entries with frames are only traffic: A-MPDUs bring over 10 a
	 * millisecond.
	 */
	if (b->storm_off) {
		bwn_spin_exit(b->lock);
		return 0;
	}
	if (getticks() != b->storm_tick) {
		b->storm_tick = getticks();
		b->storm_n = 0;
	}
	if (++b->storm_n > BWN_INTR_STORM &&
	    b43_status(dev) >= B43_STAT_STARTED) {
		b->storm_reason = b43_read32(dev, B43_MMIO_GEN_IRQ_REASON);
		b->storm_dma[0] = b43_read32(dev, B43_MMIO_DMA0_REASON);
		b->storm_dma[1] = b43_read32(dev, B43_MMIO_DMA1_REASON);
		b43_write32(dev, B43_MMIO_GEN_IRQ_MASK, 0);
		b->storm_off = true;
		b->storms++;
		bwn_spin_exit(b->lock);
		return 1;
	}
	/*
	 * MSI is an edge: a reason raised while the mask is 0 does not always
	 * produce a new message when the mask is restored, and then none ever
	 * comes again. Go round again while anything unmasked is pending.
	 */
	rx0 = b->rx.cur;
	tx0 = b->tx.tail;
	for (n = 0; n < 4; n++) {
		r1 = bwn_b43_intr1(b);
		if (r1 == 0)
			break;
		r = 1;
		if (r1 == 2 || (b43_read32(dev, B43_MMIO_GEN_IRQ_REASON) &
		    dev->irq_mask) == 0)
			break;
	}
	if (b->rx.cur != rx0 || b->tx.tail != tx0)
		b->storm_n = 0;
	kick = b->rxq != NULL || b->txout_head != b->txout_tail;
	b->prof[BWN_PROF_INTR].cyc += cpu_counter() - t0;
	b->prof[BWN_PROF_INTR].n++;
	bwn_spin_exit(b->lock);
	if (kick)
		bwn_softint_schedule(b->si);
	return r;
}

/*
 * The safety net for a lost MSI, from a callout: an unmasked reason pending
 * and no interrupt since the last look means the edge was missed. Run the
 * handler, which drains it and leaves the line able to fire again.
 */
void bwn_b43_intr_watch(struct bwn_b43 *b)
{
	struct b43_wldev *dev = &b->dev;
	unsigned long e;
	u32 pend = 0;

	bwn_spin_enter(b->lock);
	if (b->storm_off) {
		if (b->storms <= 4)
			b43warn(dev->wl, "interrupt storm: reason %08x dma0 %08x "
			    "dma1 %08x mask %08x; masked until this watchdog "
			    "pass\n", b->storm_reason, b->storm_dma[0],
			    b->storm_dma[1], dev->irq_mask);
		b->storm_off = false;
		b->storm_n = 0;
		if (b43_status(dev) >= B43_STAT_STARTED)
			b43_write32(dev, B43_MMIO_GEN_IRQ_MASK, dev->irq_mask);
	}
	e = dev->irq_entries;
	if (b43_status(dev) >= B43_STAT_STARTED)
		pend = b43_read32(dev, B43_MMIO_GEN_IRQ_REASON) & dev->irq_mask;
	bwn_spin_exit(b->lock);
	if (pend != 0 && e == b->irq_watch_entries) {
		b->irq_lost++;
		bwn_b43_intr(b);
	}
	b->irq_watch_entries = dev->irq_entries;
}

static int bwn_b43_intr1(struct bwn_b43 *b)
{
	struct b43_wldev *dev = &b->dev;
	u32 reason, dma_reason[6];
	uint64_t t0;
	int i;

	if (b43_status(dev) < B43_STAT_STARTED)
		return 0;
	dev->irq_entries++;
	reason = b43_read32(dev, B43_MMIO_GEN_IRQ_REASON);
	if (reason == 0xffffffff) {
		dev->irq_early++;
		return 0;
	}
	reason &= dev->irq_mask;
	if (reason == 0) {
		dev->irq_early++;
		return 0;
	}
	dev->irq_reason = reason;

	/*
	 * Only the engines in use: RX on 0, TX on 1 (BWN_TX_ENGINE). Each
	 * register read is a PCIe round trip of several microseconds under
	 * DMA load.
	 */
	memset(dma_reason, 0, sizeof(dma_reason));
	dma_reason[0] = b43_read32(dev, B43_MMIO_DMA0_REASON) & 0x0001FC00;
	dma_reason[1] = b43_read32(dev, B43_MMIO_DMA1_REASON) & 0x0000DC00;
	for (i = 0; i < 6; i++)
		dev->dma_reason[i] = dma_reason[i];

	b43_write32(dev, B43_MMIO_GEN_IRQ_REASON, reason);
	if (dma_reason[0] != 0)
		b43_write32(dev, B43_MMIO_DMA0_REASON, dma_reason[0]);
	if (dma_reason[1] != 0)
		b43_write32(dev, B43_MMIO_DMA1_REASON, dma_reason[1]);
	b43_write32(dev, B43_MMIO_GEN_IRQ_MASK, 0);

	if (bwn_intr_traced < 12) {
		bwn_intr_traced++;
		BWN_DTRACE("intr: reason %08x dma0 %08x rxstatus %08x rxindex %08x\n",
		    reason, dma_reason[0], bwn_rx_read(b, B43_DMA64_RXSTATUS),
		    bwn_rx_read(b, B43_DMA64_RXINDEX));
	}
	if (reason & B43_IRQ_MAC_TXERR)
		b43err(dev->wl, "MAC transmission error\n");
	if (reason & B43_IRQ_PHY_TXERR)
		b43err(dev->wl, "PHY transmission error\n");
	for (i = 0; i < 6; i++) {
		if (dma_reason[i] & B43_DMAIRQ_FATALMASK) {
			b43err(dev->wl, "fatal DMA error: %08x %08x %08x %08x "
			    "%08x %08x\n", dma_reason[0], dma_reason[1],
			    dma_reason[2], dma_reason[3], dma_reason[4],
			    dma_reason[5]);
			/* leave the interrupt masked: the engine is wedged */
			return 2;
		}
	}
	if (dma_reason[0] & B43_DMAIRQ_RDESC_UFLOW)
		b->rx_dropped++;
	t0 = cpu_counter();
	if (dma_reason[0] & (B43_DMAIRQ_RX_DONE | B43_DMAIRQ_RDESC_UFLOW)) {
		bwn_dma_rx(b, (dma_reason[0] & B43_DMAIRQ_RDESC_UFLOW) != 0);
		b->prof[BWN_PROF_RX].cyc += cpu_counter() - t0;
		b->prof[BWN_PROF_RX].n++;
		t0 = cpu_counter();
	}
	if (reason & B43_IRQ_TX_OK) {
		bwn_tx_status(b);
		b->prof[BWN_PROF_TXS].cyc += cpu_counter() - t0;
		b->prof[BWN_PROF_TXS].n++;
	}

	b43_write32(dev, B43_MMIO_GEN_IRQ_MASK, dev->irq_mask);
	return 1;
}
