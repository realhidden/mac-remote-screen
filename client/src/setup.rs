//! What the Mac app puts on a stick for its owner: WiFi, an ssh key, and firmware we may not
//! hand out. It is in a partition of its own, "mrs-setup", which no system mounts, so the app
//! writes it without knowing our file systems. Every system on the stick (PowerPC, 32 and 64 bit)
//! copies it into its own root at its first boot, `mrsd --setup sd0` in /etc/rc, and again when it
//! has changed.
//!
//! The partition: "MRSSETUP1" padded with NULs to 16 bytes, u32 body length, u32 CRC-32 of the
//! body; the body is entries of u16 name length, u32 data length, name, data. All big-endian.
//! `server/Sources/StickWriter/Setup.swift` writes it.

use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub const PARTITION: &str = "mrs-setup";
const MAGIC: &[u8; 16] = b"MRSSETUP1\0\0\0\0\0\0\0";
const MAX: u32 = 16 << 20;
/// The CRC of what this root already has.
const STAMP: &str = "etc/mrs-setup";

type Entries = Vec<(String, Vec<u8>)>;

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |mut c, &b| {
        c ^= b as u32;
        for _ in 0..8 {
            c = (c >> 1) ^ (0xedb8_8320 & (c & 1).wrapping_neg());
        }
        c
    })
}

/// Raw disks only read whole blocks.
fn read_at(f: &mut (impl Read + Seek), block: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut b = vec![0; len.div_ceil(512) * 512];
    f.seek(SeekFrom::Start(block * 512))?;
    f.read_exact(&mut b)?;
    b.truncate(len);
    Ok(b)
}

/// The first block and the size of the setup partition, from the Apple partition map.
fn find(f: &mut (impl Read + Seek)) -> io::Result<Option<(u64, u64)>> {
    if !read_at(f, 0, 512)?.starts_with(b"ER") {
        return Ok(None);
    }
    for i in 1..64 {
        let e = read_at(f, i, 512)?;
        if !e.starts_with(b"PM") {
            break;
        }
        if e[16..48].split(|&b| b == 0).next() == Some(PARTITION.as_bytes()) {
            return Ok(Some((be32(&e[8..]) as u64, be32(&e[12..]) as u64)));
        }
    }
    Ok(None)
}

fn parse(mut b: &[u8]) -> io::Result<Entries> {
    let mut out = Vec::new();
    while !b.is_empty() {
        if b.len() < 6 {
            return Err(bad("cut short"));
        }
        let (n, d) = (u16::from_be_bytes([b[0], b[1]]) as usize, be32(&b[2..]) as usize);
        b = &b[6..];
        if b.len() < n || b.len() - n < d {
            return Err(bad("cut short"));
        }
        out.push((String::from_utf8(b[..n].to_vec()).map_err(|_| bad("name"))?, b[n..n + d].to_vec()));
        b = &b[n + d..];
    }
    Ok(out)
}

fn put(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    if fs::read(path).is_ok_and(|old| old == data) {
        return Ok(());
    }
    let dir = path.parent().ok_or_else(|| bad("path"))?;
    fs::create_dir_all(dir)?;
    let tmp = path.with_extension("mrs-new");
    let mut f = fs::File::create(&tmp)?;
    f.set_permissions(fs::Permissions::from_mode(mode))?;
    f.write_all(data)?;
    f.sync_all()?;
    fs::rename(&tmp, path)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|c| format!("{c:02x}")).collect()
}

/// The saved networks with this one added, or put in place of the one with the same name.
fn with_network(conf: &str, ssid: &[u8], psk: &str) -> String {
    let name = hex(ssid);
    let same = |line: &str| {
        line.trim().strip_prefix("ssid=").is_some_and(|v| match v.strip_prefix('"') {
            Some(q) => q.trim_end_matches('"').as_bytes() == ssid,
            None => v.eq_ignore_ascii_case(&name),
        })
    };
    let (mut out, mut block) = (String::new(), None::<String>);
    for line in conf.lines() {
        let l = format!("{line}\n");
        if line.trim() == "network={" {
            block = Some(l);
        } else if let Some(b) = &mut block {
            b.push_str(&l);
            if line.trim() == "}" {
                if !b.lines().any(same) {
                    out.push_str(b);
                }
                block = None;
            }
        } else {
            out.push_str(&l);
        }
    }
    if out.is_empty() {
        out = "ctrl_interface=/var/run/wpa_supplicant\nupdate_config=1\n".into();
    }
    let key = if psk.is_empty() { "key_mgmt=NONE".into() } else { format!("psk={psk}") };
    out + &format!("network={{\n    ssid={name}\n    {key}\n}}\n")
}

fn apply(root: &Path, entries: &Entries) -> io::Result<()> {
    for (name, data) in entries {
        if name == "wifi" {
            // The name, a NUL, and the network's key as 64 hex digits (nothing: an open network).
            let cut = data.iter().position(|&b| b == 0).ok_or_else(|| bad("wifi"))?;
            let psk = std::str::from_utf8(&data[cut + 1..]).map_err(|_| bad("wifi"))?;
            if cut == 0 || cut > 32 || !(psk.is_empty() || psk.len() == 64 && psk.bytes().all(|b| b.is_ascii_hexdigit())) {
                return Err(bad("wifi"));
            }
            let p = root.join("etc/wpa_supplicant.conf");
            let conf = fs::read_to_string(&p).unwrap_or_default();
            put(&p, with_network(&conf, &data[..cut], psk).as_bytes(), 0o600)?;
        } else if name == "ssh" {
            let p = root.join("root/.ssh/authorized_keys");
            let mut keys = fs::read_to_string(&p).unwrap_or_default();
            for k in std::str::from_utf8(data).map_err(|_| bad("ssh"))?.lines().map(str::trim) {
                if !k.is_empty() && !keys.lines().any(|l| l.trim() == k) {
                    if !keys.is_empty() && !keys.ends_with('\n') {
                        keys.push('\n');
                    }
                    keys += k;
                    keys.push('\n');
                }
            }
            fs::create_dir_all(root.join("root/.ssh"))?;
            fs::set_permissions(root.join("root/.ssh"), fs::Permissions::from_mode(0o700))?;
            put(&p, keys.as_bytes(), 0o600)?;
        } else if let Some(rest) = name.strip_prefix("firmware/") {
            if rest.split('/').any(|c| c.is_empty() || c == "." || c == "..") {
                return Err(bad("firmware name"));
            }
            put(&root.join("libdata/firmware").join(rest), data, 0o644)?;
        }
        // Anything else is from a newer app than this stick.
    }
    Ok(())
}

/// Where the app's network start leaves it: in the memory disk, right behind the file system.
fn find_behind(disk: &[u8]) -> Option<Vec<u8>> {
    (0..disk.len() / 512).rev().map(|i| &disk[i * 512..]).find_map(|b| {
        let len = if b.starts_with(MAGIC) { be32(&b[16..]) as usize } else { return None };
        let body = b.get(24..24 + len)?;
        (crc32(body) == be32(&b[20..])).then(|| body.to_vec())
    })
}

/// Copy the setup on `disk` into `root`. The number of entries, or None when there is nothing new.
pub fn run(disk: &mut (impl Read + Seek), root: &Path) -> io::Result<Option<usize>> {
    let Some((start, blocks)) = find(disk)? else { return Ok(None) };
    let head = read_at(disk, start, 24)?;
    if !head.starts_with(MAGIC) {
        return Ok(None);
    }
    let (len, crc) = (be32(&head[16..]), be32(&head[20..]));
    let stamp = format!("{crc:08x}\n");
    if fs::read_to_string(root.join(STAMP)).is_ok_and(|s| s == stamp) {
        return Ok(None);
    }
    if len > MAX || (len as u64 + 24).div_ceil(512) > blocks {
        return Err(bad("size"));
    }
    let body = read_at(disk, start, 24 + len as usize)?.split_off(24);
    if crc32(&body) != crc {
        return Err(bad("checksum"));
    }
    let entries = parse(&body)?;
    apply(root, &entries)?;
    put(&root.join(STAMP), stamp.as_bytes(), 0o644)?;
    Ok(Some(entries.len()))
}

/// `mrsd --setup sd0`, or md0: a root in memory, which is new at every start. The whole disk is partition d on Intel and c on PowerPC.
pub fn main(disk: &str) -> i32 {
    for part in ["d", "c"] {
        let Ok(mut f) = fs::File::open(format!("/dev/r{disk}{part}")) else { continue };
        let done = if disk.starts_with("md") {
            let mut all = Vec::new();
            f.read_to_end(&mut all).and_then(|_| match find_behind(&all) {
                Some(body) => parse(&body).and_then(|e| apply(Path::new("/"), &e).map(|_| Some(e.len()))),
                None => Ok(None),
            })
        } else {
            run(&mut f, Path::new("/"))
        };
        match done {
            Ok(Some(n)) => println!("setup: {n} things from the Mac app's settings"),
            Ok(None) => continue,
            Err(e) => {
                println!("setup: {e}");
                return 1;
            }
        }
        break;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn disk(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        for (n, d) in entries {
            body.extend((n.len() as u16).to_be_bytes());
            body.extend((d.len() as u32).to_be_bytes());
            body.extend(n.as_bytes());
            body.extend(*d);
        }
        let mut out = vec![0u8; 512 * 64];
        out[..2].copy_from_slice(b"ER");
        for (i, name, start, count) in [(1, "Apple", 1u32, 63u32), (2, PARTITION, 16, 48)] {
            let e = &mut out[512 * i..512 * (i + 1)];
            e[..2].copy_from_slice(b"PM");
            e[8..12].copy_from_slice(&start.to_be_bytes());
            e[12..16].copy_from_slice(&count.to_be_bytes());
            e[16..16 + name.len()].copy_from_slice(name.as_bytes());
        }
        let p = 512 * 16;
        out[p..p + 16].copy_from_slice(MAGIC);
        out[p + 16..p + 20].copy_from_slice(&(body.len() as u32).to_be_bytes());
        out[p + 20..p + 24].copy_from_slice(&crc32(&body).to_be_bytes());
        out[p + 24..p + 24 + body.len()].copy_from_slice(&body);
        out
    }

    fn root(name: &str) -> std::path::PathBuf {
        let r = std::env::temp_dir().join(format!("mrs-setup-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&r);
        fs::create_dir_all(r.join("etc")).unwrap();
        r
    }

    #[test]
    fn network_start_leaves_it_behind_the_root() {
        let d = disk(&[("ssh", b"k")]);
        let blob = &d[512 * 16..512 * 17];
        let mut all = vec![7u8; 512 * 9];
        all[512..528].copy_from_slice(MAGIC); // this very program is in the root as well
        assert_eq!(find_behind(&all), None);
        all.extend(blob);
        assert_eq!(parse(&find_behind(&all).unwrap()).unwrap(), vec![("ssh".to_string(), b"k".to_vec())]);
        assert_eq!(find_behind(&[]), None);
    }

    #[test]
    fn settings_land_once_and_again_when_changed() {
        let r = root("land");
        let get = |p: &str| fs::read_to_string(r.join(p)).unwrap();
        let mode = |p: &str| fs::metadata(r.join(p)).unwrap().permissions().mode() & 0o777;
        let key = "0123456789abcdef".repeat(4);
        let wifi = [b"My Net\0".as_slice(), key.as_bytes()].concat();
        let d = disk(&[("wifi", &wifi), ("ssh", b"ssh-ed25519 AAAA me\n"), ("firmware/bwn/v4/x.fw", b"fw"), ("later", b"?")]);
        assert_eq!(run(&mut Cursor::new(&d), &r).unwrap(), Some(4));
        assert!(get("etc/wpa_supplicant.conf").contains(&format!("    ssid=4d79204e6574\n    psk={key}\n")));
        assert_eq!((mode("etc/wpa_supplicant.conf"), mode("root/.ssh"), mode("root/.ssh/authorized_keys")), (0o600, 0o700, 0o600));
        assert_eq!((get("root/.ssh/authorized_keys"), get("libdata/firmware/bwn/v4/x.fw")), ("ssh-ed25519 AAAA me\n".into(), "fw".into()));

        // The same settings again do not undo what was changed on the machine since.
        fs::write(r.join("root/.ssh/authorized_keys"), "").unwrap();
        assert_eq!(run(&mut Cursor::new(&d), &r).unwrap(), None);
        assert_eq!(get("root/.ssh/authorized_keys"), "");

        // New ones do, and saved networks stay.
        assert_eq!(run(&mut Cursor::new(&disk(&[("wifi", b"Other\0")])), &r).unwrap(), Some(1));
        let conf = get("etc/wpa_supplicant.conf");
        assert!(conf.contains("ssid=4d79204e6574") && conf.contains("ssid=4f74686572\n    key_mgmt=NONE"));
        fs::remove_dir_all(&r).unwrap();
    }

    #[test]
    fn a_network_replaces_the_one_of_its_name() {
        let old = "update_config=1\nnetwork={\n\tssid=\"My Net\"\n\tpsk=\"old\"\n}\nnetwork={\n\tssid=\"B\"\n}\n";
        let new = with_network(old, b"My Net", "ab");
        assert!(!new.contains("old") && new.contains("ssid=\"B\"") && new.contains("ssid=4d79204e6574\n    psk=ab"));
    }

    #[test]
    fn broken_or_missing_settings_change_nothing() {
        let r = root("broken");
        let mut d = disk(&[("ssh", b"k")]);
        d[512 * 16 + 26] ^= 1;
        assert!(run(&mut Cursor::new(&d), &r).is_err());
        assert!(run(&mut Cursor::new(&disk(&[("firmware/../../etc/rc", b"x")])), &r).is_err());
        let mut empty = disk(&[]);
        empty[512 * 16..512 * 17].fill(0);
        assert_eq!(run(&mut Cursor::new(&empty), &r).unwrap(), None);
        assert_eq!(run(&mut Cursor::new(&vec![0u8; 4096]), &r).unwrap(), None);
        assert_eq!(fs::read_dir(r.join("etc")).unwrap().count(), 0);
        fs::remove_dir_all(&r).unwrap();
    }

    #[test]
    fn crc_is_the_usual_one() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }
}
