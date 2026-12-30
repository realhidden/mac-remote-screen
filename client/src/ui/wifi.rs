//! WiFi control for the standby screen.
//!
//! Everything slow (`wpa_cli`, scans) happens on a worker thread; the UI only
//! reads a snapshot and posts commands, so a wedged driver never freezes the
//! screen. The real backend drives `wpa_supplicant` through `wpa_cli`; a mock
//! backend stands in on hosts and when `MRS_WIFI_MOCK=1`.

use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    pub ssid: String,
    /// dBm, as wpa_supplicant reports it.
    pub signal: i32,
    pub secured: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LinkState {
    #[default]
    Disconnected,
    Connecting(String),
    Connected { ssid: String, ip: Option<String> },
}

#[derive(Debug, Clone, Default)]
pub struct WifiSnapshot {
    /// `None`: no wireless adapter on this machine.
    pub iface: Option<String>,
    pub networks: Vec<Network>,
    pub state: LinkState,
    pub scanning: bool,
    /// Last problem, shown under the list.
    pub error: Option<String>,
    /// The network last chosen here did not let us in. Stays until the next try, unlike `error`.
    pub refused: Option<String>,
}

impl WifiSnapshot {
    /// Apple's first AirPort card (802.11b, wi) and its Cisco relative: WEP is all they know. They list a
    /// WPA network as "WEP", and wpa_supplicant claims WPA for them, so a join would only wait forever.
    pub fn no_wpa(&self) -> bool {
        self.iface.as_deref().is_some_and(|i| {
            ["wi", "an"].iter().any(|p| i.strip_prefix(p).is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit())))
        })
    }
}

fn lock(s: &Mutex<WifiSnapshot>) -> std::sync::MutexGuard<'_, WifiSnapshot> {
    s.lock().unwrap_or_else(|p| p.into_inner())
}

pub trait Backend: Send {
    /// The wireless interface, looked up again each time while there is none: the Broadcom
    /// radio only appears after rc has brought it up, well after mrsd started.
    fn iface(&mut self) -> Option<String>;
    /// `force`: scan even while connected (F7). The periodic rescan does not, since a scan
    /// drops the association on NetBSD.
    fn scan(&mut self, force: bool) -> Result<Vec<Network>, String>;
    fn status(&mut self) -> LinkState;
    fn connect(&mut self, ssid: &str, psk: Option<&str>) -> Result<(), String>;
}

enum Cmd {
    Scan { force: bool },
    Connect { ssid: String, psk: Option<String> },
}

pub struct Wifi {
    shared: Arc<Mutex<WifiSnapshot>>,
    tx: Sender<Cmd>,
}

const STATUS_EVERY: Duration = Duration::from_secs(2);
/// wpa_supplicant itself tries forever, with a wrong password too.
const JOIN_FOR: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 45 });

impl Wifi {
    pub fn start(mut backend: Box<dyn Backend>) -> Wifi {
        let first = backend.iface();
        let shared = Arc::new(Mutex::new(WifiSnapshot { iface: first, ..Default::default() }));
        let (tx, rx) = channel::<Cmd>();
        let s = Arc::clone(&shared);
        std::thread::spawn(move || {
            let mut next_status = Instant::now();
            let mut joining: Option<(Instant, String, bool)> = None;
            loop {
                let wait = next_status.saturating_duration_since(Instant::now());
                match rx.recv_timeout(wait) {
                    Ok(Cmd::Scan { force }) => {
                        lock(&s).scanning = true;
                        let r = backend.scan(force);
                        let mut g = lock(&s);
                        g.scanning = false;
                        match r {
                            Ok(mut n) => {
                                n.sort_by(|a, b| b.signal.cmp(&a.signal));
                                g.networks = n;
                                g.error = None;
                            }
                            Err(e) => g.error = Some(e),
                        }
                    }
                    Ok(Cmd::Connect { ssid, psk }) => {
                        {
                            let mut g = lock(&s);
                            g.state = LinkState::Connecting(ssid.clone());
                            g.refused = None;
                        }
                        joining = Some((Instant::now(), ssid.clone(), psk.is_some()));
                        let r = backend.connect(&ssid, psk.as_deref());
                        let mut g = lock(&s);
                        match r {
                            Ok(()) => g.error = None,
                            Err(e) => {
                                g.error = Some(e);
                                g.state = LinkState::Disconnected;
                                joining = None;
                            }
                        }
                        next_status = Instant::now() + Duration::from_millis(500);
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        crate::source::remote::wait_while_streaming();
                        let iface = backend.iface();
                        let appeared = iface.is_some() && lock(&s).iface.is_none();
                        lock(&s).iface = iface;
                        if appeared {
                            // A scan right away: the user is looking at an empty list.
                            lock(&s).scanning = true;
                            let r = backend.scan(false);
                            let mut g = lock(&s);
                            g.scanning = false;
                            match r {
                                Ok(mut n) => {
                                    n.sort_by(|a, b| b.signal.cmp(&a.signal));
                                    g.networks = n;
                                }
                                Err(e) => g.error = Some(e),
                            }
                        }
                        let st = backend.status();
                        let mut g = lock(&s);
                        if let LinkState::Connected { ssid, .. } = &st {
                            g.refused = None;
                            // Right after the choice it can still be the network before.
                            if joining.as_ref().is_some_and(|j| j.1 == *ssid) {
                                joining = None;
                            }
                        } else if joining.as_ref().is_some_and(|j| j.0.elapsed() > JOIN_FOR) {
                            let (_, ssid, psk) = joining.take().unwrap();
                            let ssid: String = ssid.chars().take(16).collect();
                            g.refused = Some(format!("Cannot join {ssid}. {}", if psk { "Wrong password?" } else { "Too far?" }));
                            g.state = LinkState::Disconnected;
                        }
                        if g.refused.is_some() {
                            // It goes on trying, which is no news.
                            next_status = Instant::now() + STATUS_EVERY;
                            continue;
                        }
                        // Do not let a stale poll overwrite "connecting" before
                        // the supplicant has moved on from the old state.
                        let keep = matches!(g.state, LinkState::Connecting(_))
                            && matches!(st, LinkState::Disconnected);
                        if !keep {
                            g.state = st;
                        }
                        next_status = Instant::now() + STATUS_EVERY;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        Wifi { shared, tx }
    }

    pub fn snapshot(&self) -> WifiSnapshot {
        self.shared.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The periodic rescan: while connected it only refreshes the list from the last scan.
    pub fn scan(&self) {
        let _ = self.tx.send(Cmd::Scan { force: false });
    }

    /// F7: a real scan, connected or not.
    pub fn rescan(&self) {
        let _ = self.tx.send(Cmd::Scan { force: true });
    }

    pub fn connect(&self, ssid: &str, psk: Option<&str>) {
        let _ = self.tx.send(Cmd::Connect { ssid: ssid.to_string(), psk: psk.map(str::to_string) });
    }
}

pub fn default_backend() -> Box<dyn Backend> {
    let mock = std::env::var("MRS_WIFI_MOCK").map(|v| v == "1").unwrap_or(false);
    #[cfg(target_os = "netbsd")]
    if !mock {
        return Box::new(WpaCli::detect());
    }
    let _ = mock;
    Box::new(Mock::new())
}

// ---------------------------------------------------------------------------
// Parsers (pure).
// ---------------------------------------------------------------------------

/// `wpa_cli scan_results`: a header, then `bssid\tfreq\tsignal\tflags\tssid`.
/// Hidden networks (empty SSID) are dropped; the strongest BSS per SSID wins.
pub fn parse_scan_results(out: &str) -> Vec<Network> {
    let mut best: Vec<Network> = Vec::new();
    for line in out.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 5 || f[0].starts_with("bssid") {
            continue;
        }
        let Ok(signal) = f[2].trim().parse::<i32>() else { continue };
        let ssid = unescape_ssid(f[4]);
        if ssid.is_empty() {
            continue;
        }
        let secured = f[3].contains("WPA") || f[3].contains("WEP") || f[3].contains("RSN");
        match best.iter_mut().find(|n| n.ssid == ssid) {
            Some(n) if n.signal >= signal => {}
            Some(n) => {
                n.signal = signal;
                n.secured = secured;
            }
            None => best.push(Network { ssid, signal, secured }),
        }
    }
    best
}

/// wpa_supplicant prints SSIDs with `\xNN` escapes for non-printable bytes.
fn unescape_ssid(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() + 0 && b[i + 1] == b'x' {
            if let Ok(v) = u8::from_str_radix(&s[i + 2..i + 4], 16) {
                out.push(v);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `wpa_cli status` -> link state.
pub fn parse_status(out: &str) -> LinkState {
    let get = |k: &str| {
        out.lines().find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('=')).map(str::to_string))
    };
    match get("wpa_state").as_deref() {
        Some("COMPLETED") => LinkState::Connected {
            ssid: get("ssid").map(|s| unescape_ssid(&s)).unwrap_or_default(),
            ip: get("ip_address"),
        },
        Some("ASSOCIATING") | Some("ASSOCIATED") | Some("AUTHENTICATING") | Some("4WAY_HANDSHAKE")
        | Some("GROUP_HANDSHAKE") => LinkState::Connecting(get("ssid").unwrap_or_default()),
        _ => LinkState::Disconnected,
    }
}

/// Characters we can hand to `wpa_cli set_network` without quoting trouble.
pub fn psk_ok(psk: &str) -> Result<(), String> {
    if psk.len() < 8 || psk.len() > 63 {
        return Err("password must be 8-63 characters".into());
    }
    if psk.chars().any(|c| c == '"' || c == '\\' || c.is_control() || !c.is_ascii()) {
        return Err("password has a character this screen cannot send".into());
    }
    Ok(())
}

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

#[cfg(any(target_os = "netbsd", test))]
/// NetBSD 11's wpa_cli starts its reply with a timestamp ("16:55:54.244: 2" for add_network),
/// which made every join fail its id check and leave an empty `any [DISABLED]` network behind.
fn strip_timestamps(out: &str) -> String {
    out.lines()
        .map(|l| {
            let b = l.as_bytes();
            let ts = b.len() >= 14
                && b[..12].iter().enumerate().all(|(i, c)| match i {
                    2 | 5 => *c == b':',
                    8 => *c == b'.',
                    _ => c.is_ascii_digit(),
                })
                && &b[12..14] == b": ";
            if ts { &l[14..] } else { l }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------
// Real backend: wpa_supplicant via wpa_cli.
// ---------------------------------------------------------------------------

/// An interface's name is one of a WiFi driver.
#[cfg_attr(not(target_os = "netbsd"), allow(dead_code))]
pub fn is_wifi(name: &str) -> bool {
    const PREFIXES: [&str; 15] =
        ["bwn", "bwi", "bwfm", "iwn", "iwm", "athn", "ath", "urtwn", "rtwn", "run", "rum", "ral", "wi", "an", "wlan"];
    PREFIXES.iter().any(|p| {
        name.strip_prefix(p).is_some_and(|r| r.chars().all(|c| c == '_' || c.is_ascii_alphanumeric()))
    })
}

/// What `WpaCli::join` says while there is no connection yet.
#[cfg(target_os = "netbsd")]
pub const NOT_YET: &str = "not on a network";

#[cfg(target_os = "netbsd")]
pub struct WpaCli {
    iface: Option<String>,
}

#[cfg(target_os = "netbsd")]
impl WpaCli {
    const CONF: &'static str = "/etc/wpa_supplicant.conf";

    pub fn detect() -> Self {
        if let Ok(v) = std::env::var("MRS_WIFI_IF") {
            return WpaCli { iface: Some(v) };
        }
        WpaCli { iface: Self::find_iface() }
    }

    /// The adapter found so far, without looking.
    pub fn current(&self) -> Option<&str> {
        self.iface.as_deref()
    }

    fn find_iface() -> Option<String> {
        let out = sh("ifconfig", &["-l"]).unwrap_or_default();
        out.split_whitespace().find(|n| is_wifi(n)).map(str::to_string)
    }

    fn cli(&self, args: &[&str]) -> Result<String, String> {
        let i = self.iface.as_deref().ok_or("no WiFi adapter")?;
        let mut a = vec!["-p", "/var/run/wpa_supplicant", "-i", i];
        a.extend_from_slice(args);
        sh("wpa_cli", &a).map(|o| strip_timestamps(&o))
    }

    /// Start wpa_supplicant (and a config to keep networks in) if it is not up.
    fn ensure_supplicant(&self) -> Result<(), String> {
        if self.cli(&["status"]).map(|s| s.contains("wpa_state")).unwrap_or(false) {
            return Ok(());
        }
        let i = self.iface.as_deref().ok_or("no WiFi adapter")?;
        if !std::path::Path::new(Self::CONF).exists() {
            let _ = std::fs::write(Self::CONF, "ctrl_interface=/var/run/wpa_supplicant\nupdate_config=1\n");
        }
        sh("wpa_supplicant", &["-B", "-D", "bsd", "-i", i, "-c", Self::CONF])?;
        std::thread::sleep(Duration::from_millis(700));
        Ok(())
    }
}

#[cfg(target_os = "netbsd")]
fn sh(cmd: &str, args: &[&str]) -> Result<String, String> {
    use std::process::{Command, Stdio};
    let mut child = Command::new(cmd)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{cmd}: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{cmd}: timed out"));
            }
            Err(e) => return Err(format!("{cmd}: {e}")),
        }
    }
    let o = child.wait_with_output().map_err(|e| format!("{cmd}: {e}"))?;
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    // wpa_cli reports "cannot reach wpa_supplicant" on stderr with nothing on stdout;
    // say that instead of handing back an empty answer.
    if out.trim().is_empty() && !o.status.success() {
        let err = String::from_utf8_lossy(&o.stderr);
        return Err(format!("{cmd}: {}", err.trim().lines().last().unwrap_or("failed")));
    }
    Ok(out)
}

#[cfg(target_os = "netbsd")]
impl WpaCli {
    /// What the last scan found, as `wpa_cli scan_results` prints it. Does not scan.
    pub fn last_scan(&self) -> Result<String, String> {
        self.cli(&["scan_results"])
    }

    /// wpa_supplicant looks after the adapter.
    pub fn running(&self) -> bool {
        self.iface.as_ref().is_some_and(|i| std::path::Path::new("/var/run/wpa_supplicant").join(i).exists())
    }

    /// Look for known networks, or stop looking. Of no effect on a connected adapter when `on`.
    pub fn search(&self, on: bool) -> Result<(), String> {
        self.cli(&[if on { "reconnect" } else { "disconnect" }]).map(|_| ())
    }

    /// Join this access point of the network we are on. The choice is free again afterwards:
    /// changing `bssid` alone does not make wpa_supplicant reconnect.
    /// `NOT_YET`: there is no connection to move, try again later.
    pub fn join(&self, bssid: &str) -> Result<(), String> {
        let status = self.cli(&["status"])?;
        let id = status.lines().find_map(|l| l.strip_prefix("id=")).ok_or(NOT_YET)?;
        self.cli(&["set_network", id, "bssid", bssid])?;
        let mut r = self.cli(&["reassociate"]).map(|_| ());
        if r.is_ok() {
            r = Err("it did not answer".into());
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(400));
                let s = self.cli(&["status"]).unwrap_or_default();
                if s.contains(bssid) && s.contains("wpa_state=COMPLETED") {
                    r = Ok(());
                    break;
                }
            }
        }
        self.cli(&["set_network", id, "bssid", "any"])?;
        if r.is_err() {
            self.cli(&["reassociate"])?;
        }
        r
    }
}

#[cfg(target_os = "netbsd")]
impl Backend for WpaCli {
    fn iface(&mut self) -> Option<String> {
        if self.iface.is_none() {
            self.iface = Self::find_iface();
        }
        self.iface.clone()
    }

    fn scan(&mut self, force: bool) -> Result<Vec<Network>, String> {
        self.ensure_supplicant()?;
        // NetBSD's net80211 starts a requested scan by forcing the state to INIT, which drops
        // the association. So the periodic rescan, while connected, only shows what the last
        // scan found; F7 scans anyway and then asks wpa_supplicant to rejoin straight away
        // (bwn also reports the drop now, but a blip is better than relying on that alone).
        let connected = self.cli(&["status"]).map(|s| s.lines().any(|l| l == "wpa_state=COMPLETED")).unwrap_or(false);
        if !connected || force {
            self.cli(&["scan"])?;
            // Scans take a couple of seconds; results accumulate.
            std::thread::sleep(Duration::from_millis(2500));
            if connected {
                let _ = self.cli(&["reassociate"]);
            }
        }
        Ok(parse_scan_results(&self.cli(&["scan_results"])?))
    }

    fn status(&mut self) -> LinkState {
        let mut st = match self.cli(&["status"]) {
            Ok(s) => parse_status(&s),
            Err(_) => return LinkState::Disconnected,
        };
        if let LinkState::Connected { ip, .. } = &mut st {
            if ip.is_none() {
                // wpa_supplicant does not know the DHCP lease; ask the interface.
                let out = sh("ifconfig", &[self.iface.as_deref().unwrap_or("")]).unwrap_or_default();
                *ip = super::sysinfo::parse_ifconfig(&format!("{}:\n{out}", self.iface.as_deref().unwrap_or("")))
                    .into_iter()
                    .find_map(|i| i.ipv4);
            }
        }
        st
    }

    fn connect(&mut self, ssid: &str, psk: Option<&str>) -> Result<(), String> {
        if let Some(p) = psk {
            psk_ok(p)?;
        }
        super::roam::joining();
        self.ensure_supplicant()?;
        // Forget an earlier entry for the same SSID so a changed password wins.
        if let Ok(list) = self.cli(&["list_networks"]) {
            for l in list.lines().skip(1) {
                let f: Vec<&str> = l.split('\t').collect();
                if f.len() >= 2 && f[1] == ssid {
                    let _ = self.cli(&["remove_network", f[0]]);
                }
            }
        }
        let id = self.cli(&["add_network"])?.trim().to_string();
        if id.parse::<u32>().is_err() {
            return Err(format!("wpa_supplicant refused add_network: {}", id.trim()));
        }
        // Hex SSID: any byte sequence, no quoting.
        self.cli(&["set_network", &id, "ssid", &hex(ssid)])?;
        match psk {
            Some(p) => self.cli(&["set_network", &id, "psk", &format!("\"{p}\"")])?,
            None => self.cli(&["set_network", &id, "key_mgmt", "NONE"])?,
        };
        self.cli(&["select_network", &id])?;
        self.cli(&["enable_network", &id])?;
        let _ = self.cli(&["save_config"]);
        // DHCP on the wireless interface; harmless if already running.
        if let Some(i) = self.iface.as_deref() {
            let _ = sh("dhcpcd", &["-n", i]);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Mock backend.
// ---------------------------------------------------------------------------

pub struct Mock {
    pub iface: &'static str,
    /// This network never lets us in.
    pub shut: &'static str,
    state: LinkState,
    connect_at: Option<(Instant, String)>,
}

impl Mock {
    pub fn new() -> Self {
        Mock { iface: "wlan0", shut: "", state: LinkState::Disconnected, connect_at: None }
    }
}

impl Backend for Mock {
    fn iface(&mut self) -> Option<String> {
        Some(self.iface.into())
    }

    fn scan(&mut self, _force: bool) -> Result<Vec<Network>, String> {
        std::thread::sleep(Duration::from_millis(400));
        let n = |s: &str, sig, sec| Network { ssid: s.into(), signal: sig, secured: sec };
        Ok(vec![
            n("HomeNet", -48, true),
            n("Library Upstairs", -71, true),
            n("Workshop", -77, true),
            n("CoffeeShop Guest", -64, false),
            n("React", -82, true),
        ])
    }

    fn status(&mut self) -> LinkState {
        if let Some((at, ssid)) = self.connect_at.clone() {
            if Instant::now() >= at {
                self.connect_at = None;
                self.state = LinkState::Connected { ssid, ip: Some("192.168.1.42".into()) };
            }
        }
        self.state.clone()
    }

    fn connect(&mut self, ssid: &str, psk: Option<&str>) -> Result<(), String> {
        if let Some(p) = psk {
            psk_ok(p)?;
        }
        self.state = LinkState::Connecting(ssid.into());
        self.connect_at = (ssid != self.shut).then(|| (Instant::now() + Duration::from_secs(2), ssid.into()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_results_keep_the_strongest_bss_and_drop_hidden() {
        let out = "bssid / frequency / signal level / flags / ssid\n\
            aa:bb:cc:dd:ee:01\t5500\t-60\t[WPA2-PSK-CCMP][ESS]\tHomeNet\n\
            aa:bb:cc:dd:ee:02\t2437\t-45\t[WPA2-PSK-CCMP][ESS]\tHomeNet\n\
            aa:bb:cc:dd:ee:03\t2412\t-70\t[ESS]\tCafe Guest\n\
            aa:bb:cc:dd:ee:04\t2412\t-50\t[WPA2-PSK-CCMP][ESS]\t\n";
        let n = parse_scan_results(out);
        assert_eq!(n.len(), 2);
        assert_eq!(n[0], Network { ssid: "HomeNet".into(), signal: -45, secured: true });
        assert_eq!(n[1], Network { ssid: "Cafe Guest".into(), signal: -70, secured: false });
    }

    #[test]
    fn ssid_escapes_decode() {
        assert_eq!(unescape_ssid("caf\\xc3\\xa9"), "café");
        assert_eq!(unescape_ssid("plain"), "plain");
    }

    #[test]
    fn status_maps_states() {
        assert_eq!(
            parse_status("bssid=aa\nssid=HomeNet\nwpa_state=COMPLETED\nip_address=10.1.2.3\n"),
            LinkState::Connected { ssid: "HomeNet".into(), ip: Some("10.1.2.3".into()) }
        );
        assert_eq!(parse_status("wpa_state=SCANNING\n"), LinkState::Disconnected);
        assert_eq!(parse_status("wpa_state=ASSOCIATING\nssid=x\n"), LinkState::Connecting("x".into()));
        assert_eq!(parse_status(""), LinkState::Disconnected);
    }

    #[test]
    fn psk_rules() {
        assert!(psk_ok("hunter22").is_ok());
        assert!(psk_ok("short").is_err());
        assert!(psk_ok("has\"quote12").is_err());
        assert!(psk_ok(&"x".repeat(64)).is_err());
    }

    #[test]
    fn wpa_cli_timestamps_are_stripped() {
        assert_eq!(strip_timestamps("16:56:12.592: 2"), "2");
        assert_eq!(
            strip_timestamps("16:55:13.948: wpa_state=INACTIVE\naddress=aa:bb:cc:dd:ee:05"),
            "wpa_state=INACTIVE\naddress=aa:bb:cc:dd:ee:05"
        );
        // a BSS line starts with a MAC address, not a timestamp
        assert_eq!(strip_timestamps("aa:bb:cc:dd:ee:03\t2472\t9\t[WEP][ESS]\tHomeNet"), "aa:bb:cc:dd:ee:03\t2472\t9\t[WEP][ESS]\tHomeNet");
        assert_eq!(strip_timestamps("3"), "3");
    }

    #[test]
    fn hex_ssid() {
        assert_eq!(hex("ab "), "616220");
    }

    #[test]
    fn mock_worker_scans_and_connects() {
        let w = Wifi::start(Box::new(Mock::new()));
        w.scan();
        let t = Instant::now();
        while w.snapshot().networks.is_empty() && t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let snap = w.snapshot();
        assert_eq!(snap.networks[0].ssid, "HomeNet"); // strongest first
        w.connect("HomeNet", Some("correcthorse"));
        let t = Instant::now();
        while !matches!(w.snapshot().state, LinkState::Connected { .. }) && t.elapsed() < Duration::from_secs(8) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(matches!(w.snapshot().state, LinkState::Connected { .. }));
    }
}
