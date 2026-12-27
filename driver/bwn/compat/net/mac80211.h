/* SPDX-License-Identifier: GPL-2.0 */
/*
 * The mac80211/cfg80211 types the b43 PHY and core code reach: the band and
 * channel description. bwn(4) fills hw->conf.chandef from net80211.
 */
#ifndef BWN_COMPAT_MAC80211_H
#define BWN_COMPAT_MAC80211_H

#include "bwn_linux.h"

enum nl80211_band {
	NL80211_BAND_2GHZ,
	NL80211_BAND_5GHZ,
	NL80211_BAND_60GHZ,
};

enum nl80211_channel_type {
	NL80211_CHAN_NO_HT,
	NL80211_CHAN_HT20,
	NL80211_CHAN_HT40MINUS,
	NL80211_CHAN_HT40PLUS,
};

enum nl80211_chan_width {
	NL80211_CHAN_WIDTH_20_NOHT,
	NL80211_CHAN_WIDTH_20,
	NL80211_CHAN_WIDTH_40,
	NL80211_CHAN_WIDTH_80,
	NL80211_CHAN_WIDTH_80P80,
	NL80211_CHAN_WIDTH_160,
};

enum nl80211_iftype {
	NL80211_IFTYPE_UNSPECIFIED,
	NL80211_IFTYPE_ADHOC,
	NL80211_IFTYPE_STATION,
	NL80211_IFTYPE_AP,
	NL80211_IFTYPE_AP_VLAN,
	NL80211_IFTYPE_WDS,
	NL80211_IFTYPE_MONITOR,
	NL80211_IFTYPE_MESH_POINT,
};

#define IEEE80211_CHAN_DISABLED		(1 << 0)
#define IEEE80211_CHAN_NO_IR		(1 << 1)

struct ieee80211_channel {
	enum nl80211_band	band;
	u32			center_freq;
	u16			hw_value;
	u32			flags;
	int			max_power;
};

struct cfg80211_chan_def {
	struct ieee80211_channel	*chan;
	enum nl80211_chan_width		width;
	u32				center_freq1;
	u32				center_freq2;
};

static inline enum nl80211_channel_type
cfg80211_get_chandef_type(const struct cfg80211_chan_def *chandef)
{
	switch (chandef->width) {
	case NL80211_CHAN_WIDTH_20_NOHT:
		return NL80211_CHAN_NO_HT;
	case NL80211_CHAN_WIDTH_20:
		return NL80211_CHAN_HT20;
	case NL80211_CHAN_WIDTH_40:
		if (chandef->center_freq1 > chandef->chan->center_freq)
			return NL80211_CHAN_HT40PLUS;
		return NL80211_CHAN_HT40MINUS;
	default:
		return NL80211_CHAN_NO_HT;
	}
}

struct ieee80211_conf {
	struct cfg80211_chan_def	chandef;
};

struct wiphy {
	char	fw_version[32];
	u32	hw_version;
};
#define wiphy_name(w)	"bwn"

struct ieee80211_hw {
	struct ieee80211_conf	conf;
	void			*priv;
	struct wiphy		*wiphy;
	int			queues;
};

/* mac80211 RX filter flags (b43_adjust_opmode) */
#define FIF_ALLMULTI		(1 << 1)
#define FIF_FCSFAIL		(1 << 2)
#define FIF_PLCPFAIL		(1 << 3)
#define FIF_BCN_PRBRESP_PROMISC	(1 << 4)
#define FIF_CONTROL		(1 << 5)
#define FIF_OTHER_BSS		(1 << 6)
#define FIF_PSPOLL		(1 << 7)
#define FIF_PROBE_REQ		(1 << 8)

#define ieee80211_queue_work(hw, work)	do { } while (0)

#endif /* BWN_COMPAT_MAC80211_H */
