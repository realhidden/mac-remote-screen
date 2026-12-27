#!/usr/bin/env python3
"""
Patch NetBSD's sys/dev/ic/wi.c so a net80211 scan request works on wi(4).

    patch-wi.py path/to/sys/dev/ic/wi.c      (idempotent: MRS_WI_SCAN marks it)

Upstream wi(4) lets the firmware scan and roam by itself and keeps scan
results in its private sc_aps table, filled only through the WaveLAN ioctl
(wiconfig -D). A net80211 scan request (IEEE80211_IOC_SCAN_REQ: `ifconfig
wi0 list scan`, wpa_supplicant's bsd driver) only moves ic_state to SCAN:
wi_newstate() never asks the firmware to scan, nothing reaches ic_scan and
RTM_IEEE80211_SCAN is never sent, so `ifconfig` sleeps forever and
wpa_supplicant stays in SCANNING. Seen on the iMac G4's original AirPort
(Lucent Hermes, firmware 8.70).

The patch:
  1. wi_newstate(SCAN) asks the firmware for its scan table (wi_scan_ap),
     and leaves the state alone when the firmware is associated (RUN).
  2. wi_scan_result() copies the table into ic_scan and sends the scan-done
     routing message.
  3. wi_watchdog() sends scan-done when the firmware never answers, so a
     waiter cannot hang.
"""
import sys

p = sys.argv[1]
s = open(p).read()
if "MRS_WI_SCAN" in s:
    print("wi.c: scan patch already applied")
    sys.exit(0)


def sub(old, new):
    global s
    assert s.count(old) == 1, "wi.c changed: anchor not unique: %r" % old[:60]
    s = s.replace(old, new)


# 1. Ask the firmware to scan.
sub("""	case IEEE80211_S_SCAN:
	case IEEE80211_S_AUTH:
	case IEEE80211_S_ASSOC:
		ic->ic_state = nstate; /* NB: skip normal ieee80211 handling */
""", """	case IEEE80211_S_SCAN:
		/* MRS_WI_SCAN: the firmware scans; ask it for the table. */
		if (sc->sc_enabled && ic->ic_opmode == IEEE80211_M_STA)
			(void)wi_scan_ap(sc, 0x3fff, 0x000f);
		if (ostate == IEEE80211_S_RUN)	/* still associated */
			return 0;
		/* FALLTHROUGH */
	case IEEE80211_S_AUTH:
	case IEEE80211_S_ASSOC:
		ic->ic_state = nstate; /* NB: skip normal ieee80211 handling */
""")

# 2. Results into net80211's scan table, then tell the waiters.
sub("""done:
	/* Done scanning */
	sc->sc_scan_timer = 0;
""", """done:
	/* Done scanning */
	sc->sc_scan_timer = 0;
	wi_scan_to_net80211(sc);	/* MRS_WI_SCAN */
""")
sub("""STATIC void
wi_scan_result(struct wi_softc *sc, int fid, int cnt)
{""", """/*
 * MRS_WI_SCAN: copy the firmware's scan table (sc_aps) into ic_scan, where
 * IEEE80211_IOC_SCAN_RESULTS reads it, and send RTM_IEEE80211_SCAN. Entries
 * from an earlier scan that are not in this one are hidden the way
 * ieee80211_ioctl_getscanresults() skips pre-scan nodes (ni_chan ANYC).
 */
STATIC void
wi_scan_to_net80211(struct wi_softc *sc)
{
	struct ieee80211com *ic = &sc->sc_ic;
	struct ieee80211_node *ni;
	struct wi_apinfo *ap;
	int i, q;

	TAILQ_FOREACH(ni, &ic->ic_scan.nt_node, ni_list)
		if (ni != ic->ic_bss)
			ni->ni_chan = IEEE80211_CHAN_ANYC;
	for (i = 0, ap = sc->sc_aps; i < sc->sc_naps; i++, ap++) {
		if (ap->channel <= 0 || ap->channel >= IEEE80211_CHAN_MAX ||
		    !isset(ic->ic_chan_avail, ap->channel))
			continue;
		ni = ieee80211_find_node(&ic->ic_scan, ap->bssid);
		if (ni == NULL) {
			ni = ieee80211_alloc_node(&ic->ic_scan, ap->bssid);
			if (ni == NULL)
				continue;
			ni->ni_authmode = ic->ic_bss->ni_authmode;
			ni->ni_txpower = ic->ic_bss->ni_txpower;
			ieee80211_ref_node(ni);	/* the table keeps its own */
		}
		IEEE80211_ADDR_COPY(ni->ni_bssid, ap->bssid);
		memset(ni->ni_essid, 0, sizeof(ni->ni_essid));
		ni->ni_esslen = uimin(ap->namelen, IEEE80211_NWID_LEN);
		memcpy(ni->ni_essid, ap->name, ni->ni_esslen);
		ni->ni_chan = &ic->ic_channels[ap->channel];
		ni->ni_intval = ap->interval;
		ni->ni_capinfo = ap->capinfo;
		q = ap->quality;	/* signal - noise */
		ni->ni_rssi = q < 0 ? 0 : (q > 255 ? 255 : q);
		ni->ni_rates = ic->ic_sup_rates[IEEE80211_MODE_11B];
		ni->ni_scangen = ic->ic_scan.nt_scangen;
		ieee80211_free_node(ni);
	}
	ieee80211_notify_scan_done(ic);
}

STATIC void
wi_scan_result(struct wi_softc *sc, int fid, int cnt)
{""")
sub("""STATIC void wi_scan_result(struct wi_softc *, int, int);
""", """STATIC void wi_scan_result(struct wi_softc *, int, int);
STATIC void wi_scan_to_net80211(struct wi_softc *);	/* MRS_WI_SCAN */
""")

# 3. Never leave a waiter hanging.
sub("""		if (sc->sc_scan_timer)
			ifp->if_timer = 1;
	}

	/* TODO: rate control */""", """		if (sc->sc_scan_timer)
			ifp->if_timer = 1;
		else	/* MRS_WI_SCAN: no answer from the firmware */
			ieee80211_notify_scan_done(&sc->sc_ic);
	}

	/* TODO: rate control */""")

open(p, "w").write(s)
print("wi.c: scan patch applied")
