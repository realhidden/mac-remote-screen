//! Tailscale control for the standby screen, the way `wifi.rs` does WiFi: a worker thread owns the
//! slow work (starting `tailscaled`, `tailscale up`, polling `tailscale status --json`), the UI
//! reads a snapshot and sends commands.
//!
//! The daemon runs in userspace-networking mode (no tun device needed). Its state lives in
//! `/var/lib/tailscale` on the stick's writable root, so a login survives reboots, and an
//! `enabled` marker file there makes `rc` start the daemon at boot. When the node is up, port
//! 4920 (this appliance's push port) is exposed on the tailnet with `tailscale serve`, so the
//! Mac can reach the screen from anywhere by its Tailscale address.

use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TsState {
    /// No `tailscaled` in this image.
    #[default]
    NotInstalled,
    /// Installed, not switched on.
    Off,
    /// Switched on, daemon not answering yet.
    Starting,
    NeedsLogin,
    Running,
}

#[derive(Debug, Clone, Default)]
pub struct TsSnapshot {
    pub state: TsState,
    /// First Tailscale address, when running.
    pub ip: Option<String>,
    /// The name this node has on the tailnet.
    pub host: String,
    /// "visit this address to log in", while waiting for a link login.
    pub login_url: Option<String>,
    pub error: Option<String>,
    /// A command is in progress.
    pub busy: bool,
}

pub trait TsBackend: Send {
    fn installed(&self) -> bool;
    fn enabled(&self) -> bool;
    fn status(&mut self) -> TsSnapshot;
    fn enable(&mut self, host: &str) -> Result<(), String>;
    fn disable(&mut self) -> Result<(), String>;
    /// With a key: log in and wait. Without: start a link login (the URL shows up in status).
    fn login(&mut self, key: Option<&str>, host: &str) -> Result<(), String>;
    fn logout(&mut self) -> Result<(), String>;
}

enum Cmd {
    Enable { host: String },
    Disable,
    Login { key: Option<String>, host: String },
    Logout,
}

pub struct Ts {
    shared: Arc<Mutex<TsSnapshot>>,
    tx: Sender<Cmd>,
}

const STATUS_EVERY: Duration = Duration::from_secs(3);

fn lock(m: &Mutex<TsSnapshot>) -> std::sync::MutexGuard<'_, TsSnapshot> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Ts {
    pub fn start(mut backend: Box<dyn TsBackend>) -> Ts {
        let shared = Arc::new(Mutex::new(TsSnapshot::default()));
        let (tx, rx): (Sender<Cmd>, Receiver<Cmd>) = channel();
        let s = Arc::clone(&shared);
        std::thread::spawn(move || {
            *lock(&s) = backend.status();
            let mut next = Instant::now() + STATUS_EVERY;
            loop {
                match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
                    Ok(cmd) => {
                        lock(&s).busy = true;
                        let r = match cmd {
                            Cmd::Enable { host } => backend.enable(&host),
                            Cmd::Disable => backend.disable(),
                            Cmd::Login { key, host } => backend.login(key.as_deref(), &host),
                            Cmd::Logout => backend.logout(),
                        };
                        let mut snap = backend.status();
                        snap.error = r.err();
                        *lock(&s) = snap;
                        next = Instant::now() + STATUS_EVERY;
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        crate::source::remote::wait_while_streaming();
                        let mut snap = backend.status();
                        let mut g = lock(&s);
                        if snap.error.is_none() {
                            snap.error = g.error.take();
                        }
                        *g = snap;
                        next = Instant::now() + STATUS_EVERY;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        Ts { shared, tx }
    }

    pub fn snapshot(&self) -> TsSnapshot {
        lock(&self.shared).clone()
    }
    pub fn enable(&self, host: &str) {
        let _ = self.tx.send(Cmd::Enable { host: host.to_string() });
    }
    pub fn disable(&self) {
        let _ = self.tx.send(Cmd::Disable);
    }
    pub fn login(&self, key: Option<&str>, host: &str) {
        let _ = self.tx.send(Cmd::Login { key: key.map(str::to_string), host: host.to_string() });
    }
    pub fn logout(&self) {
        let _ = self.tx.send(Cmd::Logout);
    }
}

pub fn default_backend() -> Box<dyn TsBackend> {
    if std::env::var("MRS_TS_MOCK").map(|v| v == "1").unwrap_or(false) {
        return Box::new(Mock::new());
    }
    #[cfg(target_os = "netbsd")]
    return Box::new(Real::new());
    #[cfg(not(target_os = "netbsd"))]
    return Box::new(Mock::new());
}

/// A string value `"key":"value"` out of tailscale's JSON (no JSON library in this client).
pub fn json_str(json: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let i = json.find(&pat)? + pat.len();
    let rest = json[i..].trim_start().strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].replace("\\/", "/"))
}

/// First element of `"key": ["a", ...]`.
pub fn json_first_in_array(json: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let i = json.find(&pat)? + pat.len();
    let rest = json[i..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('[')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    Some(rest[..rest.find('"')?].to_string())
}

/// `tailscale status --json` -> snapshot fields.
pub fn parse_status(json: &str) -> TsSnapshot {
    let backend = json_str(json, "BackendState").unwrap_or_default();
    let state = match backend.as_str() {
        "Running" => TsState::Running,
        "NeedsLogin" | "NeedsMachineAuth" => TsState::NeedsLogin,
        "Starting" => TsState::Starting,
        // "Stopped": logged in but switched off with `tailscale down`
        "Stopped" => TsState::Off,
        _ => TsState::Starting,
    };
    let url = json_str(json, "AuthURL").filter(|u| !u.is_empty());
    // Self's addresses come after the top-level "TailscaleIPs" (which is the same list).
    let ip = json_first_in_array(json, "TailscaleIPs");
    TsSnapshot {
        state,
        ip: if state == TsState::Running { ip } else { None },
        host: json_str(json, "HostName").unwrap_or_default(),
        login_url: if state == TsState::NeedsLogin { url } else { None },
        error: None,
        busy: false,
    }
}

// ---------------------------------------------------------------------------
// Real backend.
// ---------------------------------------------------------------------------

#[cfg(target_os = "netbsd")]
pub struct Real {
    served: bool,
}

#[cfg(target_os = "netbsd")]
impl Real {
    const DAEMON: &'static str = "/usr/local/bin/tailscaled";
    const CLI: &'static str = "/usr/local/bin/tailscale";
    const SOCK: &'static str = "/var/run/tailscaled.sock";
    const DIR: &'static str = "/var/lib/tailscale";
    const MARKER: &'static str = "/var/lib/tailscale/enabled";
    const LOG: &'static str = "/var/log/tailscaled.log";
    /// The port mrsd waits to be pushed to, exposed on the tailnet.
    const PUSH_PORT: &'static str = "4920";

    pub fn new() -> Self {
        Real { served: false }
    }

    fn cli(&self, args: &[&str]) -> Result<String, String> {
        let out = std::process::Command::new(Self::CLI)
            .arg("--socket")
            .arg(Self::SOCK)
            .args(args)
            .output()
            .map_err(|e| format!("tailscale: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
        if out.status.success() {
            Ok(text)
        } else {
            Err(text.lines().last().unwrap_or("tailscale failed").trim().to_string())
        }
    }

    fn daemon_answers(&self) -> bool {
        std::path::Path::new(Self::SOCK).exists() && self.cli(&["status", "--json"]).is_ok()
    }

    fn spawn_daemon(&self) -> Result<(), String> {
        use std::os::unix::process::CommandExt;
        let _ = std::fs::create_dir_all(Self::DIR);
        let log = std::fs::OpenOptions::new().create(true).append(true).open(Self::LOG).ok();
        let mut cmd = std::process::Command::new(Self::DAEMON);
        cmd.args([
            "--tun=userspace-networking",
            &format!("--state={}/tailscaled.state", Self::DIR),
            &format!("--socket={}", Self::SOCK),
        ]);
        if let Some(l) = log {
            if let Ok(l2) = l.try_clone() {
                cmd.stdout(l).stderr(l2);
            }
        }
        // Its own session, so it outlives anything that happens to mrsd.
        unsafe {
            cmd.pre_exec(|| {
                extern "C" {
                    fn setsid() -> i32;
                }
                setsid();
                Ok(())
            });
        }
        cmd.spawn().map(|_| ()).map_err(|e| format!("cannot start tailscaled: {e}"))
    }

    fn serve_push_port(&mut self) {
        if self.served {
            return;
        }
        let target = format!("tcp://127.0.0.1:{}", Self::PUSH_PORT);
        self.served = self.cli(&["serve", "--bg", &format!("--tcp={}", Self::PUSH_PORT), &target]).is_ok();
    }
}

#[cfg(target_os = "netbsd")]
impl TsBackend for Real {
    fn installed(&self) -> bool {
        std::path::Path::new(Self::DAEMON).exists()
    }

    fn enabled(&self) -> bool {
        std::path::Path::new(Self::MARKER).exists()
    }

    fn status(&mut self) -> TsSnapshot {
        if !self.installed() {
            return TsSnapshot { state: TsState::NotInstalled, ..Default::default() };
        }
        if !self.enabled() {
            return TsSnapshot { state: TsState::Off, ..Default::default() };
        }
        match self.cli(&["status", "--json"]) {
            Ok(json) => {
                let snap = parse_status(&json);
                if snap.state == TsState::Running {
                    self.serve_push_port();
                } else {
                    self.served = false;
                }
                snap
            }
            Err(_) => TsSnapshot { state: TsState::Starting, ..Default::default() },
        }
    }

    fn enable(&mut self, host: &str) -> Result<(), String> {
        std::fs::create_dir_all(Self::DIR).map_err(|e| format!("{}: {e}", Self::DIR))?;
        std::fs::write(Self::MARKER, b"1\n").map_err(|e| format!("{}: {e}", Self::MARKER))?;
        if !self.daemon_answers() {
            self.spawn_daemon()?;
            for _ in 0..40 {
                if self.daemon_answers() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        // A node that was logged in before comes back on its own; `up` asks for that and, if a login is
        // needed instead, starts a link login whose URL status will show. It names every option
        // `login` sets, or the real `tailscale` refuses.
        let hostname = format!("--hostname={host}");
        let _ = self.cli(&["up", &hostname, "--accept-dns=false", "--accept-routes=false", "--timeout=1s"]);
        Ok(())
    }

    fn disable(&mut self) -> Result<(), String> {
        let _ = std::fs::remove_file(Self::MARKER);
        let _ = self.cli(&["down"]);
        let _ = std::process::Command::new("pkill").args(["-f", "^/usr/local/bin/tailscaled"]).status();
        self.served = false;
        Ok(())
    }

    fn login(&mut self, key: Option<&str>, host: &str) -> Result<(), String> {
        if !self.daemon_answers() {
            self.enable(host)?;
        }
        let hostname = format!("--hostname={host}");
        let mut args = vec!["up", &hostname, "--accept-dns=false", "--accept-routes=false"];
        let auth;
        match key {
            Some(k) => {
                auth = format!("--auth-key={k}");
                args.push(&auth);
                args.push("--timeout=60s");
                self.cli(&args).map(|_| ())
            }
            None => {
                // Link login: `up` blocks until the user has visited the URL; leave it running
                // in the background and let status report the AuthURL.
                std::process::Command::new(Self::CLI)
                    .arg("--socket")
                    .arg(Self::SOCK)
                    .args(&args)
                    .args(["--timeout=600s"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .map(|_| ())
                    .map_err(|e| format!("tailscale: {e}"))
            }
        }
    }

    fn logout(&mut self) -> Result<(), String> {
        self.served = false;
        self.cli(&["logout"]).map(|_| ())
    }
}

// ---------------------------------------------------------------------------
// Mock backend (host runs, tests).
// ---------------------------------------------------------------------------

pub struct Mock {
    enabled: bool,
    logged_in: bool,
    pending_url: bool,
    key_ok_at: Option<Instant>,
}

impl Mock {
    pub fn new() -> Self {
        Mock { enabled: false, logged_in: false, pending_url: false, key_ok_at: None }
    }
}

impl TsBackend for Mock {
    fn installed(&self) -> bool {
        true
    }
    fn enabled(&self) -> bool {
        self.enabled
    }
    fn status(&mut self) -> TsSnapshot {
        if let Some(at) = self.key_ok_at {
            if Instant::now() >= at {
                self.key_ok_at = None;
                self.logged_in = true;
            }
        }
        if !self.enabled {
            return TsSnapshot { state: TsState::Off, ..Default::default() };
        }
        if self.logged_in {
            return TsSnapshot {
                state: TsState::Running,
                ip: Some("100.101.102.103".into()),
                host: "green-leopard".into(),
                ..Default::default()
            };
        }
        TsSnapshot {
            state: TsState::NeedsLogin,
            login_url: self.pending_url.then(|| "https://login.tailscale.com/a/0123456789".to_string()),
            ..Default::default()
        }
    }
    fn enable(&mut self, _host: &str) -> Result<(), String> {
        self.enabled = true;
        Ok(())
    }
    fn disable(&mut self) -> Result<(), String> {
        self.enabled = false;
        Ok(())
    }
    fn login(&mut self, key: Option<&str>, _host: &str) -> Result<(), String> {
        match key {
            Some(k) if !k.starts_with("tskey-") => Err("invalid key: unable to validate API key".into()),
            Some(_) => {
                self.key_ok_at = Some(Instant::now() + Duration::from_millis(300));
                Ok(())
            }
            None => {
                self.pending_url = true;
                Ok(())
            }
        }
    }
    fn logout(&mut self) -> Result<(), String> {
        self.logged_in = false;
        self.pending_url = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_json_is_read_without_a_json_library() {
        let running = r#"{"Version":"1.2","BackendState":"Running","AuthURL":"","TailscaleIPs":["100.64.0.7","fd7a::7"],"Self":{"HostName":"green-leopard","Online":true}}"#;
        let s = parse_status(running);
        assert_eq!(s.state, TsState::Running);
        assert_eq!(s.ip.as_deref(), Some("100.64.0.7"));
        assert_eq!(s.host, "green-leopard");
        assert_eq!(s.login_url, None);

        let login = r#"{"BackendState":"NeedsLogin","AuthURL":"https:\/\/login.tailscale.com\/a\/abc123","TailscaleIPs":null}"#;
        let s = parse_status(login);
        assert_eq!(s.state, TsState::NeedsLogin);
        assert_eq!(s.login_url.as_deref(), Some("https://login.tailscale.com/a/abc123"));
        assert_eq!(s.ip, None);
        assert_eq!(parse_status(r#"{"BackendState":"Stopped"}"#).state, TsState::Off);
    }

    fn wait_for(ts: &Ts, f: impl Fn(&TsSnapshot) -> bool) -> TsSnapshot {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let s = ts.snapshot();
            if f(&s) || Instant::now() > end {
                return s;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn mock_walks_off_login_running_and_back() {
        let ts = Ts::start(Box::new(Mock::new()));
        assert_eq!(wait_for(&ts, |s| s.state == TsState::Off).state, TsState::Off);
        ts.enable("green-leopard");
        assert_eq!(wait_for(&ts, |s| s.state == TsState::NeedsLogin).state, TsState::NeedsLogin);
        ts.login(Some("not-a-key"), "x");
        let bad = wait_for(&ts, |s| s.error.is_some());
        assert!(bad.error.unwrap().contains("invalid key"));
        ts.login(Some("tskey-auth-abc"), "green-leopard");
        let up = wait_for(&ts, |s| s.state == TsState::Running);
        assert_eq!(up.ip.as_deref(), Some("100.101.102.103"));
        ts.logout();
        assert_eq!(wait_for(&ts, |s| s.state == TsState::NeedsLogin).state, TsState::NeedsLogin);
        ts.login(None, "green-leopard");
        assert!(wait_for(&ts, |s| s.login_url.is_some()).login_url.is_some());
        ts.disable();
        assert_eq!(wait_for(&ts, |s| s.state == TsState::Off).state, TsState::Off);
    }
}
