//! The install screen: put this system on the Mac's own drive, update it there, or undo it.
//!
//! The disk work is `mrs-install`'s (image/netbsd/storm/mrs-install.c), run as a child whose lines
//! are parsed here; updating files is `update.rs`. Everything slow is on a worker thread, the UI
//! reads a snapshot. Nothing is written before the Y on the confirmation page.

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::canvas::{dim, rgb, Canvas, Color, BLACK};
use super::keymap::UiKey;
use super::{keycap, sysinfo, update};

const FG: Color = rgb(200, 200, 210);
const DIM: Color = rgb(120, 120, 132);
const FAINT: Color = rgb(60, 60, 70);
const OURS: Color = rgb(80, 200, 110);
const WARN: Color = rgb(255, 176, 0);
const SEL: Color = rgb(255, 255, 255);
/// What is on the drive already, told apart by shade.
const THEIRS: [Color; 4] = [rgb(70, 110, 170), rgb(95, 140, 200), rgb(60, 90, 140), rgb(110, 120, 180)];

const MNT: &str = "/mnt";
const ESP_IMAGE: &str = "usr/local/share/mrs-efi.gz";

fn tool() -> String {
    std::env::var("MRS_INSTALLER").unwrap_or_else(|_| "/usr/local/bin/mrs-install".into())
}

/// The running system came from a USB stick (rc says so).
pub fn on_usb() -> bool {
    std::env::var("MRS_USB_ROOT").map_or(false, |v| v == "1")
}

#[derive(Debug, Clone, PartialEq)]
struct Part {
    start: u64,
    count: u64,
    what: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Drive {
    name: String,
    sectors: u64,
    model: String,
    keep: Vec<Part>,
    add: Vec<Part>,
    backup: u64,
    undo: bool,
    /// The device of an installed copy, and its build stamp ("" = older than stamps).
    installed: Option<(String, String)>,
    error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Install,
    Update,
    Undo,
}

#[derive(Debug, Clone, PartialEq)]
enum Stage {
    Looking,
    Drives,
    Confirm(Action),
    /// Running from the drive, and a stick with another build was plugged in.
    Offer(Stick),
    Working { action: Action, done: u64, total: u64, what: String },
    Done(Action),
    Restarting(Action),
    Failed(String),
}

/// A plugged-in MRS stick: its root wedge, its disk, its build stamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stick {
    root: String,
    disk: String,
    version: String,
}

struct Shared {
    stage: Stage,
    drives: Vec<Drive>,
}

pub struct Installer {
    shared: Arc<Mutex<Shared>>,
    sel: usize,
}

fn lock(s: &Mutex<Shared>) -> std::sync::MutexGuard<'_, Shared> {
    s.lock().unwrap_or_else(|p| p.into_inner())
}

/// Run the tool, feeding its lines to `line`. Err is what it said to the user.
fn run(args: &[&str], mut line: impl FnMut(&str)) -> Result<(), String> {
    let mut child = Command::new(tool())
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("The installer could not be started ({e})."))?;
    if let Some(out) = child.stdout.take() {
        for l in BufReader::new(out).lines().map_while(Result::ok) {
            line(&l);
        }
    }
    let mut said = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut said);
    }
    match child.wait() {
        Ok(s) if s.success() => Ok(()),
        _ => {
            log::warn!("[MRS 70] mrs-install {args:?}: {}", said.trim());
            let last = said.trim().lines().last().unwrap_or("").trim_start_matches("mrs-install: ").to_string();
            Err(if last.is_empty() { "The installer stopped unexpectedly.".into() } else { last })
        }
    }
}

fn sh(cmd: &str, args: &[&str]) -> Result<(), String> {
    let o = Command::new(cmd).args(args).output().map_err(|e| format!("{cmd}: {e}"))?;
    if o.status.success() {
        return Ok(());
    }
    Err(format!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim()))
}

/// `dev` mounted on /mnt for as long as this lives.
struct Mounted;

impl Mounted {
    fn new(dev: &str, writable: bool) -> Result<Mounted, String> {
        let _ = Command::new("/sbin/umount").arg(MNT).stderr(Stdio::null()).status();
        if writable {
            // The drive's copy gets switched off, not shut down, like every appliance.
            if sh("/sbin/fsck_ffs", &["-p", &format!("/dev/r{dev}")]).is_err() {
                sh("/sbin/fsck_ffs", &["-y", &format!("/dev/r{dev}")])?;
            }
        }
        let how = if writable { "rw" } else { "ro" };
        sh("/sbin/mount", &["-t", "ffs", "-o", how, &format!("/dev/{dev}"), MNT])?;
        Ok(Mounted)
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        if let Err(e) = sh("/sbin/umount", &[MNT]) {
            log::warn!("[MRS 70] {e}");
        }
    }
}

fn part(rest: &str) -> Option<Part> {
    let mut w = rest.splitn(3, ' ');
    Some(Part { start: w.next()?.parse().ok()?, count: w.next()?.parse().ok()?, what: w.next()?.to_string() })
}

fn plan_line(d: &mut Drive, l: &str) {
    let (verb, rest) = l.split_once(' ').unwrap_or((l, ""));
    match verb {
        "keep" => d.keep.extend(part(rest)),
        "add" | "ours" => d.add.extend(part(rest)),
        "backup" => d.backup = rest.parse().unwrap_or(0),
        "undo" => d.undo = true,
        "installed" => d.installed = rest.split(' ').next().map(|dev| (dev.to_string(), String::new())),
        _ => {}
    }
}

/// `wd0: <APPLE SSD TS064E>` in the kernel's messages.
fn model(dmesg: &str, disk: &str) -> String {
    let tag = format!("{disk}: <");
    dmesg
        .lines()
        .find_map(|l| l.split_once(&tag).and_then(|(_, r)| r.split_once('>')))
        .map_or(String::new(), |(m, _)| m.trim().to_string())
}

fn look() -> Result<Vec<Drive>, String> {
    let mut drives = Vec::new();
    run(&["disks"], |l| {
        if let ["disk", name, n] = l.split(' ').collect::<Vec<_>>()[..] {
            drives.push(Drive { name: name.into(), sectors: n.parse().unwrap_or(0), ..Default::default() });
        }
    })?;
    let dmesg = sysinfo::run("dmesg", &[]).unwrap_or_default();
    for d in &mut drives {
        d.model = model(&dmesg, &d.name);
        let name = d.name.clone();
        d.error = run(&["plan", &name], |l| plan_line(d, l)).err();
        if let Some((dev, version)) = d.installed.as_mut() {
            match Mounted::new(dev, false) {
                Ok(_m) if Path::new(MNT).join("usr/local/bin/mrsd").exists() => {
                    *version = update::version(Path::new(MNT)).unwrap_or_default();
                }
                Ok(_) => d.installed = None, // some other NetBSD
                Err(e) => {
                    log::warn!("[MRS 70] {e}");
                }
            }
        }
    }
    Ok(drives)
}

fn sticks() -> Vec<(String, String)> {
    let mut v = Vec::new();
    let _ = run(&["sticks"], |l| {
        if let ["stick", root, disk] = l.split(' ').collect::<Vec<_>>()[..] {
            v.push((root.to_string(), disk.to_string()));
        }
    });
    v
}

impl Installer {
    /// Running from the stick: look at the Mac's drives.
    pub fn open() -> Installer {
        let i = Installer { shared: Arc::new(Mutex::new(Shared { stage: Stage::Looking, drives: vec![] })), sel: 0 };
        i.refresh();
        i
    }

    /// Running from the drive: offer the plugged-in stick's build.
    pub fn offer(s: Stick) -> Installer {
        Installer { shared: Arc::new(Mutex::new(Shared { stage: Stage::Offer(s), drives: vec![] })), sel: 0 }
    }

    fn refresh(&self) {
        lock(&self.shared).stage = Stage::Looking;
        let shared = Arc::clone(&self.shared);
        std::thread::spawn(move || {
            let r = look();
            let mut s = lock(&shared);
            match r {
                Ok(d) => {
                    s.drives = d;
                    s.stage = Stage::Drives;
                }
                Err(e) => s.stage = Stage::Failed(e),
            }
        });
    }

    fn stage(&self) -> Stage {
        lock(&self.shared).stage.clone()
    }

    /// Writing to a drive, or going down for the restart: nothing may interrupt this.
    pub fn working(&self) -> bool {
        matches!(self.stage(), Stage::Working { .. } | Stage::Restarting(_))
    }

    /// The offer is still only an offer, so it can go when the stick does.
    pub fn is_offer(&self) -> bool {
        matches!(self.stage(), Stage::Offer(_))
    }

    /// Returns true when the screen should close.
    pub fn key(&mut self, k: UiKey) -> bool {
        let (stage, drive, n) = {
            let s = lock(&self.shared);
            (s.stage.clone(), s.drives.get(self.sel).cloned(), s.drives.len())
        };
        let yes = matches!(k, UiKey::Char('y' | 'Y'));
        match stage {
            Stage::Working { .. } | Stage::Restarting(_) => false,
            Stage::Looking => k == UiKey::Esc,
            Stage::Failed(_) => {
                match k {
                    UiKey::Enter if on_usb() => self.refresh(),
                    UiKey::Enter | UiKey::Esc => return true,
                    _ => {}
                }
                false
            }
            Stage::Done(a) => {
                match k {
                    UiKey::Enter => {
                        log::info!("[MRS 70] restarting");
                        // This stays on the screen until the machine goes down, several seconds later.
                        lock(&self.shared).stage = match Command::new("/sbin/shutdown").args(["-r", "now"]).spawn() {
                            Ok(_) => Stage::Restarting(a),
                            Err(e) => Stage::Failed(format!("The restart did not start ({e}). Hold the power button instead.")),
                        };
                    }
                    UiKey::Esc => return true,
                    _ => {}
                }
                false
            }
            Stage::Offer(s) => {
                if k == UiKey::Enter {
                    self.update_from_stick(s);
                }
                k == UiKey::Esc
            }
            Stage::Confirm(a) => {
                match (yes, drive) {
                    (true, Some(d)) => self.start(a, d),
                    _ if matches!(k, UiKey::Esc | UiKey::Char('n' | 'N')) => lock(&self.shared).stage = Stage::Drives,
                    _ => {}
                }
                false
            }
            Stage::Drives => {
                let ask = |a| lock(&self.shared).stage = Stage::Confirm(a);
                match (k, drive) {
                    (UiKey::Esc, _) => return true,
                    (UiKey::Up, _) => self.sel = self.sel.saturating_sub(1),
                    (UiKey::Down, _) => self.sel = (self.sel + 1).min(n.saturating_sub(1)),
                    (UiKey::Enter, Some(d)) if d.installed.is_some() => ask(Action::Update),
                    (UiKey::Enter, Some(d)) if d.error.is_none() => ask(Action::Install),
                    (UiKey::Char('u' | 'U'), Some(d)) if d.undo => ask(Action::Undo),
                    _ => {}
                }
                false
            }
        }
    }

    fn work(&self, action: Action, job: impl FnOnce(&dyn Fn(u64, u64, &str)) -> Result<(), String> + Send + 'static) {
        lock(&self.shared).stage = Stage::Working { action, done: 0, total: 1, what: "Getting ready".into() };
        log::info!("[MRS 70] {action:?} started");
        let shared = Arc::clone(&self.shared);
        std::thread::spawn(move || {
            let r = job(&|done, total, what| {
                lock(&shared).stage = Stage::Working { action, done, total, what: what.into() };
            });
            log::info!("[MRS 70] {action:?}: {}", r.as_ref().err().map_or("done", |e| e));
            lock(&shared).stage = match r {
                Ok(()) => Stage::Done(action),
                Err(e) => Stage::Failed(e),
            };
        });
    }

    fn start(&self, action: Action, d: Drive) {
        self.work(action, move |progress| {
            let verb = match action {
                Action::Install => "install",
                Action::Undo => "undo",
                Action::Update => {
                    let (dev, _) = d.installed.clone().ok_or("MacRemoteScreen is not on this drive.")?;
                    let (_, stick) = sticks().into_iter().next().ok_or("The USB stick is gone.")?;
                    let _m = Mounted::new(&dev, true)?;
                    return update_system(Path::new("/"), Path::new(MNT), &d.name, &stick, progress);
                }
            };
            run(&[verb, &d.name], |l| progress_line(l, 0, progress))
        });
    }

    fn update_from_stick(&self, s: Stick) {
        self.work(Action::Update, move |progress| {
            let root = root_disk().ok_or("Cannot tell which drive this system runs from.")?;
            let _m = Mounted::new(&s.root, false)?;
            update_system(Path::new(MNT), Path::new("/"), &root, &s.disk, progress)
        });
    }
}

fn progress_line(l: &str, floor: u64, progress: &dyn Fn(u64, u64, &str)) {
    let mut w = l.splitn(4, ' ');
    if w.next() != Some("progress") {
        return;
    }
    let mut n = || w.next().and_then(|v| v.parse::<u64>().ok());
    if let (Some(done), Some(total)) = (n(), n()) {
        // `floor` percent were done before the tool started.
        let total = total.max(1);
        progress(floor * total + done * (100 - floor), total * 100, w.next().unwrap_or(""));
    }
}

/// Files first, then the boot volume: the loader and (on GPT) the kernel it holds.
fn update_system(src: &Path, dst: &Path, disk: &str, stick: &str, progress: &dyn Fn(u64, u64, &str)) -> Result<(), String> {
    let n = update::update_tree(src, dst, |d, t| progress(d * 80, t.max(1) * 100, "Updating MacRemoteScreen"))
        .map_err(|e| format!("The update stopped: {e}. What is installed still works; try again."))?;
    log::info!("[MRS 70] {n} file(s) updated");
    sh("/bin/sync", &[])?;
    let esp = src.join(ESP_IMAGE);
    run(&["bootfiles", disk, stick, &esp.to_string_lossy()], |l| progress_line(l, 80, progress))
}

/// The disk the running root is on: "wd0" from `wd0`, or the parent of its wedge.
fn root_disk() -> Option<String> {
    let dev = sysinfo::run("sysctl", &["-n", "kern.root_device"])?.trim().to_string();
    if !dev.starts_with("dk") {
        return Some(dev);
    }
    // dk1 at wd0: "mrs-root", ...
    let dmesg = sysinfo::run("dmesg", &[])?;
    wedge_parent(&dmesg, &dev)
}

fn wedge_parent(dmesg: &str, dev: &str) -> Option<String> {
    let tag = format!("{dev} at ");
    let rest = dmesg.lines().find_map(|l| l.split_once(&tag).map(|(_, r)| r))?;
    Some(rest.split([':', ' ']).next()?.to_string())
}

/// Notices an MRS stick being plugged into a Mac that runs from its own drive.
pub struct StickWatch(Arc<Mutex<Option<Stick>>>);

impl StickWatch {
    pub fn start() -> StickWatch {
        let found = Arc::new(Mutex::new(None));
        if cfg!(target_os = "netbsd") && !on_usb() && Path::new(&tool()).exists() {
            let f = Arc::clone(&found);
            std::thread::spawn(move || {
                let mut seen = String::new();
                loop {
                    std::thread::sleep(Duration::from_secs(3));
                    crate::source::remote::wait_while_streaming();
                    let disks = sysinfo::run("sysctl", &["-n", "hw.disknames"]).unwrap_or_default();
                    if disks == seen {
                        continue;
                    }
                    // The wedges come a moment after the disk; the next change of the list is them.
                    seen = disks;
                    let s = sticks().into_iter().next().map(|(root, disk)| {
                        let version = Mounted::new(&root, false)
                            .ok()
                            .and_then(|_m| update::version(Path::new(MNT)))
                            .unwrap_or_default();
                        Stick { root, disk, version }
                    });
                    if let Some(s) = &s {
                        log::info!("[MRS 71] stick {} with build {:?}, running {:?}", s.disk, s.version, own_version());
                    }
                    *f.lock().unwrap_or_else(|p| p.into_inner()) = s;
                }
            });
        }
        StickWatch(found)
    }

    /// The plugged-in stick, if its build is not the one running.
    pub fn other_build(&self) -> Option<Stick> {
        let s = self.0.lock().unwrap_or_else(|p| p.into_inner()).clone();
        s.filter(|s| !s.version.is_empty() && s.version != own_version())
    }
}

/// The running build's stamp.
pub fn own_version() -> String {
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(|| update::version(Path::new("/")).unwrap_or_default()).clone()
}

fn build(v: &str) -> &str {
    if v.is_empty() { "an older build" } else { v }
}

fn size(sectors: u64) -> String {
    let mb = sectors * 512 / 1_000_000;
    if mb >= 9_950 {
        format!("{} GB", (mb + 500) / 1000)
    } else if mb >= 1000 {
        format!("{:.1} GB", mb as f64 / 1000.0)
    } else {
        format!("{mb} MB")
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Seg {
    count: u64,
    label: String,
    kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Theirs(usize),
    Ours,
    Free,
}

/// The drive from left to right, as the picture shows it.
fn segments(d: &Drive) -> Vec<Seg> {
    let ours = "MacRemoteScreen";
    let mut all: Vec<(u64, u64, String, Kind)> = d
        .keep
        .iter()
        .enumerate()
        .map(|(i, p)| (p.start, p.count, p.what.clone(), Kind::Theirs(i % THEIRS.len())))
        .collect();
    if let (Some(a), Some(b)) = (d.add.first(), d.add.last()) {
        all.push((a.start, b.start + b.count - a.start, ours.into(), Kind::Ours));
    }
    all.sort_by_key(|p| p.0);
    let mut out = Vec::new();
    let mut at = 0;
    let gap = |from: u64, to: u64, out: &mut Vec<Seg>| {
        if to > from + 131_072 {
            out.push(Seg { count: to - from, label: "unused".into(), kind: Kind::Free });
        }
    };
    for (start, count, label, kind) in all {
        gap(at, start, &mut out);
        out.push(Seg { count, label, kind });
        at = start + count;
    }
    gap(at, d.sectors, &mut out);
    out
}

/// Widths that add up to `w`, in proportion, but none too thin to see.
fn widths(segs: &[Seg], w: i32) -> Vec<i32> {
    let least = (w / 24).max(1);
    let total: u64 = segs.iter().map(|s| s.count).sum::<u64>().max(1);
    let mut v: Vec<i32> = segs.iter().map(|s| ((s.count as f64 / total as f64 * w as f64) as i32).max(least)).collect();
    let over = v.iter().sum::<i32>() - w;
    if let Some(big) = v.iter_mut().max() {
        *big = (*big - over).max(least);
    }
    v
}

fn wrap(s: &str, scale: usize, w: i32) -> Vec<String> {
    let mut out = vec![String::new()];
    for word in s.split(' ') {
        let line = out.last_mut().unwrap();
        let longer = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if !line.is_empty() && Canvas::text_width(&longer, scale) as i32 > w {
            out.push(word.to_string());
        } else {
            *line = longer;
        }
    }
    out
}

struct Page<'a> {
    cv: &'a mut Canvas,
    x: i32,
    y: i32,
    w: i32,
    u: usize,
}

impl Page<'_> {
    fn gap(&mut self, n: i32) {
        self.y += n * self.u as i32;
    }

    fn title(&mut self, s: &str) {
        self.cv.text(self.x, self.y, s, self.u * 2, SEL);
        self.gap(28);
    }

    fn para(&mut self, s: &str, c: Color) {
        for l in wrap(s, self.u, self.w) {
            self.cv.text(self.x, self.y, &l, self.u, c);
            self.gap(12);
        }
        self.gap(4);
    }

    /// `[Enter]  Install`
    fn button(&mut self, keys: &[&str], what: &str, c: Color) {
        let u = self.u as i32;
        keycap::draw_keys(self.cv, self.x, self.y - 3 * u, self.u, keys, (c == OURS).then_some(c));
        self.cv.text(self.x + keycap::keys_width(keys, self.u) + 8 * u, self.y - u / 2, what, self.u, c);
        self.gap(20);
    }

    fn drive(&mut self, d: &Drive, selected: bool) {
        let u = self.u as i32;
        let name = if d.model.is_empty() { String::new() } else { format!("   {}", d.model) };
        let head = format!("This Mac's drive, {}{name}", size(d.sectors));
        self.cv.text(self.x, self.y, &head, self.u, if selected { SEL } else { DIM });
        self.gap(14);
        let segs = segments(d);
        let h = 26 * u;
        let mut x = self.x;
        for (s, w) in segs.iter().zip(widths(&segs, self.w)) {
            match s.kind {
                Kind::Free => self.cv.outline(x, self.y, w - u, h, 1, FAINT),
                Kind::Ours => self.cv.fill(x, self.y, w - u, h, OURS),
                Kind::Theirs(i) => self.cv.fill(x, self.y, w - u, h, if selected { THEIRS[i] } else { dim(THEIRS[i], 60) }),
            }
            x += w;
        }
        self.gap(26 + 8);
        for s in &segs {
            let c = match s.kind {
                Kind::Free => FAINT,
                Kind::Ours => OURS,
                Kind::Theirs(i) => THEIRS[i],
            };
            self.cv.fill(self.x, self.y, 7 * u, 7 * u, c);
            let note = match s.kind {
                Kind::Theirs(_) => "stays as it is",
                Kind::Ours if d.installed.is_some() => "installed",
                Kind::Ours => "new",
                Kind::Free => "",
            };
            let own = if s.kind == Kind::Ours { OURS } else { FG };
            self.cv.text(self.x + 14 * u, self.y, &s.label, self.u, own);
            self.cv.text(self.x + 150 * u, self.y, &size(s.count), self.u, FG);
            self.cv.text(self.x + 200 * u, self.y, note, self.u, if s.kind == Kind::Ours { OURS } else { DIM });
            self.gap(12);
        }
        self.gap(8);
    }
}

impl Installer {
    pub fn redraw_interval(&self) -> Duration {
        Duration::from_millis(if matches!(self.stage(), Stage::Working { .. } | Stage::Looking) { 200 } else { 500 })
    }

    pub fn render(&self, cv: &mut Canvas, _now: Instant) {
        let (stage, drives) = {
            let s = lock(&self.shared);
            (s.stage.clone(), s.drives.clone())
        };
        cv.clear(BLACK);
        let u = (cv.h / 384).max(1);
        let w = (cv.w as i32 * 3 / 4).min(460 * u as i32).max(cv.w as i32 / 2);
        let (x, y) = ((cv.w as i32 - w) / 2, cv.h as i32 / 10);
        let mut p = Page { cv, x, y, w, u };
        let drive = drives.get(self.sel);
        match stage {
            Stage::Looking => {
                p.title("Install on this Mac");
                p.para("Looking at the drive...", FG);
            }
            Stage::Drives => self.drives_page(&mut p, &drives, drive),
            Stage::Confirm(a) => {
                let (title, text, go) = match a {
                    Action::Install => ("Ready to install", "MacRemoteScreen goes into the unused space, next to what is \
                        already on the drive. Everything that gets overwritten is first copied to the USB stick, so this \
                        can be undone from here later. The backup covers that space and the drive's layout, not your files.",
                        "Install now"),
                    Action::Update => ("Ready to update", "The MacRemoteScreen on this drive becomes the one on the USB stick. \
                        Its WiFi and other settings stay. Nothing else on the drive is touched.", "Update now"),
                    Action::Undo => ("Remove MacRemoteScreen", "This puts back what was there before the install, from the \
                        backup on this USB stick. WiFi and other settings of the installed copy are lost. Your other system \
                        is not touched.", "Remove now"),
                };
                p.title(title);
                if let Some(d) = drive {
                    p.drive(d, true);
                }
                p.para(text, FG);
                p.gap(8);
                p.button(&["Y"], go, OURS);
                p.button(&["Esc"], "Go back", DIM);
            }
            Stage::Offer(s) => {
                p.title("Update from the USB stick");
                p.para("The USB stick has another build of MacRemoteScreen than this Mac.", FG);
                p.gap(4);
                p.para(&format!("On this Mac:   {}", build(&own_version())), FG);
                p.para(&format!("On the stick:   {}{}", s.version, if s.version < own_version() { "   (older)" } else { "" }), OURS);
                p.gap(4);
                p.para("WiFi and other settings stay. Nothing else on the drive is touched.", DIM);
                p.gap(8);
                p.button(&["Enter"], "Update now", OURS);
                p.button(&["Esc"], "Not now", DIM);
            }
            Stage::Working { action, done, total, what } => {
                p.title(match action {
                    Action::Install => "Installing",
                    Action::Update => "Updating",
                    Action::Undo => "Removing MacRemoteScreen",
                });
                p.para(&format!("{what}..."), FG);
                p.gap(4);
                let share = done as f64 / total.max(1) as f64;
                let (h, un) = (18 * u as i32, u as i32);
                p.cv.outline(x, p.y, w, h, un, DIM);
                p.cv.fill(x + 2 * un, p.y + 2 * un, ((w - 4 * un) as f64 * share.min(1.0)) as i32, h - 4 * un, OURS);
                p.gap(28);
                p.para(&format!("{:.0}%", share * 100.0), SEL);
                p.gap(8);
                p.para("Leave the USB stick in and the Mac switched on.", WARN);
            }
            Stage::Done(a) => {
                p.title(match a {
                    Action::Install => "Installed",
                    Action::Update => "Updated",
                    Action::Undo => "Removed",
                });
                match a {
                    Action::Install => {
                        p.para("1.  Press Enter to restart.", FG);
                        p.para("2.  When the screen goes dark, pull out the USB stick and hold the Option key.", FG);
                        p.para("3.  Choose \"EFI Boot\". To start it every time, hold Control while you press Enter there.", FG);
                    }
                    Action::Update => p.para("Restart to use the new build. Pull out the USB stick when the screen goes dark.", FG),
                    Action::Undo => p.para("The drive is as it was before the install.", FG),
                }
                p.gap(8);
                p.button(&["Enter"], "Restart", SEL);
                p.button(&["Esc"], "Close", DIM);
            }
            Stage::Restarting(a) => {
                p.title("Restarting...");
                p.para("This takes a few seconds.", FG);
                p.gap(4);
                match a {
                    Action::Install => p.para("When the screen goes dark, pull out the USB stick and hold the Option key. \
                        Then choose \"EFI Boot\".", OURS),
                    _ => p.para("When the screen goes dark, pull out the USB stick.", OURS),
                }
            }
            Stage::Failed(e) => {
                p.title("That did not work");
                p.para(&e, WARN);
                p.gap(8);
                if on_usb() {
                    p.button(&["Enter"], "Look again", SEL);
                }
                p.button(&["Esc"], "Close", DIM);
            }
        }
    }

    fn drives_page(&self, p: &mut Page, drives: &[Drive], drive: Option<&Drive>) {
        let Some(d) = drive else {
            p.title("Install on this Mac");
            p.para("No drive was found that MacRemoteScreen can be installed on.", WARN);
            p.button(&["Esc"], "Close", DIM);
            return;
        };
        p.title(if d.installed.is_some() { "MacRemoteScreen is on this Mac" } else { "Install on this Mac" });
        for (i, d) in drives.iter().enumerate() {
            p.drive(d, i == self.sel);
        }
        match (&d.installed, &d.error) {
            (Some((_, v)), _) => {
                p.para(&format!("On the drive:   {}", build(v)), FG);
                p.para(&format!("On the stick:   {}", build(&own_version())), OURS);
                p.gap(4);
                p.button(&["Enter"], if *v == own_version() && !v.is_empty() { "Update anyway (same build)" } else { "Update" }, OURS);
            }
            (None, Some(e)) => p.para(e, WARN),
            (None, None) => {
                p.para("Then this Mac can start MacRemoteScreen without the USB stick.", FG);
                p.gap(4);
                p.button(&["Enter"], "Install", OURS);
            }
        }
        if d.undo {
            p.button(&["U"], "Remove it again (backup is on this stick)", FG);
        }
        if drives.len() > 1 {
            p.button(&["up", "down"], "Choose the other drive", DIM);
        }
        p.button(&["Esc"], "Close", DIM);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn air() -> Drive {
        let mut d = Drive { name: "wd0".into(), sectors: 118489088, model: "APPLE SSD TS064E".into(), ..Default::default() };
        for l in ["map MBR", "keep 2048 1998848 Linux, startup files", "keep 2002944 114388992 Linux, encrypted",
            "add 116391936 49152 EFI volume", "add 116441088 229376 mrs-root", "backup 278544"] {
            plan_line(&mut d, l);
        }
        d
    }

    fn at(stage: Stage, drives: Vec<Drive>) -> Installer {
        Installer { shared: Arc::new(Mutex::new(Shared { stage, drives })), sel: 0 }
    }

    fn shot(i: &Installer, name: &str) {
        for (w, h) in [(1366, 768), (1024, 768), (800, 600), (1920, 1200)] {
            let mut cv = Canvas::new(w, h);
            i.render(&mut cv, Instant::now());
            assert!(cv.px.iter().any(|&b| b != 0));
            // Nothing runs off the bottom.
            assert!(cv.px[(h - 4) * w * 4..].chunks(4).all(|p| p[..3] == [0, 0, 0]), "{name} {w}x{h}");
            if let Ok(dir) = std::env::var("MRS_DUMP_DIR") {
                std::fs::write(format!("{dir}/{name}-{w}.png"), crate::display::snapshot::encode_png_bgra(&cv.px, w, h)).unwrap();
            }
        }
    }

    #[test]
    fn the_picture_has_everything_in_order() {
        let s = segments(&air());
        let labels: Vec<_> = s.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["Linux, startup files", "Linux, encrypted", "MacRemoteScreen", "unused"]);
        let w = widths(&s, 900);
        assert_eq!(w.iter().sum::<i32>(), 900);
        assert!(w.iter().all(|&w| w >= 37), "{w:?}");
        assert_eq!((size(118489088).as_str(), size(1998848).as_str(), size(278528).as_str()), ("61 GB", "1.0 GB", "142 MB"));
    }

    #[test]
    fn nothing_starts_without_two_keys() {
        let mut i = at(Stage::Drives, vec![air()]);
        assert!(!i.key(UiKey::Char('y')));
        assert_eq!(i.stage(), Stage::Drives);
        i.key(UiKey::Enter);
        assert_eq!(i.stage(), Stage::Confirm(Action::Install));
        i.key(UiKey::Enter); // leaning on Enter is not a yes
        assert_eq!(i.stage(), Stage::Confirm(Action::Install));
        i.key(UiKey::Esc);
        assert_eq!(i.stage(), Stage::Drives);
        assert!(i.key(UiKey::Esc));
        // A drive that cannot take it: Enter does nothing. An installed one: update, never install.
        let mut i = at(Stage::Drives, vec![Drive { error: Some("no space".into()), ..air() }]);
        i.key(UiKey::Enter);
        assert_eq!(i.stage(), Stage::Drives);
        let on = Drive { error: Some("already".into()), installed: Some(("wd0a".into(), String::new())), ..air() };
        let mut i = at(Stage::Drives, vec![on]);
        i.key(UiKey::Char('u'));
        assert_eq!(i.stage(), Stage::Drives, "no backup, no undo");
        i.key(UiKey::Enter);
        assert_eq!(i.stage(), Stage::Confirm(Action::Update));
        // Busy: no key gets through.
        let mut i = at(Stage::Working { action: Action::Install, done: 1, total: 2, what: String::new() }, vec![]);
        assert!(!i.key(UiKey::Esc) && i.working());
    }

    #[test]
    fn reads_the_tool_and_the_kernel_messages() {
        let d = air();
        assert_eq!((d.keep.len(), d.add.len(), d.backup, d.undo), (2, 2, 278544, false));
        let got = std::cell::RefCell::new(vec![]);
        let p = |d: u64, t: u64, w: &str| got.borrow_mut().push((d * 100 / t, w.to_string()));
        progress_line("progress 50 200 Copying MacRemoteScreen", 0, &p);
        progress_line("progress 100 200 Updating the startup files", 80, &p);
        progress_line("done", 0, &p);
        assert_eq!(*got.borrow(), [(25, "Copying MacRemoteScreen".into()), (90, "Updating the startup files".into())]);
        let dm = "[ 1.0] wd0 at atabus0 drive 0\n[ 1.0] wd0: <APPLE SSD TS064E>\n[ 1.1] dk4 at wd0: \"mrs-root\", 1 blocks at 2, type: ffs\n";
        assert_eq!(model(dm, "wd0"), "APPLE SSD TS064E");
        assert_eq!(wedge_parent(dm, "dk4").as_deref(), Some("wd0"));
    }

    #[test]
    fn every_page_fits() {
        let undo = Drive { undo: true, error: Some("x".into()),
            installed: Some(("wd0a".into(), "2026-12-22 15:22 50c4873+".into())), ..air() };
        let full = Drive { add: vec![], error: Some("There is not enough unused space on this drive. Make its system \
            smaller by about 1 GB, leave that space empty, then come back.".into()), ..air() };
        shot(&at(Stage::Looking, vec![]), "looking");
        shot(&at(Stage::Drives, vec![air()]), "drives");
        shot(&at(Stage::Drives, vec![undo.clone()]), "installed");
        shot(&at(Stage::Drives, vec![full, undo.clone()]), "two");
        shot(&at(Stage::Drives, vec![]), "none");
        for a in [Action::Install, Action::Update, Action::Undo] {
            shot(&at(Stage::Confirm(a), vec![if a == Action::Install { air() } else { undo.clone() }]), &format!("confirm-{a:?}"));
            shot(&at(Stage::Done(a), vec![]), &format!("done-{a:?}"));
            shot(&at(Stage::Restarting(a), vec![]), &format!("restarting-{a:?}"));
        }
        shot(&at(Stage::Offer(Stick { root: "dk1".into(), disk: "sd0".into(), version: "2026-12-23 09:10 abcdef0".into() }), vec![]), "offer");
        shot(&at(Stage::Working { action: Action::Install, done: 3, total: 7, what: "Saving a backup to the USB stick".into() }, vec![]), "working");
        shot(&at(Stage::Failed("The USB stick did not store the backup correctly. Try another stick.".into()), vec![]), "failed");
    }
}
