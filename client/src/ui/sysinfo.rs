//! Machine facts for the standby info box. Collected on a background thread so
//! the render loop never forks; the screen only ever clones a snapshot.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::display::metrics::{parse_envstat, EnvReading};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Iface {
    pub name: String,
    pub ipv4: Option<String>,
    pub ssid: Option<String>,
    pub up: bool,
    /// `status:` from ifconfig ("active", "no carrier", "no network"); None if not reported.
    pub status: Option<String>,
}

impl Iface {
    /// Has a link. A WiFi interface keeps its DHCP address for a while after it drops off
    /// the network; that address is unreachable, so it must not be offered.
    pub fn linked(&self) -> bool {
        match self.status.as_deref() {
            None => self.up,
            Some(s) => self.up && (s == "active" || s == "associated"),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Info {
    pub model: String,
    /// What the machine name is derived from when there is one: the SMBIOS system UUID (or
    /// serial), the same whichever interfaces are up. Empty on machines without SMBIOS.
    pub machine_id: String,
    pub cpu: String,
    /// SIMD tier and decoder path, from `cpu::summary`.
    pub isa: String,
    pub mem_mb: u64,
    pub os: String,
    pub ifaces: Vec<Iface>,
    /// Keyboards and pointing devices the kernel attached, from dmesg.
    pub keyboards: Vec<String>,
    pub pointers: Vec<String>,
    /// USB devices and disks the kernel attached (umass/sd/run/urtwn/axe ...).
    pub usb: Vec<String>,
    /// Disks, optical drive and GPU from dmesg, as (label, "500 GB hdd").
    pub parts: Vec<(&'static str, String)>,
    /// The last envstat reading: battery, AC, SMC power.
    pub env: EnvReading,
    pub temp_c: Option<f64>,
}

impl Info {
    /// What the machine name hashes: the machine's own identity, so the name stays the same
    /// with two addresses (wired and wifi) whichever comes up first; the address only where
    /// there is no SMBIOS (PowerPC Macs).
    pub fn name_key<'a>(&'a self, ip: &'a str) -> &'a str {
        if self.machine_id.is_empty() {
            ip
        } else {
            &self.machine_id
        }
    }

    /// The address the name is derived from and the Mac is told to dial: the first IPv4
    /// on a non-loopback interface that has a link, preferring wired ones (they come first
    /// in `ifconfig -l` order on the appliance anyway). A routable address wins; a
    /// link-local one (direct cable, no DHCP) is used when there is nothing else.
    pub fn primary_ip(&self) -> String {
        let ips: Vec<&str> = self
            .ifaces
            .iter()
            .filter(|i| !i.name.starts_with("lo") && i.linked())
            .filter_map(|i| i.ipv4.as_deref())
            .collect();
        ips.iter()
            .find(|ip| !ip.starts_with("169.254."))
            .or_else(|| ips.first())
            .copied()
            .unwrap_or("")
            .to_string()
    }
}

/// Parse `ifconfig -a` (BSD layout): a header line starting in column 0, then
/// indented attribute lines.
pub fn parse_ifconfig(out: &str) -> Vec<Iface> {
    let mut v: Vec<Iface> = Vec::new();
    for line in out.lines() {
        if line.is_empty() {
            continue;
        }
        if !line.starts_with(|c: char| c.is_whitespace()) {
            if let Some((name, rest)) = line.split_once(':') {
                v.push(Iface { name: name.to_string(), up: rest.contains("<UP") || rest.contains(",UP"), ..Default::default() });
            }
            continue;
        }
        let Some(cur) = v.last_mut() else { continue };
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("inet ") {
            // rc gives the cable port 10.77.0.2 for a bench cable as well: any other address is the real one.
            if cur.ipv4.as_deref().map_or(true, |ip| ip == "10.77.0.2") {
                let ip = rest.split(|c: char| c == ' ' || c == '/').next().unwrap_or("");
                cur.ipv4 = Some(ip.to_string());
            }
        } else if let Some(rest) = t.strip_prefix("status:") {
            cur.status = Some(rest.trim().to_string());
        } else if let Some(rest) = t.strip_prefix("ssid ") {
            let ssid = if let Some(q) = rest.strip_prefix('"') {
                q.split('"').next().unwrap_or("").to_string()
            } else {
                rest.split_whitespace().next().unwrap_or("").to_string()
            };
            if !ssid.is_empty() {
                cur.ssid = Some(ssid);
            }
        }
    }
    v
}

/// Names of the input devices the kernel attached, from `dmesg` text:
/// `[   2.1] ums0 at uhidev1: ...` -> pointer `ums0`. Shown on the standby screen so
/// "the trackpad does nothing" can be told apart from "the kernel has no driver
/// for it".
pub fn parse_usb_devices(dmesg: &str) -> Vec<String> {
    const USB: [&str; 14] = ["umass", "sd", "run", "urtwn", "rum", "ural", "zyd", "athn", "axe", "axen", "ure", "cdce", "urndis", "bwfm"];
    let mut v = Vec::new();
    for line in dmesg.lines() {
        let l = line.trim_start();
        let l = l.strip_prefix('[').and_then(|r| r.split_once(']')).map_or(l, |(_, r)| r).trim_start();
        let mut w = l.split_whitespace();
        let (Some(name), Some("at")) = (w.next(), w.next()) else { continue };
        let base = name.trim_end_matches(|c: char| c.is_ascii_digit());
        if USB.contains(&base) && !v.iter().any(|n| n == name) {
            v.push(name.to_string());
        }
    }
    v
}

/// "vendor 8086 product 1626" (with or without 0x) -> (0x8086, 0x1626).
fn pci_ids(desc: &str) -> Option<(u32, u32)> {
    let rest = desc.strip_prefix("vendor ")?;
    let (v, p) = rest.split_once(" product ")?;
    let num = |s: &str| u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    Some((num(v)?, num(p)?))
}

/// The Macs' Intel iGPUs, for kernels whose pcidevs has no name for the chip
/// and dmesg shows only ids: "vendor 8086 product 1626" (NetBSD 11 prints it
/// without the 0x, older kernels with). Outside the table the ids stay visible
/// as-is rather than dropping the GPU row, which reads as "no GPU".
fn gpu_name(desc: &str) -> Option<&'static str> {
    const MACS: [(u32, u32, &str); 13] = [
        (0x8086, 0x27a2, "Intel GMA 950"),            // MacBook, Air 1,x-2,x
        (0x8086, 0x2a02, "Intel GMA X3100"),          // MacBook, Air 2008-09
        (0x8086, 0x0116, "Intel HD Graphics 3000"),   // Air 4,x (2011)
        (0x8086, 0x0126, "Intel HD Graphics 3000"),
        (0x8086, 0x0166, "Intel HD Graphics 4000"),   // Air 5,2 (2012)
        (0x8086, 0x0a26, "Intel HD Graphics 5000"),   // Air 6,x (2013-14)
        (0x8086, 0x0a2e, "Intel Iris Graphics 5100"),
        (0x8086, 0x0d22, "Intel Iris Pro Graphics 5200"),
        (0x8086, 0x0d26, "Intel Iris Pro Graphics 5200"),
        (0x8086, 0x1616, "Intel HD Graphics 5500"),
        (0x8086, 0x1622, "Intel HD Graphics 6000"),
        (0x8086, 0x1626, "Intel HD Graphics 6000"),   // Air 7,x (2015)
        (0x8086, 0x162b, "Intel Iris Graphics 6100"), // MacBook Pro 2015 13"
    ];
    let (v, p) = pci_ids(desc)?;
    MACS.iter().find(|(mv, mp, _)| *mv == v && *mp == p).map(|(_, _, n)| *n)
}

/// The machine's storage and graphics, roughly: `wd0: ... 512 bytes/sect x 976773168
/// sectors` -> ("disk", "500 GB hdd"). Sizes are decimal, as on the label.
pub fn parse_components(dmesg: &str) -> Vec<(&'static str, String)> {
    const GPU: [&str; 12] = ["vga", "genfb", "i915drmkms", "radeon", "radeondrmkms", "nouveau", "machfb", "r128fb", "voodoofb", "gffb", "chipsfb", "ofb"];
    let mut v: Vec<(String, &'static str, String)> = Vec::new();
    for line in dmesg.lines() {
        let l = line.trim_start();
        let l = l.strip_prefix('[').and_then(|r| r.split_once(']')).map_or(l, |(_, r)| r).trim_start();
        let Some((name, rest)) = l.split_once(' ') else { continue };
        let name = name.trim_end_matches(':');
        let base = name.trim_end_matches(|c: char| c.is_ascii_digit());
        if base.len() == name.len() {
            continue;
        }
        if let Some(at) = rest.strip_prefix("at ") {
            let desc = at.split_once(": ").map_or("", |(_, d)| d);
            let (label, val) = match base {
                "wd" => ("disk", "hdd".to_string()),
                "ld" => ("disk", if at.starts_with("sdmmc") { "sd card" } else { "ssd" }.to_string()),
                "sd" => ("disk", if desc.contains("removable") { "usb" } else { "disk" }.to_string()),
                "cd" => ("optical", if desc.to_uppercase().contains("DVD") { "dvd" } else { "cd" }.to_string()),
                b if GPU.contains(&b) && !desc.is_empty() => {
                    let clean = desc.split(" (rev.").next().unwrap_or(desc).trim();
                    let val = match gpu_name(clean) {
                        Some(n) => n.to_string(),
                        None => match pci_ids(clean) {
                            // Unnamed and not in the table: still a GPU row.
                            Some((v, p)) => format!("{v:04x}:{p:04x}"),
                            None => clean.to_string(),
                        },
                    };
                    ("gpu", val)
                }
                _ => continue,
            };
            if !v.iter().any(|(n, ..)| n == name) {
                v.push((name.to_string(), label, val));
            }
        } else if let Some((_, _, val)) = v.iter_mut().find(|(n, l, _)| n == name && *l == "disk") {
            // `wd0: <ST9500325AS>` names an SSD; `wd0: 465 GB, ... x 976773168 sectors` sizes it.
            if rest.starts_with('<') && rest.to_uppercase().contains("SSD") && val == "hdd" {
                *val = "ssd".into();
            }
            let Some(sz) = disk_bytes(rest) else { continue };
            if !val.starts_with(|c: char| c.is_ascii_digit()) {
                *val = format!("{} {val}", human_size(sz));
            }
        }
    }
    v.into_iter().map(|(_, l, val)| (l, val)).collect()
}

/// `512 bytes/sect x 976773168 sectors` -> bytes.
fn disk_bytes(s: &str) -> Option<u64> {
    let (a, b) = s.split_once(" bytes/sect x ")?;
    let bps: u64 = a.rsplit(' ').next()?.parse().ok()?;
    let n: u64 = b.split_whitespace().next()?.parse().ok()?;
    Some(bps * n)
}

fn human_size(b: u64) -> String {
    let gb = b as f64 / 1e9;
    if gb >= 1000.0 {
        format!("{:.1} TB", gb / 1000.0)
    } else if gb >= 1.0 {
        format!("{gb:.0} GB")
    } else {
        format!("{:.0} MB", b as f64 / 1e6)
    }
}

/// `old` plus the names in `new` it does not have yet.
fn merge(old: &[String], new: Vec<String>) -> Vec<String> {
    let mut v = old.to_vec();
    for n in new {
        if !v.contains(&n) {
            v.push(n);
        }
    }
    v
}

pub fn parse_input_devices(dmesg: &str) -> (Vec<String>, Vec<String>) {
    const KBD: [&str; 5] = ["ukbd", "adbkbd", "akbd", "pckbd", "btkbd"];
    const PTR: [&str; 8] = ["ums", "uatp", "uwsp", "adbms", "ams", "pms", "uts", "btms"];
    let (mut k, mut p) = (Vec::new(), Vec::new());
    for line in dmesg.lines() {
        let l = line.trim_start();
        let l = l.strip_prefix('[').and_then(|r| r.split_once(']')).map_or(l, |(_, r)| r).trim_start();
        let mut w = l.split_whitespace();
        let (Some(name), Some("at")) = (w.next(), w.next()) else { continue };
        let base = name.trim_end_matches(|c: char| c.is_ascii_digit());
        let list = if KBD.contains(&base) { &mut k } else if PTR.contains(&base) { &mut p } else { continue };
        if !list.iter().any(|n| n == name) {
            list.push(name.to_string());
        }
    }
    (k, p)
}

pub(super) fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let o = std::process::Command::new(cmd).args(args).stderr(std::process::Stdio::null()).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

pub(crate) fn sysctl(name: &str) -> Option<String> {
    run("sysctl", &["-n", name]).filter(|s| !s.is_empty())
}

/// The Open Firmware model of a PowerPC Mac ("PowerBook6,3"). NetBSD/macppc reads it at boot
/// but publishes no sysctl for it (hw.machine is just "macppc"), so ask /dev/openfirm for the
/// root node's `model` property, as ofctl(8) does.
#[cfg(all(target_os = "netbsd", target_arch = "powerpc"))]
fn openfirm_model() -> Option<String> {
    use crate::display::fb::libc_ioctl;
    use std::os::fd::AsRawFd;
    #[repr(C)]
    struct OfIocDesc {
        nodeid: i32,
        namelen: i32,
        name: *const u8,
        buflen: i32,
        buf: *mut u8,
    }
    // _IOWR('O', n, struct ofiocdesc): 1 = OFIOCGET, 7 = OFIOCFINDDEVICE
    let iowr = |n: u32| 0xc000_0000u32 | (std::mem::size_of::<OfIocDesc>() as u32 & 0x1fff) << 16 | (b'O' as u32) << 8 | n;
    let f = std::fs::File::open("/dev/openfirm").ok()?;
    let mut d = OfIocDesc { nodeid: 0, namelen: 1, name: b"/".as_ptr(), buflen: 0, buf: std::ptr::null_mut() };
    if unsafe { libc_ioctl(f.as_raw_fd(), iowr(7) as _, &mut d as *mut OfIocDesc) } < 0 {
        return None;
    }
    let mut buf = [0u8; 64];
    d.namelen = 5;
    d.name = b"model".as_ptr();
    d.buflen = buf.len() as i32;
    d.buf = buf.as_mut_ptr();
    if unsafe { libc_ioctl(f.as_raw_fd(), iowr(1) as _, &mut d as *mut OfIocDesc) } < 0 || d.buflen <= 0 {
        return None;
    }
    let id = String::from_utf8_lossy(&buf[..d.buflen as usize]).trim_end_matches('\0').trim().to_string();
    (!id.is_empty()).then_some(id)
}

#[cfg(not(all(target_os = "netbsd", target_arch = "powerpc")))]
fn openfirm_model() -> Option<String> {
    None
}

/// A stable identity for this machine: the SMBIOS system UUID, else its serial. Firmware fills
/// unset fields with placeholders, which would give every such machine the same name.
fn machine_id() -> String {
    let real = |s: &String| {
        let t = s.trim();
        let hex: String = t.chars().filter(|c| c.is_ascii_hexdigit()).collect();
        !t.is_empty()
            && !hex.chars().all(|c| c == '0')
            && !hex.chars().all(|c| c == 'f' || c == 'F')
            && !["not specified", "not available", "to be filled by o.e.m.", "system serial number", "0123456789", "none"]
                .contains(&t.to_ascii_lowercase().as_str())
    };
    sysctl("machdep.dmi.system-uuid")
        .filter(real)
        .or_else(|| sysctl("machdep.dmi.system-serial").filter(real))
        .unwrap_or_default()
}

fn static_info() -> Info {
    let model = sysctl("machdep.dmi.system-product")
        .or_else(|| sysctl("hw.model").filter(|_| cfg!(target_os = "macos")))
        .or_else(openfirm_model)
        .or_else(|| sysctl("hw.machine"))
        .unwrap_or_else(|| "Unknown Mac".into());
    let cpu = sysctl("machdep.cpu_brand")
        .or_else(|| sysctl("machdep.dmi.processor-version"))
        .or_else(|| sysctl("machdep.cpu.brand_string"))
        .or_else(|| sysctl("hw.model"))
        .unwrap_or_default();
    let mem = sysctl("hw.physmem64").or_else(|| sysctl("hw.memsize")).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    Info {
        model,
        machine_id: machine_id(),
        cpu,
        isa: crate::cpu::summary(),
        mem_mb: mem / (1024 * 1024),
        os: match (sysctl("kern.ostype"), sysctl("kern.osrelease")) {
            (Some(t), Some(r)) => format!("{t} {r}"),
            _ => String::new(),
        },
        ..Default::default()
    }
}

pub struct Collector {
    shared: Arc<Mutex<Info>>,
}

impl Collector {
    pub fn start() -> Collector {
        let shared = Arc::new(Mutex::new(static_info()));
        let s = Arc::clone(&shared);
        std::thread::spawn(move || {
            let mut env = EnvReading::default();
            let mut tick = 0u32;
            loop {
                crate::source::remote::wait_while_streaming();
                let ifaces = run("ifconfig", &["-a"]).map(|o| parse_ifconfig(&o)).unwrap_or_default();
                // Battery/temperature cost a fork each; every third pass.
                if tick % 3 == 0 {
                    if let Some(o) = run("envstat", &[]) {
                        env = parse_envstat(&o);
                    }
                }
                // Devices appear when a USB keyboard or mouse is plugged in.
                let dm = if tick % 10 == 0 { run("dmesg", &[]) } else { None };
                // The message buffer wraps: once the boot banner is gone, so are the attach
                // lines, and what was found before still stands.
                let whole = dm.as_deref().map_or(false, |d| d.contains("Copyright (c)"));
                let devs = dm.as_deref().map(parse_input_devices);
                let usbd = dm.as_deref().map(parse_usb_devices);
                let parts = dm.as_deref().map(parse_components);
                tick = tick.wrapping_add(1);
                {
                    let mut g = s.lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(u) = usbd {
                        g.usb = if whole { u } else { merge(&g.usb, u) };
                    }
                    if let Some(c) = parts.filter(|c| whole || !c.is_empty()) {
                        g.parts = c;
                    }
                    if let Some((k, p)) = devs {
                        g.keyboards = if whole { k } else { merge(&g.keyboards, k) };
                        g.pointers = if whole { p } else { merge(&g.pointers, p) };
                    }
                    g.ifaces = ifaces;
                    g.env = env.clone();
                    g.temp_c = env.temps.iter().cloned().fold(None, |m: Option<f64>, t| Some(m.map_or(t, |x| x.max(t))));
                }
                std::thread::sleep(Duration::from_secs(3));
            }
        });
        Collector { shared }
    }

    pub fn snapshot(&self) -> Info {
        self.shared.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = "lo0: flags=0x8049<UP,LOOPBACK,RUNNING,MULTICAST> mtu 33624\n\
\tinet 127.0.0.1/8 flags 0x0\n\
axen0: flags=0x8843<UP,BROADCAST,RUNNING,SIMPLEX,MULTICAST> mtu 1500\n\
\tstatus: active\n\
\tinet 169.254.3.4/16 flags 0x0\n\
bwn_pci0: flags=0x8843<UP,BROADCAST,RUNNING,SIMPLEX,MULTICAST> mtu 1500\n\
\tssid \"my net\" chan 100\n\
\tstatus: active\n\
\tinet 192.168.1.5/24 broadcast 192.168.1.255 flags 0x0\n\
wm0: flags=0x8802<BROADCAST,SIMPLEX,MULTICAST> mtu 1500\n";

    #[test]
    fn the_bench_address_gives_way_to_the_lan() {
        let port = |a: &str| format!("wm0: flags=0x8843<UP,RUNNING> mtu 1500\n\tstatus: active\n{a}");
        let (bench, lan) = ("\tinet 10.77.0.2/30 flags 0\n", "\tinet 192.168.1.7/24 flags 0\n");
        for (text, want) in [(format!("{bench}{lan}"), "192.168.1.7"), (format!("{lan}{bench}"), "192.168.1.7"), (bench.into(), "10.77.0.2")] {
            assert_eq!(parse_ifconfig(&port(&text))[0].ipv4.as_deref(), Some(want));
        }
    }

    #[test]
    fn parses_interfaces() {
        let v = parse_ifconfig(OUT);
        assert_eq!(v.len(), 4);
        assert_eq!(v[2].name, "bwn_pci0");
        assert_eq!(v[2].ipv4.as_deref(), Some("192.168.1.5"));
        assert_eq!(v[2].ssid.as_deref(), Some("my net"));
        assert!(v[2].up);
        assert!(!v[3].up);
    }

    #[test]
    fn finds_attached_input_devices() {
        let d = "[   1.5] ukbd0 at uhidev0\n[   1.9] ums0 at uhidev1: 5 buttons and Z dir\n[   2.0] uatp0 at uhidev2 reportid 1\n[   2.0] uwsp0 at uhub1 port 2 configuration 1 interface 2\nwsmouse1 at ums0 mux 0\n[ 2.1] ukbd0 at uhidev0\n";
        let (k, p) = parse_input_devices(d);
        assert_eq!(k, ["ukbd0"]);
        assert_eq!(p, ["ums0", "uatp0", "uwsp0"]);
        assert_eq!(parse_input_devices("nothing here"), (vec![], vec![]));
    }

    #[test]
    fn lists_disks_optical_and_gpu() {
        let d = "[   1.0] vga0 at pci1 dev 0 function 0: ATI Technologies Radeon X1600 (rev. 0x00)\n\
[   1.2] wd0 at atabus0 drive 0\n\
[   1.2] wd0: <ST9500325AS>\n\
[   1.2] wd0: 465 GB, 969021 cyl, 16 head, 63 sec, 512 bytes/sect x 976773168 sectors\n\
[   1.3] cd0 at atapibus0 drive 0: <MATSHITA DVD-R   UJ-857, , 0> cdrom removable\n\
[   1.4] sd0 at scsibus0 target 0 lun 0: <SanDisk, Cruzer, 1.00> disk removable\n\
[   1.4] sd0: 14800 MB, 7400 cyl, 64 head, 32 sec, 512 bytes/sect x 30310400 sectors\n\
[   1.5] ld0 at nvme0 nsid 1\n\
[   1.5] ld0: <APPLE SSD SM0256G>\n\
[   1.5] ld0: 233 GB, 31130 cyl, 255 head, 63 sec, 4096 bytes/sect x 61279344 sectors\n\
[   1.6] genfb0 at pci0 dev 2 function 0: vendor 0x8086 product 0x27a2 (rev. 0x03)\n\
[   1.6] i915drmkms0 at pci0 dev 2 function 0: vendor 8086 product 1626 (rev. 0x09)\n";
        let want: Vec<(&str, String)> = vec![
            ("gpu", "ATI Technologies Radeon X1600".into()),
            ("disk", "500 GB hdd".into()),
            ("optical", "dvd".into()),
            ("disk", "16 GB usb".into()),
            ("disk", "251 GB ssd".into()),
            ("gpu", "Intel GMA 950".into()),
            ("gpu", "Intel HD Graphics 6000".into()),
        ];
        assert_eq!(parse_components(d), want);
    }

    #[test]
    fn an_unnamed_gpu_stays_visible_with_its_ids() {
        // Not in the table: keep the row with the ids, do not hide the GPU.
        let d = "genfb0 at pci0 dev 2 function 0: vendor 0x8086 product 0x9999 (rev. 0x03)\n";
        assert_eq!(parse_components(d), vec![("gpu", "8086:9999".to_string())]);
    }

    #[test]
    fn primary_ip_skips_loopback_and_link_local() {
        let info = Info { ifaces: parse_ifconfig(OUT), ..Default::default() };
        assert_eq!(info.primary_ip(), "192.168.1.5");
        assert_eq!(Info::default().primary_ip(), "");
    }

    #[test]
    fn primary_ip_ignores_a_dropped_wifi_and_falls_back_to_link_local() {
        // Cable to the Mac (no DHCP server: link-local), WiFi off the network but still
        // holding its old lease.
        let out = OUT.replace("chan 100\n\tstatus: active", "chan 100\n\tstatus: no network");
        let v = parse_ifconfig(&out);
        assert_eq!(v[2].status.as_deref(), Some("no network"));
        assert!(!v[2].linked());
        let info = Info { ifaces: v, ..Default::default() };
        assert_eq!(info.primary_ip(), "169.254.3.4");
        // Wired without carrier and nothing else: no address to offer.
        let out = "axen0: flags=0x8843<UP,BROADCAST,RUNNING> mtu 1500\n\tstatus: no carrier\n\tinet 10.0.0.2/24\n";
        assert_eq!(Info { ifaces: parse_ifconfig(out), ..Default::default() }.primary_ip(), "");
    }
}
