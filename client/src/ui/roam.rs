//! Several access points, one network name: when the signal stays weak, look around and join the
//! strongest one.
//!
//! wpa_supplicant leaves an access point only once it is gone, which took 48 s of frozen picture
//! when the machine was carried to another room. NetBSD's net80211 cannot scan while associated, so
//! looking around costs the picture some seconds: it is done after the signal was weak for a while,
//! at a moment when nothing moves if there is one, and ever less often when it finds nothing better.
//!
//! wpa_supplicant also takes the strongest signal, which is mostly the 2.4 GHz one of a router that
//! has both, where the neighbours are: pings of 65 ms instead of 14, a stream that stutters. So
//! after joining, a good enough 5 GHz access point from the same scan is taken instead.
//!
//! And while a network cable is plugged in, an adapter without a network does not look for one: on the
//! iMac G4 every scan of its AirPort card held the CPU for 100 ms and more, 20 fps instead of 30.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// net80211's signal is dBm + 100. Below this (-70 dBm) the rate drops and frames get lost.
const WEAK: f32 = 30.0;
/// Recovered only somewhat above, so that a signal around the limit does not reset the wait.
const RECOVERED: f32 = 34.0;
/// Nothing received for a `STALLED` time is taken for a dead link below this signal, -55 dBm.
const DOUBTFUL: f32 = 45.0;
const POLL: Duration = Duration::from_secs(15);
#[cfg_attr(not(target_os = "netbsd"), allow(dead_code))]
/// While not on WiFi: a cable pulled or plugged in is noticed soon. Costs a few system calls.
const POLL_QUIET: Duration = Duration::from_secs(2);
/// Two readings in a row.
const WEAK_FOR: Duration = Duration::from_secs(15);
/// A moving picture is not interrupted before the signal was weak for this long.
const WEAK_FOR_MOVING: Duration = Duration::from_secs(60);
/// The Mac sends at least a keepalive every 2 s. Much longer ago, it is not the link but no Mac.
const STALLED: std::ops::Range<Duration> = Duration::from_secs(6)..Duration::from_secs(45);
const PAUSE_MOVED: Duration = Duration::from_secs(60);
const PAUSE_STAYED: Duration = Duration::from_secs(300);
const PAUSE_MAX: Duration = Duration::from_secs(1800);

/// How much weaker 5 GHz may be than 2.4 and still be the better one, if it is above `FAST_MIN`.
const FAST_BONUS: i32 = 25;
const FAST_MIN: i32 = 33;
/// Not worth the interruption below this difference.
const WORTH: i32 = 6;
/// An access point that did not let us in is asked again after this.
#[cfg_attr(not(target_os = "netbsd"), allow(dead_code))]
const REFUSED_FOR: Duration = Duration::from_secs(1800);

static SIGNAL: AtomicU32 = AtomicU32::new(0);

/// The access point's signal in dBm, when on WiFi.
pub fn signal_dbm() -> Option<i32> {
    match SIGNAL.load(Relaxed) {
        0 => None,
        s => Some(s as i32 - 100),
    }
}

/// When someone last chose a network on the WiFi page.
static ASKED: Mutex<Option<Instant>> = Mutex::new(None);

/// A network is being joined by hand: that goes on with a cable plugged in, too.
#[cfg_attr(not(target_os = "netbsd"), allow(dead_code))]
pub fn joining() {
    *ASKED.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
}

#[cfg_attr(not(target_os = "netbsd"), allow(dead_code))]
fn asked() -> bool {
    ASKED.lock().unwrap_or_else(|p| p.into_inner()).is_some_and(|t| t.elapsed() < Duration::from_secs(60))
}

#[cfg_attr(not(target_os = "netbsd"), allow(dead_code))]
fn search_wanted(associated: bool, cable: bool, asked: bool) -> bool {
    associated || asked || !cable
}

/// When to look around.
#[derive(Default)]
struct Roam {
    avg: Option<f32>,
    weak_since: Option<Instant>,
    looked: Option<Instant>,
    pause: Duration,
}

impl Roam {
    /// `signal`: of the access point we are on, if any. `moving`: the picture changes.
    /// `silent`: how long ago the Mac last sent something.
    fn due(&mut self, now: Instant, signal: Option<u8>, moving: bool, silent: Option<Duration>) -> bool {
        let Some(s) = signal else {
            // Not associated: wpa_supplicant is looking already.
            (self.avg, self.weak_since) = (None, None);
            return false;
        };
        let avg = self.avg.map_or(s as f32, |a| (a + s as f32) / 2.0);
        self.avg = Some(avg);
        if avg < WEAK {
            self.weak_since.get_or_insert(now);
        } else if avg >= RECOVERED {
            self.weak_since = None;
        }
        let paused = |p: Duration| self.looked.is_some_and(|t| now.duration_since(t) < p);
        if silent.is_some_and(|s| STALLED.contains(&s)) && avg < DOUBTFUL {
            return !paused(PAUSE_MOVED);
        }
        let wait = if moving { WEAK_FOR_MOVING } else { WEAK_FOR };
        self.weak_since.is_some_and(|t| now.duration_since(t) >= wait) && !paused(self.pause)
    }

    fn looked(&mut self, now: Instant, moved: bool) {
        self.pause = if moved { PAUSE_MOVED } else { (self.pause * 2).clamp(PAUSE_STAYED, PAUSE_MAX) };
        self.looked = Some(now);
        (self.avg, self.weak_since) = (None, None);
    }
}

/// From `wpa_cli scan_results`: a clearly better access point of the network `on` belongs to.
#[cfg_attr(not(target_os = "netbsd"), allow(dead_code))]
fn better(scan: &str, on: &str, refused: &[String]) -> Option<String> {
    // bssid, frequency, signal, flags, ssid
    let all: Vec<(&str, i32, &str)> = scan
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let [bssid, freq, signal, _, ssid] = f[..] else { return None };
            let (freq, signal): (u32, i32) = (freq.trim().parse().ok()?, signal.trim().parse().ok()?);
            let bonus = if freq > 4900 && signal >= FAST_MIN { FAST_BONUS } else { 0 };
            Some((bssid, signal + bonus, ssid))
        })
        .collect();
    let &(_, now, ssid) = all.iter().find(|a| a.0 == on)?;
    let best = all.iter().filter(|a| a.2 == ssid && !refused.iter().any(|r| r == a.0)).max_by_key(|a| a.1)?;
    (best.1 >= now + WORTH).then(|| best.0.to_string())
}

#[cfg(not(target_os = "netbsd"))]
pub fn start() {}

#[cfg(target_os = "netbsd")]
pub fn start() {
    std::thread::spawn(|| {
        use super::wifi::Backend;
        let mut wifi = super::wifi::WpaCli::detect();
        let mut roam = Roam::default();
        let mut frames = 0;
        // What wpa_supplicant was last told; an earlier client may have left it either way.
        let mut searching = None;
        let mut wait = Duration::ZERO;
        // The access point last checked against the others, and those that did not let us in.
        let (mut checked, mut refused) = (None, Vec::new());
        let mut refused_at = Instant::now();
        loop {
            std::thread::sleep(wait);
            wait = POLL;
            // Without an adapter this is a program started every time, which a stream should not feel.
            if wifi.current().is_none() && crate::source::remote::link_up() {
                continue;
            }
            let Some(iface) = wifi.iface() else { continue };
            let on = link::current(&iface);
            SIGNAL.store(on.map_or(0, |(_, s)| s as u32), Relaxed);
            let bssid = on.map(|o| o.0);
            let search = search_wanted(on.is_some(), link::cable(), asked());
            // Without wpa_supplicant there is nobody to tell.
            if searching != Some(search) && wifi.running() {
                match wifi.search(search) {
                    Ok(()) if !search => log::info!("[MRS 34] WiFi: a cable is plugged in, not looking for a network"),
                    Ok(()) if searching.is_some() => log::info!("[MRS 34] WiFi: looking for a network again"),
                    Ok(()) => {}
                    Err(e) => log::warn!("[MRS 34] WiFi: cannot switch the search {}: {e}", if search { "on" } else { "off" }),
                }
                searching = Some(search);
            }
            if on.is_none() {
                wait = POLL_QUIET;
            }
            if !refused.is_empty() && refused_at.elapsed() > REFUSED_FOR {
                refused.clear();
                checked = None;
            }
            if bssid.is_some() && bssid != checked {
                checked = bssid;
                let name = bssid.unwrap().map(|b| format!("{b:02x}")).join(":");
                if let Some(to) = wifi.last_scan().ok().and_then(|s| better(&s, &name, &refused)) {
                    let t = Instant::now();
                    match wifi.join(&to) {
                        Ok(()) => log::info!("[MRS 34] WiFi: {name} -> {to}, the faster one, in {:.1} s", t.elapsed().as_secs_f64()),
                        // Still connecting to this one: not a refusal, ask again at the next look.
                        Err(e) if e == super::wifi::NOT_YET => {
                            checked = None;
                            continue;
                        }
                        Err(e) => {
                            log::warn!("[MRS 34] WiFi: {to} would be faster, but {e}");
                            refused.push(to);
                            refused_at = Instant::now();
                        }
                    }
                    checked = link::current(&iface).map(|o| o.0);
                    continue;
                }
            }
            let now = Instant::now();
            let f = crate::timing::rendered_fps();
            // More than the two a second of a blinking cursor.
            let moving = f.wrapping_sub(frames) > 3 * POLL.as_secs();
            frames = f;
            if !roam.due(now, on.map(|o| o.1), moving, crate::source::remote::silent_for()) {
                continue;
            }
            let Some((was, s)) = on else { continue };
            log::info!("[MRS 34] WiFi signal {} dBm: looking for a stronger access point", s as i32 - 100);
            if let Err(e) = wifi.scan(true) {
                log::warn!("[MRS 34] WiFi scan: {e}");
            }
            let mut joined = None;
            for _ in 0..30 {
                joined = link::current(&iface);
                if joined.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            let moved = joined.is_some_and(|(b, _)| b != was);
            log::info!(
                "[MRS 34] WiFi: {} after {:.1} s, {} dBm",
                if moved { "moved to another access point" } else { "same access point" },
                now.elapsed().as_secs_f64(),
                joined.map_or("no signal".to_string(), |(_, s)| (s as i32 - 100).to_string())
            );
            roam.looked(Instant::now(), moved);
            checked = None; // a fresh scan: compare again
        }
    });
}

/// The kernel's own view of the link. Two ioctls: nothing is started, nothing is sent.
#[cfg(target_os = "netbsd")]
mod link {
    use std::os::fd::AsRawFd;
    use std::ffi::CStr;
    use std::os::raw::{c_char, c_ulong, c_void};

    #[repr(C)]
    struct Req {
        name: [u8; 16],
        kind: u16,
        val: i16,
        len: u16,
        data: *mut c_void,
    }
    #[repr(C)]
    struct Bssid {
        name: [u8; 16],
        bssid: [u8; 6],
    }
    const SCAN_RESULTS: u16 = 24;
    const fn iowr<T>(nr: u32) -> c_ulong {
        (0xc000_0000u32 | (std::mem::size_of::<T>() as u32) << 16 | (b'i' as u32) << 8 | nr) as c_ulong
    }

    extern "C" {
        fn ioctl(fd: i32, req: c_ulong, ...) -> i32;
        fn getifaddrs(list: *mut *mut IfAddrs) -> i32;
        fn freeifaddrs(list: *mut IfAddrs);
    }

    #[repr(C)]
    struct IfAddrs {
        next: *mut IfAddrs,
        name: *const c_char,
        flags: u32,
        addr: *const [u8; 2], // sockaddr: length, family
        mask: *const c_void,
        dst: *const c_void,
        data: *const IfData,
        addrflags: u32,
    }
    /// The beginning of `struct if_data`.
    #[repr(C)]
    struct IfData {
        kind: u8,
        lens: [u8; 2],
        link_state: i32,
    }

    /// An Ethernet interface has a link. WiFi ones have a type of their own.
    pub fn cable() -> bool {
        const AF_LINK: u8 = 18;
        const IFT_ETHER: u8 = 6;
        const LINK_STATE_UP: i32 = 2;
        let mut list = std::ptr::null_mut();
        // SAFETY: the list is only read, and freed after its last use. `data` of an AF_LINK entry is
        // a `struct if_data`.
        unsafe {
            if getifaddrs(&mut list) != 0 {
                return false;
            }
            let (mut i, mut found) = (list, false);
            while let Some(a) = i.as_ref() {
                if a.addr.as_ref().is_some_and(|s| s[1] == AF_LINK) {
                    if let (Some(d), false) = (a.data.as_ref(), a.name.is_null()) {
                        let wifi = crate::ui::wifi::is_wifi(&CStr::from_ptr(a.name).to_string_lossy());
                        found |= d.kind == IFT_ETHER && d.link_state == LINK_STATE_UP && !wifi;
                    }
                }
                i = a.next;
            }
            freeifaddrs(list);
            found
        }
    }

    /// The access point we are associated with, and its latest signal.
    pub fn current(iface: &str) -> Option<([u8; 6], u8)> {
        let mut name = [0u8; 16];
        name.get_mut(..iface.len()).filter(|n| n.len() < 16)?.copy_from_slice(iface.as_bytes());
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").ok()?;
        let mut b = Bssid { name, bssid: [0; 6] };
        // SAFETY: the struct this request reads and fills.
        if unsafe { ioctl(sock.as_raw_fd(), iowr::<Bssid>(241), &mut b as *mut Bssid) } != 0 || b.bssid == [0; 6] {
            return None;
        }
        let mut list = vec![0u8; 24 * 1024];
        let mut r = Req { name, kind: SCAN_RESULTS, val: 0, len: list.len() as u16, data: list.as_mut_ptr().cast() };
        // SAFETY: as above; `data` is `len` writable bytes.
        if unsafe { ioctl(sock.as_raw_fd(), iowr::<Req>(245), &mut r as *mut Req) } != 0 {
            return None;
        }
        super::find(&list[..(r.len as usize).min(list.len())], b.bssid).map(|s| (b.bssid, s))
    }
}

/// The signal of `bssid` in a list of `struct ieee80211req_scan_result` (length first, in host
/// order; signal at 7, address at 11).
#[cfg_attr(not(target_os = "netbsd"), allow(dead_code))]
fn find(mut list: &[u8], bssid: [u8; 6]) -> Option<u8> {
    while list.len() >= 40 {
        let len = u16::from_ne_bytes([list[0], list[1]]) as usize;
        if list[11..17] == bssid {
            return Some(list[7].max(1));
        }
        list = list.get(len.max(40)..)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Polls `r` for `secs`; the second at which it was due.
    fn run(r: &mut Roam, t: &mut Instant, secs: u64, signal: u8, moving: bool, silent: u64) -> Option<u64> {
        (1..=secs / POLL.as_secs()).find_map(|n| {
            *t += POLL;
            r.due(*t, Some(signal), moving, Some(Duration::from_secs(silent))).then_some(n * POLL.as_secs())
        })
    }

    #[test]
    fn a_cable_stops_the_search_but_not_a_connection() {
        assert!(!search_wanted(false, true, false), "cable in, no network: quiet");
        assert!(search_wanted(false, false, false), "cable out: look for a network");
        assert!(search_wanted(true, true, false), "a working connection is left alone");
        assert!(search_wanted(false, true, true), "someone is joining a network on the WiFi page");
    }

    #[test]
    fn a_weak_signal_is_acted_on_sooner_when_the_picture_is_still() {
        let mut t = Instant::now();
        assert_eq!(run(&mut Roam::default(), &mut t, 600, 50, false, 0), None, "a good signal is left alone");
        assert_eq!(run(&mut Roam::default(), &mut t, 600, 20, false, 0), Some(30));
        assert_eq!(run(&mut Roam::default(), &mut t, 600, 20, true, 0), Some(75));
        let mut r = Roam::default();
        assert_eq!(run(&mut r, &mut t, 60, 50, false, 0), None);
        assert_eq!(run(&mut r, &mut t, 15, 5, false, 0), None, "one bad reading is nothing");
        assert_eq!(run(&mut r, &mut t, 60, 50, false, 0), None);
    }

    #[test]
    fn it_backs_off_when_there_is_nothing_better() {
        let (mut r, mut t) = (Roam::default(), Instant::now());
        let mut waits = vec![];
        for _ in 0..5 {
            waits.push(run(&mut r, &mut t, 4000, 20, false, 0).unwrap());
            r.looked(t, false);
        }
        assert_eq!(waits, [30, 300, 600, 1200, 1800]);
        r.looked(t, true);
        assert_eq!(run(&mut r, &mut t, 4000, 20, false, 0), Some(60));
    }

    #[test]
    fn a_dead_link_does_not_wait_and_a_lost_one_is_left_to_the_supplicant() {
        let (mut r, mut t) = (Roam::default(), Instant::now());
        assert_eq!(run(&mut r, &mut t, 60, 40, false, 6), Some(15));
        r.looked(t, false);
        assert_eq!(run(&mut r, &mut t, 600, 40, false, 6), Some(60));
        assert_eq!(run(&mut Roam::default(), &mut t, 600, 60, false, 30), None, "a strong link: the Mac is silent");
        assert!(!r.due(t, None, false, Some(Duration::from_secs(10))));
        assert_eq!(run(&mut Roam::default(), &mut t, 600, 40, false, 60), None, "no Mac");
    }

    #[test]
    fn a_decent_5_ghz_access_point_is_better_than_a_stronger_slow_one() {
        let scan = "bssid / frequency / signal level / flags / ssid\n\
            a0\t2437\t52\t[ESS]\thome\na1\t5240\t40\t[ESS]\thome\nb0\t2412\t49\t[ESS]\thome\n\
            b1\t5200\t23\t[ESS]\thome\nc1\t5180\t70\t[ESS]\tother\n";
        assert_eq!(better(scan, "b0", &[]).as_deref(), Some("a1"));
        assert_eq!(better(scan, "a1", &[]), None, "stays there");
        assert_eq!(better(scan, "b0", &["a1".into()]), None, "refused, and the rest is no better");
        assert_eq!(better(scan, "b1", &[]).as_deref(), Some("a1"));
        assert_eq!(better(scan, "zz", &[]), None);
        assert_eq!(better("", "b0", &[]), None);
    }

    #[test]
    fn the_signal_is_found_behind_entries_of_any_length() {
        let entry = |last: u8, signal: u8, len: usize| {
            let mut e = vec![0u8; len];
            e[..2].copy_from_slice(&(len as u16).to_ne_bytes());
            e[7] = signal;
            e[16] = last;
            e
        };
        let list = [entry(1, 14, 48), entry(2, 54, 72), entry(3, 9, 40)].concat();
        assert_eq!(find(&list, [0, 0, 0, 0, 0, 2]), Some(54));
        assert_eq!(find(&list, [0, 0, 0, 0, 0, 3]), Some(9));
        assert_eq!(find(&list, [9; 6]), None);
        assert_eq!(find(&[0; 60], [9; 6]), None);
    }
}
