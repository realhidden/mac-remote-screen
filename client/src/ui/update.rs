//! Bring an installed system up to date from the one on a stick, file by file.
//!
//! Only files that differ are replaced, each by a rename, so what is running keeps running and an
//! interrupted update can simply be started again. The kernel goes last but one and the version
//! stamp last: a half-done update never claims to be finished. Settings stay (`KEEP`).

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{chown, lchown, symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub const VERSION_FILE: &str = "etc/mrs-version";

/// Not part of the system: device nodes, state and mount points.
const SKIP: [&str; 6] = ["dev", "var", "tmp", "mnt", "proc", "kern"];
/// The user's, once they exist. A trailing `*` matches the rest of the path.
const KEEP: [&str; 8] =
    ["etc/wpa_supplicant.conf", "etc/mrs.conf", "etc/mrs-pointer", "etc/mrs-volume", "etc/mrs-kbdlight", "etc/entropy-seed", "etc/ssh/ssh_host_*", "root/*"];
const TMP: &str = ".mrs-new";
/// Tailscale: 27 MB, a third of the system.
const BIG: &str = "usr/local/bin/tailscaled";

fn kept(rel: &str) -> bool {
    KEEP.iter().any(|k| k.strip_suffix('*').map_or(rel == *k, |p| rel.starts_with(p)))
}

/// The build stamp of the system rooted at `root`, "2026-12-22 17:05 50c4873"; dates sort.
pub fn version(root: &Path) -> Option<String> {
    let v = fs::read_to_string(root.join(VERSION_FILE)).ok()?;
    Some(v.trim().to_string()).filter(|v| !v.is_empty())
}

fn walk(root: &Path, rel: &str, out: &mut Vec<String>) -> io::Result<()> {
    let mut names: Vec<_> = fs::read_dir(root.join(rel))?.collect::<Result<_, _>>()?;
    names.sort_by_key(|e| e.file_name());
    for e in names {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if (rel.is_empty() && SKIP.contains(&name)) || name.ends_with(TMP) {
            continue;
        }
        let path = if rel.is_empty() { name.to_string() } else { format!("{rel}/{name}") };
        let dir = e.file_type()?.is_dir();
        out.push(path.clone());
        if dir {
            walk(root, &path, out)?;
        }
    }
    Ok(())
}

fn same_content(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut fa, mut fb) = (fs::File::open(a)?, fs::File::open(b)?);
    let (mut ba, mut bb) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
    loop {
        let n = fa.read(&mut ba)?;
        if n == 0 {
            return Ok(fb.read(&mut bb)? == 0);
        }
        if fb.read_exact(&mut bb[..n]).is_err() || ba[..n] != bb[..n] {
            return Ok(false);
        }
    }
}

/// Make `dst` (a mounted root) the system in `src`. Returns how many entries changed.
pub fn update_tree(src: &Path, dst: &Path, mut progress: impl FnMut(u64, u64)) -> io::Result<usize> {
    let mut todo = Vec::new();
    walk(src, "", &mut todo)?;
    let rank = |p: &String| match p.as_str() {
        VERSION_FILE => 3,
        BIG => 2,
        p if !p.contains('/') && p.starts_with("netbsd") => 1,
        _ => 0,
    };
    todo.sort_by_key(rank); // stable: directories stay in front of what is in them
    let mut total = 0;
    for p in &todo {
        total += fs::symlink_metadata(src.join(p))?.len();
    }
    // A small install has no room for a second kernel or a second BIG next to the old one. Nothing
    // needs BIG to start, so it makes room and comes back last.
    let differs = |rel: &str| -> io::Result<bool> {
        let (a, b) = (src.join(rel), dst.join(rel));
        Ok(a.is_file() && b.is_file() && !same_content(&a, &b)?)
    };
    if src.join(BIG).is_file() && dst.join(BIG).is_file() && (differs("netbsd")? || differs(BIG)?) {
        if dst == Path::new("/") {
            // Its space is only free once it has stopped. The restart after the update starts it again.
            let _ = std::process::Command::new("pkill").args(["-f", "^/usr/local/bin/tailscaled"]).status();
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        fs::remove_file(dst.join(BIG))?;
    }
    let (mut done, mut changed) = (0, 0);
    for rel in &todo {
        let (from, to) = (src.join(rel), dst.join(rel));
        let m = fs::symlink_metadata(&from)?;
        changed += update_one(&from, &to, &m, rel).map_err(|e| io::Error::new(e.kind(), format!("{rel}: {e}")))? as usize;
        done += m.len();
        progress(done, total);
    }
    Ok(changed)
}

fn update_one(from: &Path, to: &Path, m: &fs::Metadata, rel: &str) -> io::Result<bool> {
    let old = fs::symlink_metadata(to).ok();
    if old.is_some() && !m.is_dir() && kept(rel) {
        return Ok(false);
    }
    let owner = |o: &fs::Metadata| (o.uid(), o.gid()) == (m.uid(), m.gid());
    if m.is_dir() {
        if old.as_ref().is_some_and(|o| o.is_dir()) {
            return Ok(false);
        }
        fs::create_dir(to)?;
        chown(to, Some(m.uid()), Some(m.gid()))?;
        fs::set_permissions(to, m.permissions())?;
        return Ok(true);
    }
    let tmp = PathBuf::from(format!("{}{TMP}", to.display()));
    if m.is_symlink() {
        let target = fs::read_link(from)?;
        if old.as_ref().is_some_and(|o| o.is_symlink()) && fs::read_link(to)? == target {
            return Ok(false);
        }
        let _ = fs::remove_file(&tmp);
        symlink(&target, &tmp)?;
        lchown(&tmp, Some(m.uid()), Some(m.gid()))?;
    } else if m.is_file() {
        if let Some(o) = old.as_ref().filter(|o| o.is_file() && o.len() == m.len()) {
            if same_content(from, to)? {
                if o.permissions().mode() != m.permissions().mode() || !owner(o) {
                    chown(to, Some(m.uid()), Some(m.gid()))?;
                    fs::set_permissions(to, m.permissions())?;
                }
                return Ok(false);
            }
        }
        let copy = || -> io::Result<()> {
            let mut f = fs::File::create(&tmp)?;
            io::copy(&mut fs::File::open(from)?, &mut f)?;
            f.flush()?;
            f.sync_all()?;
            chown(&tmp, Some(m.uid()), Some(m.gid()))?;
            fs::set_permissions(&tmp, m.permissions()) // after chown, which clears setuid
        };
        if let Err(e) = copy() {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    } else {
        return Ok(false);
    }
    fs::rename(&tmp, to)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(root: &Path, rel: &str, data: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }

    #[test]
    fn replaces_what_differs_and_keeps_settings() {
        let base = std::env::temp_dir().join(format!("mrs-update-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (new, old) = (base.join("new"), base.join("old"));
        for (rel, data) in [("netbsd", "kernel 2"), ("bin/tool", "v2"), ("bin/same", "same"), ("etc/rc", "rc 2"),
            ("etc/mrs.conf", "sshd=1"), ("etc/wpa_supplicant.conf", "stick wifi"), ("etc/mrs-pointer", "1"),
            ("root/.ssh/authorized_keys", "stick key"), ("var/db/x", "stick state"), ("dev/null", ""),
            ("usr/share/deep/er", "added"), (BIG, "big"), (VERSION_FILE, "2026-12-22 17:05 abc\n")] {
            put(&new, rel, data);
        }
        symlink("tool", new.join("bin/link")).unwrap();
        fs::set_permissions(new.join("bin/tool"), fs::Permissions::from_mode(0o755)).unwrap();
        for (rel, data) in [("netbsd", "kernel 1"), ("bin/tool", "v1 longer"), ("bin/same", "same"), ("bin/link", "a file"),
            ("etc/rc", "rc 1"), ("etc/mrs.conf", "mine"), ("etc/wpa_supplicant.conf", "my wifi"),
            ("root/.ssh/authorized_keys", "my key"), ("var/db/x", "my state"), ("bin/tool.mrs-new", "leftover"), (BIG, "big")] {
            put(&old, rel, data);
        }
        let mut last = (0, 0);
        let mut room = false;
        let n = update_tree(&new, &old, |d, t| {
            last = (d, t);
            // The new kernel is in and the old BIG was gone for it.
            room |= fs::read_to_string(old.join("netbsd")).unwrap() == "kernel 2" && !old.join(BIG).exists();
        })
        .unwrap();
        assert!(room);
        assert_eq!(fs::read_to_string(old.join(BIG)).unwrap(), "big");
        let get = |rel: &str| fs::read_to_string(old.join(rel)).unwrap();
        assert_eq!((get("netbsd"), get("bin/tool"), get("etc/rc")), ("kernel 2".into(), "v2".into(), "rc 2".into()));
        assert_eq!(fs::metadata(old.join("bin/tool")).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(fs::read_link(old.join("bin/link")).unwrap(), Path::new("tool"));
        assert_eq!(get("usr/share/deep/er"), "added");
        assert_eq!((get("etc/mrs.conf"), get("etc/wpa_supplicant.conf")), ("mine".into(), "my wifi".into()));
        assert_eq!((get("root/.ssh/authorized_keys"), get("var/db/x")), ("my key".into(), "my state".into()));
        assert_eq!(get("etc/mrs-pointer"), "1", "a setting the old system did not have yet");
        assert!(!old.join("dev/null").exists() && !old.join("bin/tool.mrs-new").exists());
        assert_eq!(version(&old).as_deref(), Some("2026-12-22 17:05 abc"));
        assert!(n >= 8 && last.0 == last.1 && last.1 > 0);
        assert_eq!(update_tree(&new, &old, |_, _| {}).unwrap(), 0, "nothing left to do");
        fs::remove_dir_all(&base).unwrap();
    }
}
