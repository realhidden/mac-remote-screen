// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * bwn_tx.c - transmit: one 64-bit TX ring on DMA engine 1 (the AC_BE ring
 * b43 uses when QoS is off), the firmware TX header, and TX status. The
 * fw598 header follows Linux b43 xmit.c; corerev >= 40 uses wl's 802.11ac
 * header (HT/VHT, hardware CCMP, A-MPDU). Ring handling follows dma.c on
 * native bus_dma, one contiguous slot (header + frame) per packet.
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

#define BWN_FCS_LEN	4
#define BWN_TX_ENGINE	1	/* AC_BE */

/* ---- b43/xmit.c ---- */
static const struct b43_tx_legacy_rate_phy_ctl_entry b43_tx_legacy_rate_phy_ctl[] = {
	{ B43_CCK_RATE_1MB,	0x0,			0x0 },
	{ B43_CCK_RATE_2MB,	0x0,			0x1 },
	{ B43_CCK_RATE_5MB,	0x0,			0x2 },
	{ B43_CCK_RATE_11MB,	0x0,			0x3 },
	{ B43_OFDM_RATE_6MB,	B43_TXH_PHY1_CRATE_1_2,	B43_TXH_PHY1_MODUL_BPSK },
	{ B43_OFDM_RATE_9MB,	B43_TXH_PHY1_CRATE_3_4,	B43_TXH_PHY1_MODUL_BPSK },
	{ B43_OFDM_RATE_12MB,	B43_TXH_PHY1_CRATE_1_2,	B43_TXH_PHY1_MODUL_QPSK },
	{ B43_OFDM_RATE_18MB,	B43_TXH_PHY1_CRATE_3_4,	B43_TXH_PHY1_MODUL_QPSK },
	{ B43_OFDM_RATE_24MB,	B43_TXH_PHY1_CRATE_1_2,	B43_TXH_PHY1_MODUL_QAM16 },
	{ B43_OFDM_RATE_36MB,	B43_TXH_PHY1_CRATE_3_4,	B43_TXH_PHY1_MODUL_QAM16 },
	{ B43_OFDM_RATE_48MB,	B43_TXH_PHY1_CRATE_2_3,	B43_TXH_PHY1_MODUL_QAM64 },
	{ B43_OFDM_RATE_54MB,	B43_TXH_PHY1_CRATE_3_4,	B43_TXH_PHY1_MODUL_QAM64 },
};

static const struct b43_tx_legacy_rate_phy_ctl_entry *
b43_tx_legacy_rate_phy_ctl_ent(u8 bitrate)
{
	const struct b43_tx_legacy_rate_phy_ctl_entry *e;
	unsigned int i;

	for (i = 0; i < ARRAY_SIZE(b43_tx_legacy_rate_phy_ctl); i++) {
		e = &(b43_tx_legacy_rate_phy_ctl[i]);
		if (e->bitrate == bitrate)
			return e;
	}

	B43_WARN_ON(1);
	return NULL;
}

void b43_generate_plcp_hdr(struct b43_plcp_hdr4 *plcp,
			   const u16 octets, const u8 bitrate)
{
	__u8 *raw = plcp->raw;

	if (b43_is_ofdm_rate(bitrate)) {
		u32 d;

		d = b43_plcp_get_ratecode_ofdm(bitrate);
		B43_WARN_ON(octets & 0xF000);
		d |= (octets << 5);
		plcp->data = cpu_to_le32(d);
	} else {
		u32 plen;

		plen = octets * 16 / bitrate;
		if ((octets * 16 % bitrate) > 0) {
			plen++;
			if ((bitrate == B43_CCK_RATE_11MB)
			    && ((octets * 8 % 11) < 4)) {
				raw[1] = 0x84;
			} else
				raw[1] = 0x04;
		} else
			raw[1] = 0x04;
		plcp->data |= cpu_to_le32(plen << 16);
		raw[0] = b43_plcp_get_ratecode_cck(bitrate);
	}
}

static u16 b43_generate_tx_phy_ctl1(struct b43_wldev *dev, u8 bitrate)
{
	const struct b43_phy *phy = &dev->phy;
	const struct b43_tx_legacy_rate_phy_ctl_entry *e;
	u16 control = 0;
	u16 bw;

	if (phy->type == B43_PHYTYPE_LP)
		bw = B43_TXH_PHY1_BW_20;
	else /* FIXME */
		bw = B43_TXH_PHY1_BW_20;

	if (0) { /* FIXME: MIMO */
	} else if (b43_is_cck_rate(bitrate) && phy->type != B43_PHYTYPE_LP) {
		control = bw;
	} else {
		control = bw;
		e = b43_tx_legacy_rate_phy_ctl_ent(bitrate);
		if (e) {
			control |= e->coding_rate;
			control |= e->modulation;
		}
		control |= B43_TXH_PHY1_MODE_SISO;
	}

	return control;
}

/* hw.bwn.mcl (debug): replace the AC header's MacTxControlLow; -1 = wl's. */
int bwn_mcl = -1;

/*
 * hw.bwn.series (debug): force the series-control word's protection bits
 * (0x8 / 0x4, see bwn_ac_series_ctl()); -1 = wl's choice.
 */
int bwn_series = -1;

static u16 bwn_ht_txrate(u8 mcs, bool ht40);

/*
 * brcmsmac's mcs_table[].tx_phy_ctl3 for MCS 0-7, PhyCtl1 15:8: coding rate
 * 10:8, modulation 13:11. MCS 8-15 add bit 14 (two spatial streams).
 */
static const u8 bwn_ht_phyctl3[8] = {
	0x00, 0x08, 0x0a, 0x10, 0x12, 0x19, 0x1a, 0x1c
};

/*
 * brcms_c_calc_lsig_len(): the L-SIG length of a mixed-mode HT PPDU, 20 MHz,
 * long GI, no STBC. The PSDU symbols (service, data and tail bits), plus one
 * HT-LTF per stream and HT-SIG (2) and HT-STF (1), at 3 bytes per 6 Mb/s
 * legacy symbol, less the legacy service and tail.
 */
static u16
bwn_ht_lsig_len(u8 mcs, unsigned int plen)
{
	/* 1000 x data bits per 4 us symbol */
	u_int kndbps = bwn_ht_txrate(mcs, false) * 2000;
	u_int nsym = ((16 + 8 * plen + 6) * 1000 + kndbps - 1) / kndbps;

	return 3 * (nsym + (mcs >> 3) + 1 + 3) - 3;
}

/*
 * b43_generate_txhdr() for the fw598 header, no hardware key and no
 * RTS/CTS. The fallback rate is the primary rate, so the fallback duration
 * is the frame's own duration field. HT MCS 0-15 (20 MHz, long GI, mixed
 * mode) as brcmsmac's brcms_c_d11hdrs_mac80211() builds them for the same
 * d11txh layout; b43 itself only sends legacy rates.
 */
static void bwn_generate_txhdr(struct b43_wldev *dev, struct b43_txhdr *txhdr,
			       const u8 *frame, unsigned int len, u8 rate,
			       bool noack, u16 cookie)
{
	const struct b43_phy *phy = &dev->phy;
	unsigned int plcp_len = len + BWN_FCS_LEN;
	u32 mac_ctl = 0;
	u16 phy_ctl = 0;
	u8 extra_ft;
	bool ofdm = b43_is_ofdm_rate(rate);

	memset(txhdr, 0, sizeof(*txhdr));
	if (rate & BWN_RATE_HT) {
		u8 mcs = rate & 0x0f;
		u16 ctl1;
		int i;

		/* HT-SIG: MCS, PSDU length, smoothing | not sounding |
		 * reserved; the PHY adds the CRC and tail */
		for (i = 0; i < 2; i++) {
			u8 *p = i ? txhdr->plcp_fb.raw :
			    txhdr->format_598.plcp.raw;

			p[0] = mcs;
			p[1] = plcp_len & 0xff;
			p[2] = plcp_len >> 8;
			p[3] = 0x07;
			p[4] = p[5] = 0;
		}
		/*
		 * Both TX cores: two streams spatially multiplexed (SDM), one
		 * stream sent from both with cyclic delay (CDD), as brcmsmac
		 * does with two TX chains.
		 */
		ctl1 = B43_TXH_PHY1_BW_20 | (mcs >= 8 ? B43_TXH_PHY1_MODE_SDM :
		    B43_TXH_PHY1_MODE_CDD) |
		    (bwn_ht_phyctl3[mcs & 7] | (mcs >= 8 ? 0x40 : 0)) << 8;
		txhdr->phy_rate = mcs;
		memcpy(&txhdr->mac_frame_ctl, frame, 2);
		memcpy(txhdr->tx_receiver, frame + 4, ETH_ALEN);
		memcpy(&txhdr->dur_fb, frame + 2, 2);
		txhdr->mimo_modelen = cpu_to_le16(bwn_ht_lsig_len(mcs, plcp_len));
		txhdr->mimo_ratelen_fb = txhdr->mimo_modelen;
		txhdr->chan_radio_code = phy->channel;
		txhdr->extra_ft = B43_TXH_EFT_FB_HT;
		txhdr->phy_ctl = cpu_to_le16(B43_TXH_PHY_ENC_HT |
		    B43_TXH_PHY_ANT01AUTO);
		txhdr->phy_ctl1 = txhdr->phy_ctl1_fb = cpu_to_le16(ctl1);
		mac_ctl = B43_TXH_MAC_STMSDU | (noack ? 0 : B43_TXH_MAC_ACK);
		if (b43_current_band(dev->wl) == NL80211_BAND_5GHZ)
			mac_ctl |= B43_TXH_MAC_5GHZ;
		txhdr->mac_ctl = cpu_to_le32(mac_ctl);
		txhdr->format_598.cookie = cpu_to_le16(cookie);
		return;
	}
	txhdr->phy_rate = ofdm ? b43_plcp_get_ratecode_ofdm(rate) :
	    b43_plcp_get_ratecode_cck(rate);
	memcpy(&txhdr->mac_frame_ctl, frame, 2);
	memcpy(txhdr->tx_receiver, frame + 4, ETH_ALEN);	/* addr1 */
	memcpy(&txhdr->dur_fb, frame + 2, 2);

	b43_generate_plcp_hdr((struct b43_plcp_hdr4 *)&txhdr->format_598.plcp,
			      plcp_len, rate);
	b43_generate_plcp_hdr((struct b43_plcp_hdr4 *)&txhdr->plcp_fb,
			      plcp_len, rate);
	extra_ft = ofdm ? B43_TXH_EFT_FB_OFDM : B43_TXH_EFT_FB_CCK;
	txhdr->chan_radio_code = phy->channel;

	phy_ctl |= ofdm ? B43_TXH_PHY_ENC_OFDM : B43_TXH_PHY_ENC_CCK;
	phy_ctl |= B43_TXH_PHY_ANT01AUTO;

	if (!noack)
		mac_ctl |= B43_TXH_MAC_ACK;
	mac_ctl |= B43_TXH_MAC_STMSDU;		/* first (only) fragment */
	/*
	 * From the current channel, not !phy->gmode as in the old bwn(4):
	 * gmode is also true on dual-band N-PHYs.
	 */
	if (b43_current_band(dev->wl) == NL80211_BAND_5GHZ)
		mac_ctl |= B43_TXH_MAC_5GHZ;

	txhdr->format_598.cookie = cpu_to_le16(cookie);
	txhdr->phy_ctl1 = cpu_to_le16(b43_generate_tx_phy_ctl1(dev, rate));
	txhdr->phy_ctl1_fb = cpu_to_le16(b43_generate_tx_phy_ctl1(dev, rate));

	txhdr->mac_ctl = cpu_to_le32(mac_ctl);
	txhdr->phy_ctl = cpu_to_le16(phy_ctl);
	txhdr->extra_ft = extra_ft;
}

/*
 * corerev >= 40: the 802.11ac TX header (wl d11.h d11actxh_t, 124 bytes),
 * built as wl's wlc_d11ac_hdrs() does for a single rate series, no
 * fallback. The rev 40+ ucode does not read the fw598 header.
 * See docs/core.md, "TX header".
 */
#define BWN_ACTXH_LEN			124
#define BWN_ACTXH_PKT_MCL		2	/* MacTxControlLow */
#define BWN_ACTXH_PKT_MCH		4	/* MacTxControlHigh */
#define BWN_ACTXH_PKT_CHANSPEC		6
#define BWN_ACTXH_PKT_IVOFFSET		8
#define BWN_ACTXH_PKT_FRAMELEN		10
#define BWN_ACTXH_PKT_FRAMEID		12
#define BWN_ACTXH_PKT_SEQ		14
#define BWN_ACTXH_RATE0			20	/* RateInfo[0], 20 bytes */
#define BWN_ACTXH_RATE_PHYCTL0		0
#define BWN_ACTXH_RATE_PHYCTL1		2
#define BWN_ACTXH_RATE_PHYCTL2		4
#define BWN_ACTXH_RATE_PLCP		6
#define BWN_ACTXH_RATE_TXRATE		14
#define BWN_ACTXH_RATE_RTSCTS		16

#define BWN_AC_TXC_IACK			0x0080
#define BWN_AC_TXC_HWSEQ		0x0001	/* ucode assigns the 802.11 seq */
#define BWN_AC_TXC_STMSDU		0x4000
#define BWN_AC_TXC_NONCTL		0x0800	/* wl ORs it for any non-ctl frame */
#define BWN_AC_TXC_FIX_RATE		0x0002	/* MacTxControlHigh */
#define BWN_AC_PHY_TXC_FT_OFDM		0x0001	/* FT_CCK is 0 */
#define BWN_AC_PHY_TXC_NON_SOUNDING	0x0004
#define BWN_AC_PHY_TXC_CORE0		0x0040	/* D11AC_PHY_TXC_CORE_MASK, core 0 */
#define BWN_AC_PHY_TXC_CORE01		0x00c0	/* cores 0 and 1 */
#define BWN_AC_PHY_TXC_FT_HT		0x0002
#define BWN_AC_PHY_TXC_FT_VHT		0x0003
/* MacTxControlHigh: wl sets it for VHT; its AQM send clears it again on
 * aggregated frames, so it means a single VHT PPDU */
#define BWN_AC_TXC_VHT			0x0004
#define BWN_AC_RTSCTS_LAST_RATE		0x0020
#define BWN_CHANSPEC_BW_20		0x1000	/* bcmwifi_channels.h */
#define BWN_CHANSPEC_BAND_5G		0xc000
#define BWN_TXFID_QUEUE_MASK		0x0007	/* frame ID: (slot << SEQ) | fifo */
#define BWN_TXFID_SEQ_SHIFT_LEGACY	3
#define BWN_TXFID_SEQ_SHIFT_WL		5

/*
 * wl's TxFrameID: fifo in bits 0-2, sequence in 5-14, bits 3-4 and 15
 * reserved (zero). The b43 (slot << 3) layout overlaps the reserved bits.
 * hw.bwn.frameid selects; encode and decode must agree, so switch only
 * when idle.
 */
static inline int
bwn_txfid_seq_shift(void)
{

	return bwn_frameid_wl ? BWN_TXFID_SEQ_SHIFT_WL :
	    BWN_TXFID_SEQ_SHIFT_LEGACY;
}

static inline void
bwn_put16(uint8_t *p, u16 v)
{
	p[0] = v & 0xff;
	p[1] = v >> 8;
}

/* wlc_acphy_txctl2_calc(): the rate's index within the CCK or OFDM set */
static u16
bwn_ac_rate_index(u8 rate)
{
	static const u8 cck[] = { B43_CCK_RATE_1MB, B43_CCK_RATE_2MB,
	    B43_CCK_RATE_5MB, B43_CCK_RATE_11MB };
	static const u8 ofdm[] = { B43_OFDM_RATE_6MB, B43_OFDM_RATE_9MB,
	    B43_OFDM_RATE_12MB, B43_OFDM_RATE_18MB, B43_OFDM_RATE_24MB,
	    B43_OFDM_RATE_36MB, B43_OFDM_RATE_48MB, B43_OFDM_RATE_54MB };
	const u8 *t = b43_is_ofdm_rate(rate) ? ofdm : cck;
	u_int n = b43_is_ofdm_rate(rate) ? __arraycount(ofdm) : __arraycount(cck);

	for (u_int i = 0; i < n; i++)
		if (t[i] == rate)
			return i;
	return 0;
}

/*
 * HT TX rates: BWN_RATE_HT | MCS (see bwn_b43.h). Bitrate in 500 kb/s
 * units at 20 MHz, long GI, per MCS within one stream.
 */
static const u8 bwn_ht_rate1[8] = { 13, 26, 39, 52, 78, 104, 117, 130 };
/* the same at 40 MHz (108 data subcarriers instead of 52) */
static const u16 bwn_ht_rate40[8] = { 27, 54, 81, 108, 162, 216, 243, 270 };

static u16
bwn_ht_txrate(u8 mcs, bool ht40)
{
	return (ht40 ? bwn_ht_rate40[mcs & 7] : bwn_ht_rate1[mcs & 7]) *
	    ((mcs >> 3) + 1);
}

/*
 * VHT one-stream rates in 500 kb/s units, long GI, by bandwidth (52 / 108
 * / 234 data subcarriers; wl wlc_rate_rspec2rate / 500).
 */
static const u16 bwn_vht_rate[3][10] = {
	{ 13, 26, 39, 52, 78, 104, 117, 130, 156, 173 },
	{ 27, 54, 81, 108, 162, 216, 243, 270, 324, 360 },
	{ 58, 117, 175, 234, 351, 468, 526, 585, 702, 780 },
};

/*
 * hw.bwn.tx40: HT frames go out 40 MHz wide on a 40/80 MHz channel (wl
 * sends HT at 40 to a 40-capable peer; the driver only tunes wide when
 * the AP's HT Operation says it is).
 */
int bwn_tx40 = 1;

/*
 * Short GI: hw.bwn.sgi and the AP's own SGI support, set at association:
 * bit 0 HT SGI-20, bit 1 HT SGI-40, bit 2 VHT SGI-80. It lives only in the
 * PLCP (HT-SIG2 bit 7, VHT-SIG-A2 bit 0) and the TxRate word (x 10/9);
 * PhyCtl carries no GI bit (wlc_acphy_txctl0/2_calc). Off by default: no
 * faster in measurements, and less stable. See docs/core.md, "TX rates".
 */
int bwn_sgi = 0;
int bwn_tx_sgi_ap;

static bool
bwn_tx_sgi(u_int bw)
{
	return bwn_sgi && (bwn_tx_sgi_ap >> (bw < 2 ? bw : 2) & 1);
}

/*
 * The per-series control word at RateInfo[0]+16 (header byte 0x24), as wl's
 * wlc_d11ac_hdrs() builds it: rate nibble << 8 | flags | 0x20 (last series).
 * Flags: bit 0 OFDM, bit 4 CCK other than 1 Mb/s, and only when the frame
 * needs ERP protection bit 3 (CTS-to-self, OFDM) or bit 2 (RTS, CCK).
 * hw.bwn.series >= 0 forces the protection bits.
 * See docs/core.md, "TX header".
 */
static u16
bwn_ac_series_ctl(u8 rate, bool needprot)
{
	static const struct { u8 rate, val; } t[] = {
		{ B43_CCK_RATE_1MB,	0x0A },
		{ B43_CCK_RATE_2MB,	0x14 },
		{ B43_CCK_RATE_5MB,	0x37 },
		{ B43_CCK_RATE_11MB,	0x6E },
		{ B43_OFDM_RATE_6MB,	0x8B },
		{ B43_OFDM_RATE_9MB,	0x8F },
		{ B43_OFDM_RATE_12MB,	0x8A },
		{ B43_OFDM_RATE_18MB,	0x8E },
		{ B43_OFDM_RATE_24MB,	0x89 },
		{ B43_OFDM_RATE_36MB,	0x8D },
		{ B43_OFDM_RATE_48MB,	0x88 },
		{ B43_OFDM_RATE_54MB,	0x8C },
	};
	const bool ht = (rate & BWN_RATE_HT) != 0;
	const bool ofdm = ht || b43_is_ofdm_rate(rate);
	u8 nib = 0;
	u16 v, prot;

	/* HT: the CTS goes out at 24 Mb/s OFDM */
	if (ht)
		rate = B43_OFDM_RATE_24MB;
	for (u_int i = 0; i < __arraycount(t); i++)
		if (t[i].rate == rate)
			nib = t[i].val & 0xf;
	v = ofdm ? 1 : 0;
	if (!ofdm && rate != B43_CCK_RATE_1MB)
		v |= 0x10;
	prot = !needprot ? 0 : ofdm ? 0x8 : 0x4;
	if (bwn_series >= 0)
		prot = (u16)bwn_series & 0x000c;
	return v | prot | BWN_AC_RTSCTS_LAST_RATE | (nib << 8);
}

/*
 * Header debug probes (rev >= 40), applied to every frame after
 * bwn_generate_txhdr_ac():
 *  hw.bwn.rateshift: move the 20-byte RateInfo[0] block by this many bytes
 *    (-16..16) to test whether the engine stages it from another offset;
 *  hw.bwn.poke0..3: (byte offset << 16) | u16 value written into the
 *    124-byte header, -1 = unused (e.g. a core mask into PhyCtl0);
 *  hw.bwn.hdrdump: the last frame's DMA slot head as 16-bit words, 4-byte
 *    prefix first, to compare with the engine's copy in SHM.
 */
int bwn_rate_shift;
int bwn_hdr_poke[4] = { -1, -1, -1, -1 };
char bwn_hdr_dump[512] = "none";

static void
bwn_hdr_probe(uint8_t *slot, size_t hdroff, uint8_t *h)
{
	int i, shift = bwn_rate_shift;
	size_t n = 0, nb = hdroff + BWN_ACTXH_LEN + 8;
	uint8_t *r = h + BWN_ACTXH_RATE0;

	if (shift >= -16 && shift <= 16 && shift != 0) {
		memmove(r + shift, r, 20);
		if (shift > 0)
			memset(r, 0, shift);
		else
			memset(r + 20 + shift, 0, -shift);
	}
	for (i = 0; i < 4; i++) {
		int v = bwn_hdr_poke[i];

		if (v >= 0 && (v >> 16) + 2 <= BWN_ACTXH_LEN)
			bwn_put16(h + (v >> 16), v & 0xffff);
	}
	bwn_hdr_dump[0] = '\0';
	for (i = 0; i + 1 < (int)nb && n + 6 < sizeof(bwn_hdr_dump); i += 2)
		n += snprintf(bwn_hdr_dump + n, sizeof(bwn_hdr_dump) - n,
		    "%02x%02x%s", slot[i + 1], slot[i], (i & 14) == 14 ? "\n" : " ");
}

static void
bwn_generate_txhdr_ac(struct b43_wldev *dev, uint8_t *h, const u8 *frame,
		      unsigned int len, u8 rate, bool noack, u16 frameid,
		      bool needprot, int keyslot)
{
	uint8_t *r = h + BWN_ACTXH_RATE0;
	/* the on-air MPDU: the MAC appends the 8-byte CCMP MIC for a
	 * hardware key, then the FCS */
	const unsigned int plen = len + BWN_FCS_LEN + (keyslot >= 0 ? 8 : 0);
	bool ht = (rate & BWN_RATE_HT) != 0;
	bool ofdm = !ht && b43_is_ofdm_rate(rate);
	u16 fc = frame[0] | (frame[1] << 8);
	u16 mcl = BWN_AC_TXC_STMSDU, chanspec, ivoff, sb;
	bool ht40;

	memset(h, 0, BWN_ACTXH_LEN);
	if (!noack)
		mcl |= BWN_AC_TXC_IACK;
	/* not on control frames: the ucode's sequence lands past a 20-byte BAR */
	if ((fc & 0x000c) != 0x0004)
		mcl |= BWN_AC_TXC_NONCTL;
	/*
	 * MacTxControlLow as wl builds it for a single MPDU: STMSDU, IACK when
	 * ackable, 0x800 for non-control frames. HWSEQ stays off.
	 * See docs/core.md, "TX header".
	 */
	if (bwn_mcl >= 0)
		mcl = (u16)bwn_mcl;
	/* the operating chanspec, as in M_CURCHANNEL: for a
	 * 40/80 MHz channel that is the center channel, bandwidth and
	 * sideband, for every frame */
	chanspec = dev->phy.chanspec;
	if (chanspec == 0) {
		chanspec = dev->phy.channel | BWN_CHANSPEC_BW_20;
		if (b43_current_band(dev->wl) == NL80211_BAND_5GHZ)
			chanspec |= BWN_CHANSPEC_BAND_5G;
	}
	/* PhyCtl1 2:0: the frame's primary subband inside the channel,
	 * sideband >> (frame bandwidth code - 1) (wl txctl1_calc) */
	sb = B43_CHSPEC_SB(chanspec);
	ht40 = ht && bwn_tx40 && b43_chspec_bwidx(chanspec) >= 1;
	/* IVOffset: the 802.11 header length (control frames: two addresses) */
	ivoff = ((fc & 0x000c) == 0x0004) ? 24 - 6 - 2 : 24;
	if ((fc & 0x000c) == 0x0008 && (fc & 0x0300) == 0x0300)
		ivoff += 6;			/* data, 4 addresses */
	if ((fc & 0x00fc) == 0x0088)
		ivoff += 2;			/* QoS data */

	bwn_put16(h + BWN_ACTXH_PKT_MCL, mcl);
	bwn_put16(h + BWN_ACTXH_PKT_MCH, BWN_AC_TXC_FIX_RATE |
	    (BWN_RATE_IS_VHT(rate) ? BWN_AC_TXC_VHT : 0));
	bwn_put16(h + BWN_ACTXH_PKT_CHANSPEC, chanspec);
	h[BWN_ACTXH_PKT_IVOFFSET] = ivoff;
	bwn_put16(h + BWN_ACTXH_PKT_FRAMELEN, plen);
	/* hardware CCMP: the cache's BssIdEncAlg = algo 5 << 4 and
	 * KeyIdx = the slot; the host built the CCMP header */
	if (keyslot >= 0) {
		h[0x64] = 5 << 4;
		h[0x65] = keyslot;
	}
	bwn_put16(h + BWN_ACTXH_PKT_FRAMEID, frameid);
	if ((fc & 0x000c) != 0x0004 && len >= 24)
		memcpy(h + BWN_ACTXH_PKT_SEQ, frame + 22, 2);	/* net80211's */

	if (BWN_RATE_IS_VHT(rate)) {
		u8 mcs = rate & BWN_RATE_VHT_MCS, *p = r + BWN_ACTXH_RATE_PLCP;
		u_int bw = b43_chspec_bwidx(chanspec);
		bool sgi = bwn_tx_sgi(bw), nss2 = (rate & BWN_RATE_VHT_NSS2) != 0;
		u16 txrate = bwn_vht_rate[bw][mcs < 10 ? mcs : 9] *
		    (nss2 ? 2 : 1);
		/* VHT-SIG-A1: bandwidth 1:0, reserved bit 2 and 23, group ID
		 * 0 for a frame to the AP (ToDS only) else 63, NSTS-1 12:10,
		 * partial AID 0 (wl leaves it to the hardware) */
		u32 siga1 = bw | 0x000004 | 0x800000 |
		    (((fc & 0x0300) == 0x0100 ? 0 : 63) << 4) |
		    (nss2 ? 1 << 10 : 0);

		/* wlc_acphy_txctl0/1/2_calc for VHT: FT 3, one TX core per
		 * stream, the channel's bandwidth in 15:14, PhyCtl2 =
		 * (NSS-1) << 4 | MCS */
		bwn_put16(r + BWN_ACTXH_RATE_PHYCTL0, BWN_AC_PHY_TXC_FT_VHT |
		    BWN_AC_PHY_TXC_NON_SOUNDING |
		    (nss2 ? BWN_AC_PHY_TXC_CORE01 : BWN_AC_PHY_TXC_CORE0) |
		    bw << 14);
		bwn_put16(r + BWN_ACTXH_RATE_PHYCTL1, sb >> bw);
		bwn_put16(r + BWN_ACTXH_RATE_PHYCTL2, (nss2 ? 0x10 : 0) | mcs);
		p[0] = siga1 & 0xff;
		p[1] = (siga1 >> 8) & 0xff;
		p[2] = siga1 >> 16;
		p[3] = mcs << 4 | sgi;	/* SIG-A2: GI, BCC, MCS */
		p[4] = 0x02;		/* reserved bit 9 */
		p[5] = 0;
		bwn_put16(r + BWN_ACTXH_RATE_TXRATE,
		    sgi ? txrate * 10 / 9 : txrate);
		bwn_put16(r + BWN_ACTXH_RATE_RTSCTS,
		    bwn_ac_series_ctl(rate, needprot));
		return;
	}
	if (ht) {
		u8 mcs = rate & BWN_RATE_HT_MCS;
		u8 *p = r + BWN_ACTXH_RATE_PLCP;
		bool sgi = bwn_tx_sgi(ht40);
		u16 txrate = bwn_ht_txrate(mcs, ht40);

		/*
		 * wlc_acphy_txctl0/2_calc() and wlc_compute_plcp() for an HT
		 * ratespec at 20 MHz, long GI, no STBC/LDPC: FT 2, one TX
		 * core per spatial stream, PhyCtl2 = MCS; HT-SIG = MCS,
		 * PSDU length, then smoothing | not-sounding | reserved
		 * (0x07); the CRC and tail bytes are the PHY's.
		 */
		/* 40 MHz: PhyCtl0 bandwidth 15:14 = 1, HT-SIG CBW bit
		 * (byte 0 bit 7), subband = sideband >> 1 */
		bwn_put16(r + BWN_ACTXH_RATE_PHYCTL0, BWN_AC_PHY_TXC_FT_HT |
		    BWN_AC_PHY_TXC_NON_SOUNDING |
		    (mcs >= 8 ? BWN_AC_PHY_TXC_CORE01 : BWN_AC_PHY_TXC_CORE0) |
		    (ht40 ? 0x4000 : 0));
		bwn_put16(r + BWN_ACTXH_RATE_PHYCTL1, ht40 ? sb >> 1 : sb);
		bwn_put16(r + BWN_ACTXH_RATE_PHYCTL2, mcs);
		p[0] = mcs | (ht40 ? 0x80 : 0);
		p[1] = plen & 0xff;
		p[2] = plen >> 8;
		p[3] = 0x07 | (sgi ? 0x80 : 0);
		p[4] = p[5] = 0;
		bwn_put16(r + BWN_ACTXH_RATE_TXRATE,
		    sgi ? txrate * 10 / 9 : txrate);
		bwn_put16(r + BWN_ACTXH_RATE_RTSCTS,
		    bwn_ac_series_ctl(rate, needprot));
		return;
	}
	/* wlc_acphy_txctl0/1/2_calc() for a 20 MHz legacy rate on core 0 */
	bwn_put16(r + BWN_ACTXH_RATE_PHYCTL0, (ofdm ? BWN_AC_PHY_TXC_FT_OFDM : 0) |
	    BWN_AC_PHY_TXC_NON_SOUNDING | BWN_AC_PHY_TXC_CORE0);
	bwn_put16(r + BWN_ACTXH_RATE_PHYCTL1, sb);
	bwn_put16(r + BWN_ACTXH_RATE_PHYCTL2, bwn_ac_rate_index(rate));
	b43_generate_plcp_hdr((struct b43_plcp_hdr4 *)(r + BWN_ACTXH_RATE_PLCP),
			      plen, rate);
	bwn_put16(r + BWN_ACTXH_RATE_TXRATE, rate);	/* 500 kbit/s units */
	bwn_put16(r + BWN_ACTXH_RATE_RTSCTS, bwn_ac_series_ctl(rate, needprot));
}

/* ---- ring ---- */
static inline u32 bwn_dma_lo(struct b43_wldev *dev, uint64_t a)
{
	return lower_32_bits(a);
}

static inline u32 bwn_dma_hi(struct b43_wldev *dev, uint64_t a)
{
	return (upper_32_bits(a) & ~SSB_DMA_TRANSLATION_MASK) |
	    dev->dma.translation;
}

static inline void bwn_tx_write(struct bwn_b43 *b, u16 off, u32 val)
{
	b43_write32(&b->dev, b->tx.mmio + off, val);
}

static inline u32 bwn_tx_read(struct bwn_b43 *b, u16 off)
{
	return b43_read32(&b->dev, b->tx.mmio + off);
}

/* For hw.bwn.intrstats: the same read from outside this file. */
u32 bwn_tx_reg_read(struct bwn_b43 *b, u16 off)
{
	return bwn_tx_read(b, off);
}

/* b43_dmacontroller_tx_reset() */
static int bwn_tx_reset(struct bwn_b43 *b)
{
	u32 v;
	int i;

	for (i = 0; i < 10; i++) {
		v = bwn_tx_read(b, B43_DMA64_TXSTATUS) & B43_DMA64_TXSTAT;
		if (v == B43_DMA64_TXSTAT_DISABLED ||
		    v == B43_DMA64_TXSTAT_IDLEWAIT ||
		    v == B43_DMA64_TXSTAT_STOPPED)
			break;
		DELAY(1000);
	}
	bwn_tx_write(b, B43_DMA64_TXCTL, 0);
	for (i = 0; i < 10; i++) {
		v = bwn_tx_read(b, B43_DMA64_TXSTATUS) & B43_DMA64_TXSTAT;
		if (v == B43_DMA64_TXSTAT_DISABLED) {
			DELAY(1000);
			return 0;
		}
		DELAY(1000);
	}
	b43err(b->dev.wl, "DMA TX reset timed out\n");
	return -ENODEV;
}

int bwn_dma_tx_init(struct bwn_b43 *b)
{
	struct b43_wldev *dev = &b->dev;
	struct bwn_txring *t = &b->tx;
	u32 value;
	int err;

	t->mmio = B43_MMIO_DMA64_BASE1;
	if (!t->ready) {
		t->dmat = b->cfg.dmat;
		if ((err = bwn_dma_alloc(t->dmat, B43_DMA64_RINGMEMSIZE,
		    B43_DMA64_RINGMEMSIZE, &t->descmap, &t->descseg,
		    &t->desc)) != 0 ||
		    (err = bwn_dma_alloc(t->dmat,
		    BWN_TX_SLOTS * BWN_TX_SLOTSIZE, PAGE_SIZE, &t->bufmap,
		    &t->bufseg, (void **)&t->buf)) != 0) {
			b43err(dev->wl, "TX DMA allocation failed: %d\n", err);
			return -err;
		}
		t->ready = true;
	}
	/* the ring is the interrupt's too (MPSAFE): reset it under the lock */
	bwn_spin_enter(b->lock);
	if ((err = bwn_tx_reset(b)) != 0) {
		bwn_spin_exit(b->lock);
		return err;
	}

	memset(t->desc, 0, B43_DMA64_RINGMEMSIZE);
	bus_dmamap_sync(t->dmat, t->descmap, 0, B43_DMA64_RINGMEMSIZE,
	    BUS_DMASYNC_PREWRITE);
	t->head = t->tail = t->used = 0;
	t->hw_head = t->posted = 0;
	t->nfly = 0;
	memset(t->nagg, 0, sizeof(t->nagg));

	value = B43_DMA64_TXENABLE;
	if (!dev->dma.parity)
		value |= B43_DMA64_TXPARITYDISABLE;
	if (dev->dev->core_rev >= 40) {
		/*
		 * Ring base before enable, as wl's _dma_txinit: the rev 40+
		 * engine prefetches descriptors as soon as TXENABLE is set.
		 * dmactl, wl dma64_txinit() + wlc_bmac_dma_param_set() for
		 * the 4360 on PCI (MR_2, PC_16, PT_8, BL_1024): multiple
		 * outstanding reads at bit 6, burst length at 18, prefetch
		 * control at 21 and threshold at 24.
		 */
		bwn_tx_write(b, B43_DMA64_TXRINGLO,
		    bwn_dma_lo(dev, t->descmap->dm_segs[0].ds_addr));
		bwn_tx_write(b, B43_DMA64_TXRINGHI,
		    bwn_dma_hi(dev, t->descmap->dm_segs[0].ds_addr));
		value |= (1 << 6) | (6 << 18) | (3 << 21) | (3 << 24);
		bwn_tx_write(b, B43_DMA64_TXCTL, value);
	} else {
		/* the 13-bit engines as b43: enable, then the ring base */
		bwn_tx_write(b, B43_DMA64_TXCTL, value);
		bwn_tx_write(b, B43_DMA64_TXRINGLO,
		    bwn_dma_lo(dev, t->descmap->dm_segs[0].ds_addr));
		bwn_tx_write(b, B43_DMA64_TXRINGHI,
		    bwn_dma_hi(dev, t->descmap->dm_segs[0].ds_addr));
	}
	/* See docs/core.md, "DMA rings". */
	bwn_spin_exit(b->lock);
	return 0;
}

/*
 * hw.bwn.pawatch (debug): is the PA keyed while the ucode transmits our
 * frames? Writing N arms it: for the next N frames, right after the
 * doorbell, radio 0x6f and 0x26f (PA2G_CFG1 of both TX cores, 0x0000 ->
 * 0xff07 when the rx2tx RFSEQ keys the PA) and PHY 0x402/0x403/0x720 are
 * sampled for ~bwn_pawatch_ms milliseconds, under the ring lock.
 * PAWATCH_READS_PER_MS assumes ~2 us per MMIO read.
 */
#define PAWATCH_READS_PER_MS	250	/* ~4 us per 0x6f/0x26f pair */
#define PAWATCH_TAIL		24	/* raw samples kept per core */
int bwn_pawatch_frames;			/* hw.bwn.pawatch: frames left */
int bwn_pawatch_ms = 4;

struct bwn_pawatch_reg {
	u_int	reads, nonzero, changes, first_nz;
	u16	first, max, last;
	u16	tail[PAWATCH_TAIL];
	u_int	tail_next;
};
static struct bwn_pawatch_reg bwn_pawatch_core[2];
static struct bwn_pawatch_reg bwn_pawatch_phy;	/* RfseqStatus0 0x403 */
static struct bwn_pawatch_reg bwn_pawatch_trg;	/* RfseqTrigger 0x402 */
static struct bwn_pawatch_reg bwn_pawatch_tpus;	/* OverrideTxPus0 0x720 */
static u_int bwn_pawatch_done;		/* frames actually watched */

static void
bwn_pawatch_sample(struct bwn_pawatch_reg *w, u16 v)
{
	if (w->reads == 0)
		w->first = v;
	if (v != 0) {
		if (w->nonzero == 0)
			w->first_nz = w->reads;
		w->nonzero++;
	}
	if (v != w->last)
		w->changes++;
	if (v > w->max)
		w->max = v;
	w->last = v;
	w->tail[w->tail_next++ % PAWATCH_TAIL] = v;
	w->reads++;
}

void
bwn_pawatch_arm(int frames)
{
	if (frames < 0)
		frames = 0;
	memset(bwn_pawatch_core, 0, sizeof(bwn_pawatch_core));
	memset(&bwn_pawatch_phy, 0, sizeof(bwn_pawatch_phy));
	memset(&bwn_pawatch_trg, 0, sizeof(bwn_pawatch_trg));
	memset(&bwn_pawatch_tpus, 0, sizeof(bwn_pawatch_tpus));
	bwn_pawatch_done = 0;
	bwn_pawatch_frames = frames;
}

void
bwn_pawatch_dump(char *buf, size_t buflen)
{
	struct bwn_pawatch_reg *w;
	off_t off = 0;
	int c, i;

	snprintf(buf + off, buflen - off, "frames %u", bwn_pawatch_done);
	off = strlen(buf);
	for (c = 0; c < 2; c++) {
		char nz[16];

		w = &bwn_pawatch_core[c];
		if (w->nonzero != 0)
			snprintf(nz, sizeof(nz), "%u", w->first_nz);
		else
			snprintf(nz, sizeof(nz), "-");
		snprintf(buf + off, buflen - off,
		    "; core%d reads %u nonzero %u first_nz %s max %04x "
		    "last %04x chg %u tail", c, w->reads, w->nonzero, nz,
		    w->max, w->last, w->changes);
		off = strlen(buf);
		for (i = 0; i < PAWATCH_TAIL; i++) {
			u_int k = (w->tail_next + i) % PAWATCH_TAIL;
			snprintf(buf + off, buflen - off, " %04x", w->tail[k]);
			off = strlen(buf);
		}
	}
}

/*
 * Queue one 802.11 frame (no FCS) at `rate` (500 kb/s units, which is also
 * b43's rate code). The frame is copied; the caller frees the mbuf.
 *
 * `rc` marks the frame as rate-control feedback. Only a frame that is
 * acknowledged says anything about the link, and only a data frame says
 * anything about the data rate, so both the caller and the group-address
 * case have to be able to say "ignore this one"; the rate is remembered
 * either way, and reported as BWN_TXRC_NONE when there is nothing to
 * learn.
 */
static int bwn_tx_queue(struct bwn_b43 *, struct mbuf *, int, bool, bool,
	    bool, int);
static void bwn_tx_kick(struct bwn_b43 *);

int bwn_b43_tx(struct bwn_b43 *b, struct mbuf *m, int rate,
	    bool noack, bool rc, int keyslot)
{
	return bwn_tx_queue(b, m, rate, noack, rc, false, keyslot);
}

int bwn_b43_tx_ampdu(struct bwn_b43 *b, struct mbuf *m, int rate, bool rc,
    int keyslot)
{
	if (!b->agg.on)
		return bwn_tx_queue(b, m, rate, false, rc, false, keyslot);
	return bwn_tx_queue(b, m, rate, false, rc, true, keyslot);
}

/* hw.bwn.txstrace: how many TX status packages to print. */
#ifdef BWN_DEBUG
int bwn_txs_trace_limit = 16;
#else
int bwn_txs_trace_limit;
#endif
static u_int bwn_txs_traced;

/*
 * A-MPDU knobs: MacTxControlLow bits cleared / set on aggregated frames
 * (0x0800 is wl's ASEQ, ucode-assigned sequence: off, the session's
 * sequence is ours), the MPDUs per aggregate (wl's rev >= 40 default 32),
 * retransmits before an MPDU is given up, status lines to trace.
 */
int bwn_agg_mcl_clr = 0x0800;
int bwn_agg_mcl_set = 0;
int bwn_agg_mpdumax = 32;
int bwn_agg_retries = 5;
/* host A-MPDUs: MPDUs per aggregate, and how many bytes of one the FIFO
 * holds before it goes on the air */
int bwn_hagg_mpdus = 16;
int bwn_hagg_preload = 0;
#ifdef BWN_DEBUG
int bwn_agg_trace = 24;
#else
int bwn_agg_trace;
#endif

/*
 * The aggregate fields of a slot's TX header (rev >= 40, TSO prefix at
 * `sb`): wl's hardware-aggregation send (mode 3): MCL AMPDU, the d11actxh
 * cache's PrimeMpduMax / FallbackMpduMax, AmpduDur (0x1528 & 0xfff0 | MPDU
 * density) and BAWin - 1; the TSO prefix's epoch bit flips whenever the
 * aggregate's parameters (here the rate) change, so the MAC does not mix
 * them.
 */
static void
bwn_tx_agg_hdr(struct bwn_b43 *b, uint8_t *sb, int rate)
{
	struct b43_wldev *dev = &b->dev;
	uint8_t *h = sb + 4;
	u16 mcl = h[BWN_ACTXH_PKT_MCL] | h[BWN_ACTXH_PKT_MCL + 1] << 8;

	mcl = (mcl | 0x0040 | (u16)bwn_agg_mcl_set) & ~(u16)bwn_agg_mcl_clr;
	bwn_put16(h + BWN_ACTXH_PKT_MCL, mcl);
	/* wl's AQM send clears MCH 0x4 for an aggregated frame: with it the
	 * MAC sends every VHT MPDU on its own */
	h[BWN_ACTXH_PKT_MCH] &= ~BWN_AC_TXC_VHT;
	h[0x66] = h[0x67] = (uint8_t)bwn_agg_mpdumax;
	bwn_put16(h + 0x68, 0x1520 | (b->agg.density & 0xf));
	h[0x6a] = b->agg.win - 1;
	/* a new epoch on a rate or channel/bandwidth change */
	if ((rate | dev->phy.chanspec << 8) != b->agg.lastrate) {
		b->agg.epoch ^= 1;
		b->agg.lastrate = rate | dev->phy.chanspec << 8;
	}
	sb[2] = b->agg.epoch ? 0x02 : 0;
}

static int
bwn_tx_queue(struct bwn_b43 *b, struct mbuf *m, int rate, bool noack,
	    bool rc, bool agg, int keyslot)
{
	struct b43_wldev *dev = &b->dev;
	struct bwn_txring *t = &b->tx;
	struct b43_dmadesc64 *d;
	size_t hdrlen = dev->dev->core_rev >= 40 ? BWN_ACTXH_LEN :
	    b43_txhdr_size(dev);
	unsigned int len = m->m_pkthdr.len;
	uint8_t *sb;
	uint64_t pa;
	u16 cookie;
	u32 ctl0, ctl1;
	size_t hdroff;
	int slot;

	if (b43_status(dev) < B43_STAT_STARTED || !t->ready)
		return ENXIO;
	if (dev->dev->core_rev < 40 && BWN_RATE_IS_VHT(rate))
		return EINVAL;		/* the fw598 header has no VHT */
	if (hdrlen + ((dev->dev->core_rev >= 40) ? 4 : 0) + len >
	    BWN_TX_SLOTSIZE || len < 10)
		return EMSGSIZE;

	bwn_spin_enter(b->lock);
	if (t->used >= BWN_TX_SLOTS - 1) {
		bwn_spin_exit(b->lock);
		return ENOBUFS;
	}
	slot = t->head;
	sb = t->buf + slot * BWN_TX_SLOTSIZE;
	/*
	 * rev >= 40: the 124-byte header follows wl's 4-byte TSO prefix
	 * (TSOInfo), which the engine strips. See docs/core.md, "TX header".
	 */
	hdroff = dev->dev->core_rev >= 40 ? 4 : 0;
	/* TSOInfo bit 0 clear selects the 4-byte prefix (wl
	 * wlc_tso_hdr_length); the slots are not zeroed, so clear it on every
	 * frame. hw.bwn.toe sets byte 0 (wl wlc_toe_add_hdr: 0x02). */
	memset(sb, 0, hdroff);
	if (hdroff != 0)
		sb[0] = (uint8_t)bwn_toe_prefix;
	/* hw.bwn.frameoff (debug): the 802.11 frame's offset from the slot
	 * start; 0 = right after the header (+128). */
	if (dev->dev->core_rev >= 40 && bwn_frame_off > 0)
		hdrlen = bwn_frame_off - hdroff;
	m_copydata(m, 0, len, sb + hdroff + hdrlen);
	if (dev->dev->core_rev >= 40) {
		/* wl frame ID: sequence (here the slot) above the fifo */
		cookie = (slot << bwn_txfid_seq_shift()) | BWN_TX_ENGINE;
		bwn_generate_txhdr_ac(dev, sb + hdroff, sb + hdroff + hdrlen, len,
		    rate, noack, cookie, b->tx_prot, keyslot);
		if (agg) {
			bwn_tx_agg_hdr(b, sb, rate);
			b->agg.queued++;
		}
		/* the hex dump is ~70 snprintf()s: every 64th frame only */
		if (bwn_rate_shift != 0 || bwn_hdr_poke[0] >= 0 ||
		    bwn_hdr_poke[1] >= 0 || bwn_hdr_poke[2] >= 0 ||
		    bwn_hdr_poke[3] >= 0 || (b->tx_queued & 63) == 0)
			bwn_hdr_probe(sb, hdroff, sb + hdroff);
	} else {
		/* b43 generate_cookie(): engine index + 1 in the top nibble */
		cookie = ((BWN_TX_ENGINE + 1) << 12) | slot;
		bwn_generate_txhdr(dev, (struct b43_txhdr *)sb, sb + hdrlen,
		    len, rate, noack, cookie);
		t->hrate[slot] = rate;
		t->nagg[slot] = 0;
		if (agg)
			b->agg.queued++;
		if (bwn_txs_traced < (u_int)bwn_txs_trace_limit) {
			const struct b43_txhdr *th = (const void *)sb;

			b43info(dev->wl, "txh fc %02x%02x len %u rate %u mac_ctl "
			    "%08x phy_ctl %04x ctl1 %04x eft %02x cookie %04x "
			    "hdrlen %zu\n", sb[hdrlen + 1], sb[hdrlen], len,
			    rate, le32_to_cpu(th->mac_ctl),
			    le16_to_cpu(th->phy_ctl), le16_to_cpu(th->phy_ctl1),
			    th->extra_ft, cookie, hdrlen);
		}
	}
	/*
	 * Written before t->head moves, which is the same ordering the DMA
	 * descriptor gets below: the interrupt cannot see this slot until
	 * the index is poked, and by then the rate is here.
	 */
	t->rc_rate[slot] = (rc && !noack) ? (uint8_t)rate : BWN_TXRC_NONE;
	t->len[slot] = hdroff + hdrlen + len;
	t->agg[slot] = agg ? 1 : 0;
	t->aseq[slot] = len >= 24 ? le16dec(sb + hdroff + hdrlen + 22) >> 4 : 0;
	if (rc && !noack)
		b->tx_rc_queued++;
	bus_dmamap_sync(t->dmat, t->bufmap, slot * BWN_TX_SLOTSIZE,
	    BWN_TX_SLOTSIZE, BUS_DMASYNC_PREWRITE);

	pa = t->bufmap->dm_segs[0].ds_addr + (uint64_t)slot * BWN_TX_SLOTSIZE;
	d = (struct b43_dmadesc64 *)t->desc + slot;
	ctl0 = B43_DMA64_DCTL0_FRAMESTART | B43_DMA64_DCTL0_FRAMEEND |
	    B43_DMA64_DCTL0_IRQ;
	if (slot == BWN_TX_SLOTS - 1)
		ctl0 |= B43_DMA64_DCTL0_DTABLEEND;
	ctl1 = (hdroff + hdrlen + len) & B43_DMA64_DCTL1_BYTECNT;
	d->control0 = cpu_to_le32(ctl0);
	d->control1 = cpu_to_le32(ctl1);
	d->address_low = cpu_to_le32(bwn_dma_lo(dev, pa));
	d->address_high = cpu_to_le32(bwn_dma_hi(dev, pa));
	bus_dmamap_sync(t->dmat, t->descmap, 0, B43_DMA64_RINGMEMSIZE,
	    BUS_DMASYNC_PREWRITE);
	{
		static bool once;

		if (!once) {
			once = true;
			b43info(dev->wl, "TX buffers at pa 0x%llx\n",
			    (unsigned long long)t->bufmap->dm_segs[0].ds_addr);
		}
	}

	t->head = (slot + 1) % BWN_TX_SLOTS;
	t->used++;
	b->tx_queued++;
	wmb();
	if (bwn_tx_force == 3) {
		/*
		 * Pre-doorbell half of hw.bwn.txforce=3, engine still idle:
		 * 0x491D is the RFSEQ trigger the ucode TX-start chain commits
		 * (rx2tx + updategains + scd_shut_off + ocl_wake_on_rifs).
		 */
		b43_phy_write(dev, 0x402, 0x491d);
	}
	/* op64_poke_tx(), through the VHT/other gate */
	t->vht[slot] = agg && BWN_RATE_IS_VHT(rate);
	bwn_tx_kick(b);
	if (bwn_tx_force > 0) {
		/* hw.bwn.txforce post-doorbell write: 1 and 3 = 0x491D,
		 * 2 = raw rx2tx 0x0001. */
		b43_phy_write(dev, 0x402,
		    bwn_tx_force == 2 ? 0x0001 : 0x491d);
	}
	if (bwn_tx_flushread > 0 && dev->dev->core_rev >= 40) {
		/*
		 * hw.bwn.txflush: wl's wlc_txfifo tail, a discarded read of
		 * MACCTL after the doorbell (PCIe posted-write flush); after
		 * the txforce write so it flushes that too.
		 */
		(void)b43_read32(dev, B43_MMIO_MACCTL);
	}
	if (bwn_pawatch_frames > 0) {
		u_int budget = (u_int)bwn_pawatch_ms * PAWATCH_READS_PER_MS;
		u_int i;

		bwn_pawatch_frames--;
		for (i = 0; i < budget; i++) {
			bwn_pawatch_sample(&bwn_pawatch_core[0],
			    b43_radio_read(dev, 0x6f));
			bwn_pawatch_sample(&bwn_pawatch_core[1],
			    b43_radio_read(dev, 0x26f));
			if ((i & 3) == 0) {
				bwn_pawatch_sample(&bwn_pawatch_phy,
				    b43_phy_read(dev, 0x403));
				bwn_pawatch_sample(&bwn_pawatch_trg,
				    b43_phy_read(dev, 0x402));
				bwn_pawatch_sample(&bwn_pawatch_tpus,
				    b43_phy_read(dev, 0x720));
			}
		}
		bwn_pawatch_done++;
		b43info(dev->wl, "pawatch %u: core0 nz %u/%u max %04x, "
		    "core1 nz %u/%u max %04x, rfseqst nz %u/%u max %04x, "
		    "trg nz %u/%u max %04x, tpus nz %u/%u max %04x\n",
		    bwn_pawatch_done,
		    bwn_pawatch_core[0].nonzero, bwn_pawatch_core[0].reads,
		    bwn_pawatch_core[0].max,
		    bwn_pawatch_core[1].nonzero, bwn_pawatch_core[1].reads,
		    bwn_pawatch_core[1].max,
		    bwn_pawatch_phy.nonzero, bwn_pawatch_phy.reads,
		    bwn_pawatch_phy.max,
		    bwn_pawatch_trg.nonzero, bwn_pawatch_trg.reads,
		    bwn_pawatch_trg.max,
		    bwn_pawatch_tpus.nonzero, bwn_pawatch_tpus.reads,
		    bwn_pawatch_tpus.max);
	}
	bwn_spin_exit(b->lock);
	return 0;
}

/* Free TX slots, for if_start's back-pressure. */
int bwn_b43_tx_space(struct bwn_b43 *b)
{
	struct bwn_txring *t = &b->tx;

	if (!t->ready)
		return 0;
	return BWN_TX_SLOTS - 1 - t->used;
}

void bwn_b43_set_prot(struct bwn_b43 *b, bool prot)
{
	b->tx_prot = prot;
}

/* corerev >= 40 TX status words 3 and 4 (wl d11.h frmtxstatus3/4) */
#define BWN_MMIO_XMITSTAT_2	0x178
#define BWN_MMIO_XMITSTAT_3	0x17C

static void
bwn_txd_count(struct bwn_b43 *b, u_int len, bool acked)
{
	int k = len < 300 ? 0 : len < 1100 ? 1 : 2;

	if (acked)
		b->txd_ok[k]++;
	else
		b->txd_fail[k]++;
}

/*
 * Host A-MPDUs (BWN_HOST_AMPDU): turn the `n` queued slots from `first` into
 * one, as brcmsmac's brcms_c_ampdu_add_frame() and _finalize(): the first,
 * middle and last marks, and in the first one's PLCP the A-MPDU flag, its
 * whole length and the L-SIG length for that. `ndelim` empty delimiters keep
 * short MPDUs as far apart as the AP asks (none after the last).
 */
static u_int
bwn_agg_ndelim(const struct bwn_b43 *b, u8 rate, u_int plen)
{
	/* density code 1 is 1/4 us, each further one doubles; rate x 500 kb/s */
	u_int min = b->agg.density == 0 ? 0 :
	    (((u_int)bwn_ht_txrate(rate & 0x0f, false) << b->agg.density) +
	    127) / 128;
	u_int have = roundup(plen, 4) + 4;

	return min > have ? howmany(min - have, 4) : 0;
}

static void
bwn_tx_agg_build(struct bwn_b43 *b, int first, int n)
{
	struct bwn_txring *t = &b->tx;
	const size_t hl = b43_txhdr_size(&b->dev);
	u_int total = 0, bytes = 0;
	int i;

	for (i = 0; i < n; i++) {
		int slot = (first + i) % BWN_TX_SLOTS;
		struct b43_txhdr *h = (void *)(t->buf + slot * BWN_TX_SLOTSIZE);
		u_int plen = t->len[slot] - hl + BWN_FCS_LEN;

		bytes += t->len[slot];
		u32 mc = le32_to_cpu(h->mac_ctl) &
		    ~(B43_TXH_MAC_AMPDU | B43_TXH_MAC_STMSDU);

		if (i < n - 1) {
			u_int nd = bwn_agg_ndelim(b, t->hrate[slot], plen);

			h->rts_plcp_fb.raw[5] = nd;
			total += roundup(plen, 4) + (nd + 1) * 4;
			mc |= i == 0 ? B43_TXH_MAC_AMPDU_FIRST |
			    B43_TXH_MAC_STMSDU : B43_TXH_MAC_AMPDU_INTER;
		} else {
			total += plen + 4;
			mc |= B43_TXH_MAC_AMPDU_LAST;
		}
		h->mac_ctl = cpu_to_le32(mc);
	}
	{
		struct b43_txhdr *h = (void *)(t->buf + first * BWN_TX_SLOTSIZE);
		u8 *p = h->format_598.plcp.raw;

		p[1] = total & 0xff;
		p[2] = total >> 8;
		p[3] |= 0x08;				/* aggregation */
		h->mimo_modelen = h->mimo_ratelen_fb = cpu_to_le16(
		    bwn_ht_lsig_len(t->hrate[first] & 0x0f, total));
		h->format_598.preload_size = cpu_to_le16(
		    MIN(bytes, (u_int)bwn_hagg_preload));
	}
	for (i = 0; i < n; i++)
		bus_dmamap_sync(t->dmat, t->bufmap,
		    ((first + i) % BWN_TX_SLOTS) * BWN_TX_SLOTSIZE, hl,
		    BUS_DMASYNC_PREWRITE);
}

/*
 * What of the queue goes to the engine now: single frames at once; frames of
 * the block ack session in aggregates of equal rate, up to 16 MPDUs and 4 ms
 * of air. Two aggregates in flight at most, the second only once it is worth
 * it, so that frames gather while the first is on the air.
 */
static void
bwn_tx_kick_host(struct bwn_b43 *b)
{
	struct bwn_txring *t = &b->tx;
	const size_t hl = b43_txhdr_size(&b->dev);

	while (t->posted < t->used) {
		int slot = t->hw_head, n = 1;
		u8 rate = t->hrate[slot];

		if (t->agg[slot]) {
			if (rate & BWN_RATE_HT) {
				u_int max = bwn_ht_txrate(rate & 0x0f, false) *
				    250, sum = t->len[slot] - hl + 8;

				for (; n < bwn_hagg_mpdus &&
				    t->posted + n < t->used; n++) {
					int s = (slot + n) % BWN_TX_SLOTS;

					sum += roundup(t->len[s] - hl + 8, 4);
					if (!t->agg[s] || t->hrate[s] != rate ||
					    sum > max)
						break;
				}
			}
			if (t->nfly >= 2 ||
			    (t->nfly == 1 && n < bwn_hagg_mpdus / 2))
				break;
			if (n > 1)
				bwn_tx_agg_build(b, slot, n);
			t->nagg[slot] = n;
			t->nfly++;
		}
		t->hw_head = (slot + n) % BWN_TX_SLOTS;
		t->posted += n;
	}
}

/* Hand one filled slot to the engine (descriptor + doorbell); b->lock held. */
/*
 * Give queued slots to the engine, never VHT and other frames in flight
 * together: with VHT aggregates and HT or legacy frames (block ack
 * requests, management, non-aggregated data) in the engine at once the
 * microcode stops transmitting (docs/driver.md, "TX stall recovery").
 * A slot of the other kind waits until the TX status path has retired
 * every frame in flight; b->lock held.
 */
static void
bwn_tx_kick(struct bwn_b43 *b)
{
	struct bwn_txring *t = &b->tx;
	int start = t->hw_head;

	if (BWN_HOST_AMPDU(b->dev.dev->core_rev))
		bwn_tx_kick_host(b);
	else while (t->posted < t->used) {
		int slot = t->hw_head;

		if (t->posted > 0 && t->vht[slot] != t->hw_vht)
			break;
		t->hw_vht = t->vht[slot];
		t->hw_head = (slot + 1) % BWN_TX_SLOTS;
		t->posted++;
	}
	if (t->hw_head == start)
		return;
	wmb();
	bwn_tx_write(b, B43_DMA64_TXINDEX,
	    bwn_dma_index(&b->dev, t->descmap->dm_segs[0].ds_addr, t->hw_head));
}

static void
bwn_tx_post(struct bwn_b43 *b, int slot)
{
	struct b43_wldev *dev = &b->dev;
	struct bwn_txring *t = &b->tx;
	struct b43_dmadesc64 *d;
	uint64_t pa;
	u32 ctl0;

	bus_dmamap_sync(t->dmat, t->bufmap, slot * BWN_TX_SLOTSIZE,
	    BWN_TX_SLOTSIZE, BUS_DMASYNC_PREWRITE);
	pa = t->bufmap->dm_segs[0].ds_addr + (uint64_t)slot * BWN_TX_SLOTSIZE;
	d = (struct b43_dmadesc64 *)t->desc + slot;
	ctl0 = B43_DMA64_DCTL0_FRAMESTART | B43_DMA64_DCTL0_FRAMEEND |
	    B43_DMA64_DCTL0_IRQ;
	if (slot == BWN_TX_SLOTS - 1)
		ctl0 |= B43_DMA64_DCTL0_DTABLEEND;
	d->control0 = cpu_to_le32(ctl0);
	d->control1 = cpu_to_le32(t->len[slot] & B43_DMA64_DCTL1_BYTECNT);
	d->address_low = cpu_to_le32(bwn_dma_lo(dev, pa));
	d->address_high = cpu_to_le32(bwn_dma_hi(dev, pa));
	bus_dmamap_sync(t->dmat, t->descmap, 0, B43_DMA64_RINGMEMSIZE,
	    BUS_DMASYNC_PREWRITE);
	t->head = (slot + 1) % BWN_TX_SLOTS;
	t->used++;
	b->tx_queued++;
	/* host A-MPDUs: at the end of bwn_tx_status(), all of them together */
	if (!BWN_HOST_AMPDU(dev->dev->core_rev))
		bwn_tx_kick(b);
}

/*
 * The rate of an aggregated MPDU's n-th retransmission: n MCSs below the
 * rate it first went out at, same streams, MCS 0 at the lowest (wl's rate
 * fallback). Retrying at the first rate repeats the failure: under a rate
 * the AP cannot take, the same MPDUs failed every retry and were dropped.
 */
static int
bwn_tx_retry_rate(int rate, int n)
{
	int mcs;

	if (BWN_RATE_IS_VHT(rate)) {
		mcs = MAX((rate & BWN_RATE_VHT_MCS) - n, 0);
		return (rate & ~BWN_RATE_VHT_MCS) | mcs;
	}
	if (rate & BWN_RATE_HT) {
		mcs = MAX((rate & 7) - n, 0);
		return (rate & ~7) | mcs;
	}
	return rate;
}

/*
 * Retransmit an aggregated MPDU the block ack did not cover: a copy of its
 * (already retired) slot at the head, with the Retry bit, the new slot's
 * frame ID and the header rebuilt for the fallback rate. Same sequence
 * number and CCMP PN; CCMP masks Retry out of its AAD. The head is never
 * the retired slot itself. Rate control still hears the outcome under the
 * rate the MPDU first went out at (`rate`).
 */
static bool
bwn_tx_requeue(struct bwn_b43 *b, int old, int rate)
{
	struct b43_wldev *dev = &b->dev;
	struct bwn_txring *t = &b->tx;
	const bool host = BWN_HOST_AMPDU(dev->dev->core_rev);
	const size_t fo = host ? b43_txhdr_size(dev) : 4 + BWN_ACTXH_LEN;
	uint8_t *dst, *h;
	int slot = t->head, frate, keyslot;
	u16 frameid = (slot << bwn_txfid_seq_shift()) | BWN_TX_ENGINE;

	if (t->used >= BWN_TX_SLOTS - 1 || bwn_frame_off > 0 ||
	    t->len[old] < fo + 24)
		return false;
	dst = t->buf + slot * BWN_TX_SLOTSIZE;
	memcpy(dst, t->buf + old * BWN_TX_SLOTSIZE, t->len[old]);
	dst[fo + 1] |= 0x08;				/* FC1 Retry */
	h = dst + 4;
	frate = rate == BWN_TXRC_NONE ? -1 :
	    bwn_tx_retry_rate(rate, t->agg[old]);
	if (host) {
		if (frate < 0)
			frate = t->hrate[old];
		bwn_generate_txhdr(dev, (struct b43_txhdr *)dst, dst + fo,
		    t->len[old] - fo, frate, false,
		    ((BWN_TX_ENGINE + 1) << 12) | slot);
		t->hrate[slot] = frate;
		t->nagg[slot] = 0;
	} else if (frate >= 0 && frate != rate) {
		keyslot = h[0x64] == 5 << 4 ? h[0x65] : -1;
		bwn_generate_txhdr_ac(dev, h, dst + fo, t->len[old] - fo,
		    frate, false, frameid, b->tx_prot, keyslot);
		bwn_tx_agg_hdr(b, dst, frate);
	} else {
		bwn_put16(h + BWN_ACTXH_PKT_FRAMEID, frameid);
		frate = rate;
	}
	t->len[slot] = t->len[old];
	t->agg[slot] = t->agg[old] + 1;
	t->aseq[slot] = t->aseq[old];
	t->rc_rate[slot] = (uint8_t)rate;
	t->vht[slot] = BWN_RATE_IS_VHT(frate);
	bwn_tx_post(b, slot);
	return true;
}

/* One MPDU of a finished aggregate, at the ring's tail. */
static void
bwn_tx_agg_retire(struct bwn_b43 *b, bool acked)
{
	struct bwn_txring *t = &b->tx;
	int slot = t->tail, rate = t->rc_rate[slot];

	t->rc_rate[slot] = BWN_TXRC_NONE;
	t->tail = (slot + 1) % BWN_TX_SLOTS;
	t->used--;
	t->posted--;
	b->agg.mpdu++;
	bwn_txd_count(b, t->len[slot], acked);
	if (acked) {
		b->agg.acked++;
		b->tx_acked++;
	} else if (t->agg[slot] && t->agg[slot] <= bwn_agg_retries &&
	    bwn_tx_requeue(b, slot, rate)) {
		b->agg.retried++;
		return;		/* its outcome comes with the retransmit */
	} else {
		b->tx_failed++;
		if (t->agg[slot]) {
			b->agg.dropped++;
			bwn_txout_add(b, BWN_TXOUT_DROP, false, 0, 0,
			    t->aseq[slot]);
		}
	}
	/* the transmissions it took: retransmits are tries too */
	bwn_txout_add(b, BWN_TXOUT_DONE, acked, MAX(t->agg[slot], 1), rate, 0);
}

/*
 * The status of a host A-MPDU (brcms_c_ampdu_dotxstatus()): with a block ack
 * the first package has bits 0-3 of the bitmap and the first sequence number,
 * and a second one follows with the rest. One MPDU alone went out as a plain
 * frame and has a plain frame's status.
 */
static void
bwn_tx_status_host(struct bwn_b43 *b, u16 st, u32 v1)
{
	struct b43_wldev *dev = &b->dev;
	struct bwn_txring *t = &b->tx;
	int n = t->nagg[t->tail], i;
	uint64_t bits = 0;
	u16 start = (v1 & 0xffff) >> 4;
	bool ba = false;

	if (n > 1 && (st & 0x0002)) {
		u32 s1 = 0;

		for (i = 0; i < 20; i++) {
			s1 = b43_read32(dev, B43_MMIO_XMITSTAT_0);
			if (s1 & 0x00000001)
				break;
			DELAY(1);
		}
		if (s1 & 0x00000001) {
			bits = (uint64_t)b43_read32(dev,
			    B43_MMIO_XMITSTAT_1) << 32 | (s1 & 0xffffff00) |
			    (s1 & 0x1e) << 3 | (st & 0xf000) >> 12;
			ba = true;
		} else
			b->agg.badcnt++;
	}
	b->agg.st++;
	b->agg.hist[n >= 16 ? 4 : n >= 8 ? 3 : n >= 4 ? 2 : n >= 2 ? 1 : 0]++;
	if (b->agg.traced < (u_long)bwn_agg_trace) {
		b->agg.traced++;
		b43info(dev->wl, "hagg %02x st %04x n %d start %u seq %u ba %016llx "
		    "tail %d used %d\n", t->hrate[t->tail], st, n, start, t->aseq[t->tail],
		    (unsigned long long)bits, t->tail, t->used);
	}
	t->nagg[t->tail] = 0;
	t->nfly--;
	for (i = 0; i < n && t->posted > 0; i++) {
		u16 d = (t->aseq[t->tail] - start) & 0xfff;

		bwn_tx_agg_retire(b, n == 1 ? (st & 0x0002) != 0 :
		    ba && d < 64 && (bits >> d & 1));
	}
}

/*
 * The status of an aggregate, corerev >= 40 (wl's wlc_ampdu_dotxstatus
 * with wlc_bmac_txstatus's struct): s1 bits 14:8 count the MPDUs the MAC
 * consumed from the FIFO, and the second package's s6/s7 are the block-ack
 * bitmap, bit i for the i-th of them. There is no third package (wl's
 * pre-40 0x170 poll would consume the next status). s2's low half is
 * the first MPDU's sequence number. Acked MPDUs retire; the others are
 * retransmitted bwn_agg_retries times, then given up (ampdu_drop, a BAR).
 */
static void
bwn_tx_status_agg(struct bwn_b43 *b, u16 st, u32 s2, u32 s6, u32 s7,
    u16 cookie)
{
	struct b43_wldev *dev = &b->dev;
	struct bwn_txring *t = &b->tx;
	uint64_t bits = (uint64_t)s7 << 32 | s6;
	u_int ncons = (st & 0x7F00) >> 8, cnt = ncons, i;

	b->agg.st++;
	b->txd_aggsupp[(st >> 4) & 0xf]++;
	/* aggregate sizes: 1, 2-3, 4-7, 8-15, 16+ MPDUs */
	b->agg.hist[ncons >= 16 ? 4 : ncons >= 8 ? 3 : ncons >= 4 ? 2 :
	    ncons >= 2 ? 1 : 0]++;
	if (cnt == 0 || cnt > (u_int)t->posted) {
		b->agg.badcnt++;
		cnt = cnt == 0 ? 1 : t->posted;
	}
	if (b->agg.traced < (u_long)bwn_agg_trace) {
		b->agg.traced++;
		b43info(dev->wl, "agg st %04x s2 %08x ncons %u ba %08x %08x "
		    "cookie %04x tail %d used %d\n", st, s2, ncons, s6, s7,
		    cookie, t->tail, t->used);
	}
	for (i = 0; i < cnt && t->posted > 0; i++)
		bwn_tx_agg_retire(b, i < 64 && (bits >> i & 1));
}

void bwn_b43_ampdu_set(struct bwn_b43 *b, bool on, int win, int density)
{
	bwn_spin_enter(b->lock);
	b->agg.on = on;
	b->agg.win = win < 1 ? 1 : win > 64 ? 64 : win;
	b->agg.density = density;
	b->agg.epoch ^= 1;
	b->agg.lastrate = -1;
	bwn_spin_exit(b->lock);
}

void bwn_b43_ampdu_stats(struct bwn_b43 *b, char *buf, size_t len)
{
	struct bwn_agg *a = &b->agg;

	snprintf(buf, len, "%s win %u; queued %lu, statuses %lu (%lu.%02lu "
	    "MPDU each), MPDUs %lu acked %lu retried %lu dropped %lu; "
	    "bad count %lu; sizes 1:%lu 2-3:%lu 4-7:%lu 8-15:%lu 16+:%lu",
	    a->on ? "on" : "off", a->win, a->queued, a->st,
	    a->st ? a->mpdu / a->st : 0,
	    a->st ? (a->mpdu * 100 / a->st) % 100 : 0,
	    a->mpdu, a->acked, a->retried, a->dropped, a->badcnt,
	    a->hist[0], a->hist[1], a->hist[2], a->hist[3], a->hist[4]);
}

/*
 * handle_irq_transmit_status(): drain XMITSTAT. Slots complete in order on
 * one ring, so each final (non-intermediate) status retires the tail slot.
 */
void bwn_tx_status(struct bwn_b43 *b)
{
	struct b43_wldev *dev = &b->dev;
	struct bwn_txring *t = &b->tx;
	u32 v0, v1;
	u16 tmp, cookie;
	bool acked;
	int frames, rate;

	for (;;) {
		int rslot;

		v0 = b43_read32(dev, B43_MMIO_XMITSTAT_0);
		if (!(v0 & 0x00000001))
			break;
		v1 = b43_read32(dev, B43_MMIO_XMITSTAT_1);
		cookie = v0 >> 16;
		tmp = v0 & 0x0000FFFF;
		if (dev->dev->core_rev >= 40) {
			/*
			 * wl wlc_bmac_txstatus(), corerev >= 40: two packages of
			 * four words, both from 0x170-0x17c, and a different bit
			 * layout - ACK is 0x8000 (or implied by more than one
			 * consumed frame), suppression is bits 7:4, 0x0004 is
			 * intermediate, the TX count is spread over s3/s4.
			 */
			u32 s3, s4, s5, s6, s7, s8;
			u16 ncons;

			s3 = b43_read32(dev, BWN_MMIO_XMITSTAT_2);
			s4 = b43_read32(dev, BWN_MMIO_XMITSTAT_3);
			s5 = b43_read32(dev, B43_MMIO_XMITSTAT_0);
			s6 = b43_read32(dev, B43_MMIO_XMITSTAT_1);
			s7 = b43_read32(dev, BWN_MMIO_XMITSTAT_2);
			s8 = b43_read32(dev, BWN_MMIO_XMITSTAT_3);
			if (bwn_txs_traced < (u_int)bwn_txs_trace_limit) {
				bwn_txs_traced++;
				b43info(dev->wl, "txs %08x %08x %08x %08x %08x "
				    "%08x %08x %08x\n", v0, v1, s3, s4, s5, s6,
				    s7, s8);
			}
			if (!(s5 & 0x00000001))	/* package 2 must follow */
				break;
			if (tmp & 0x0004)	/* intermediate */
				continue;
			if (t->posted > 0 && t->agg[t->tail]) {
				bwn_tx_status_agg(b, tmp, v1, s6, s7, cookie);
				continue;
			}
			ncons = (tmp & 0x7F00) >> 8;
			acked = ncons <= 1 ? !!(tmp & 0x8000) : true;
			/*
			 * Total tries: s5 bits 23:16 (the second package
			 * repeats s3's low byte for acked frames, and carries
			 * the count alone for failed ones, where s3/s4 read 0;
			 * s3 bits 23:16 are a constant 1, not a try count).
			 */
			frames = (s5 >> 16) & 0xFF;
			if (frames == 0)
				frames = s3 & 0xFF;
			(void)s4;
		} else {
			if (bwn_txs_traced < (u_int)bwn_txs_trace_limit) {
				bwn_txs_traced++;
				b43info(dev->wl, "txs %08x %08x\n", v0, v1);
			}
			if (t->posted > 0 && t->nagg[t->tail] > 0 &&
			    (t->nagg[t->tail] > 1 || !(tmp & 0x0040))) {
				bwn_tx_status_host(b, tmp, v1);
				continue;
			}
			if (tmp & 0x0040)	/* intermediate */
				continue;
			acked = !!(tmp & 0x0002);
			frames = (tmp & 0xF000) >> 12;
		}
		(void)v1;
		if (dev->dev->core_rev >= 40) {
			if ((cookie & BWN_TXFID_QUEUE_MASK) != BWN_TX_ENGINE ||
			    t->posted == 0)
				continue;
			rslot = cookie >> bwn_txfid_seq_shift();
		} else {
			if ((cookie >> 12) != BWN_TX_ENGINE + 1 || t->posted == 0)
				continue;
			rslot = cookie & 0x0FFF;
		}
		/*
		 * The cookie names the slot this status is for. Its rate is
		 * read here, not in the retirement walk: a tail ahead of the
		 * status would drain the ring without a match and lose it.
		 */
		rate = BWN_TXRC_NONE;
		if (rslot >= 0 && rslot < BWN_TX_SLOTS) {
			rate = t->rc_rate[rslot];
			t->rc_rate[rslot] = BWN_TXRC_NONE;
			bwn_txd_count(b, t->len[rslot], acked);
		}
		if (dev->dev->core_rev >= 40)
			b->txd_supp[(tmp >> 4) & 0xf]++;
		/* retire everything up to and including this slot */
		while (t->posted > 0) {
			int slot = t->tail;

			t->tail = (slot + 1) % BWN_TX_SLOTS;
			t->used--;
			t->posted--;
			if (t->nagg[slot] > 0) {	/* its status was lost */
				t->nagg[slot] = 0;
				t->nfly--;
			}
			if (slot == rslot)
				break;
		}
		if (acked)
			b->tx_acked++;
		else
			b->tx_failed++;
		bwn_txout_add(b, BWN_TXOUT_DONE, acked, frames, rate, 0);
	}
	/* retired frames may let held ones of the other kind go */
	bwn_tx_kick(b);
}

/* "supp" histograms and outcomes by length for hw.bwn.rxstats */
void bwn_b43_tx_diag(struct bwn_b43 *b, char *buf, size_t len)
{
	size_t o;
	int i;

	o = snprintf(buf, len, "; tx by len ok/fail <300 %lu/%lu <1100 %lu/%lu "
	    "big %lu/%lu; supp", b->txd_ok[0], b->txd_fail[0], b->txd_ok[1],
	    b->txd_fail[1], b->txd_ok[2], b->txd_fail[2]);
	for (i = 0; i < 16 && o < len; i++)
		if (b->txd_supp[i] != 0)
			o += snprintf(buf + o, len - o, " %d:%lu", i, b->txd_supp[i]);
	if (o < len)
		o += snprintf(buf + o, len - o, "; aggsupp");
	for (i = 0; i < 16 && o < len; i++)
		if (b->txd_aggsupp[i] != 0)
			o += snprintf(buf + o, len - o, " %d:%lu", i, b->txd_aggsupp[i]);
}
