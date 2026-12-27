//! `tailscaled` and `tailscale` for the PowerPC appliance, on Tailscale's own Rust library
//! (tailscale-rs): Go, which the real ones are written in, has no 32-bit PowerPC port.
//!
//! It takes the calls the client (`client/src/ui/tailscale.rs`) and `rc` make, and no others:
//!
//!   tailscaled --state=FILE --socket=PATH
//!   tailscale --socket PATH status --json | up [--hostname= --auth-key= --timeout=] | down | logout
//!                           | serve --bg --tcp=PORT tcp://127.0.0.1:PORT
//!
//! Only the ports given to `serve` can be reached from the tailnet. TS_CONTROL_URL names another
//! login server. `logout` forgets the keys here; the library cannot take the machine off the
//! account's list.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::rc::Rc;
use std::time::{Duration, Instant};

use tailscale::{AuthState, Config, Device, Error};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinHandle;

const WORKER: &str = "MRS_TS_WORKER";
/// Between the arguments on the socket.
const SEP: char = '\x1f';
/// The worker's answer to a call that needs a new worker: ask that one.
const AGAIN: &str = "again\n";

fn main() {
    let mut args = std::env::args();
    let name = args.next().unwrap_or_default();
    let args: Vec<String> = args.collect();
    let code = if !name.ends_with("tailscaled") {
        cli(&args)
    } else if std::env::var_os(WORKER).is_none() {
        supervise(&name, &args)
    } else {
        worker(&args)
    };
    std::process::exit(code);
}

/// The value of `--name=value` or `--name value`.
fn opt<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().enumerate().find_map(|(i, a)| {
        let rest = a.strip_prefix("--")?.strip_prefix(name)?;
        match rest.strip_prefix('=') {
            Some(v) => Some(v),
            None if rest.is_empty() => args.get(i + 1).map(|s| s.as_str()),
            None => None,
        }
    })
}

/// "60s", "2m" or "60".
fn seconds(s: &str) -> Option<Duration> {
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let mul = match unit {
        "" | "s" => 1,
        "m" => 60,
        _ => return None,
    };
    Some(Duration::from_secs(n.parse::<u64>().ok()? * mul))
}

/// `--tcp=4920 tcp://127.0.0.1:4920` -> (4920, 4920)
fn served(args: &[String]) -> Option<(u16, u16)> {
    let to = args.last()?.strip_prefix("tcp://127.0.0.1:")?;
    Some((opt(args, "tcp")?.parse().ok()?, to.parse().ok()?))
}

/// A name the login server takes, and which needs no escaping in the JSON.
fn host_name(s: &str) -> String {
    let s: String = s.chars().take(63).map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    s.trim_matches('-').to_string()
}

fn cli(args: &[String]) -> i32 {
    let Some(sock) = opt(args, "socket") else {
        eprintln!("--socket is needed");
        return 2;
    };
    let from = args.iter().position(|a| a == sock || a.ends_with(&format!("={sock}"))).unwrap_or(0) + 1;
    let ask = || -> std::io::Result<String> {
        let mut s = std::os::unix::net::UnixStream::connect(sock)?;
        s.write_all(args[from..].join(&SEP.to_string()).as_bytes())?;
        s.shutdown(std::net::Shutdown::Write)?;
        let mut out = String::new();
        s.read_to_string(&mut out)?;
        Ok(out)
    };
    let mut answer = ask();
    if matches!(&answer, Ok(a) if a == AGAIN) {
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(200));
            answer = ask();
            if matches!(&answer, Ok(a) if a != AGAIN) {
                break;
            }
        }
    }
    match answer {
        Ok(out) => match out.strip_prefix("ok\n") {
            Some(text) => {
                print!("{text}");
                0
            }
            None => {
                eprintln!("{}", if out.is_empty() { "tailscaled restarted" } else { out.trim() });
                1
            }
        },
        Err(e) => {
            eprintln!("tailscaled does not answer: {e}");
            1
        }
    }
}

/// The library panics on some network errors, and a connection it was told to shut down lives on and
/// takes the next one's traffic. So a second process does the work, for one connection only, and is
/// started again whenever it ends: at once if it meant to (0), else after a pause.
fn supervise(name: &str, args: &[String]) -> i32 {
    if opt(args, "socket").is_some_and(|s| std::os::unix::net::UnixStream::connect(s).is_ok()) {
        eprintln!("tailscaled is running already");
        return 1;
    }
    let mut wait = 2;
    loop {
        let start = Instant::now();
        match std::process::Command::new(name).args(args).env(WORKER, "1").status() {
            Ok(s) if s.success() => continue,
            Ok(s) => eprintln!("worker ended: {s}"),
            Err(e) => eprintln!("cannot start the worker: {e}"),
        }
        wait = if start.elapsed() > Duration::from_secs(300) { 2 } else { (wait * 2).min(60) };
        std::thread::sleep(Duration::from_secs(wait));
    }
}

/// What outlives a restart, next to the library's key file.
#[derive(Default, Clone, PartialEq, Debug)]
struct Prefs {
    up: bool,
    /// Has been logged in with these keys.
    known: bool,
    host: String,
    serve: Vec<(u16, u16)>,
}

impl Prefs {
    fn parse(s: &str) -> Prefs {
        let mut p = Prefs::default();
        for (k, v) in s.lines().filter_map(|l| l.split_once('=')) {
            match k {
                "up" => p.up = v == "1",
                "known" => p.known = v == "1",
                "host" => p.host = host_name(v),
                "serve" => p.serve.extend(v.split_once(':').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))),
                _ => {}
            }
        }
        p
    }

    fn text(&self) -> String {
        let mut s = format!("up={}\nknown={}\nhost={}\n", self.up as u8, self.known as u8, self.host);
        for (a, b) in &self.serve {
            s += &format!("serve={a}:{b}\n");
        }
        s
    }
}

#[derive(Default)]
struct Daemon {
    state: String,
    prefs: Prefs,
    dev: Option<Device>,
    /// This worker has its one connection, or had it.
    used: bool,
    /// This machine's address on the tailnet, while connected.
    ip: Option<std::net::Ipv4Addr>,
    url: Option<String>,
    rejected: bool,
    ports: HashMap<u16, JoinHandle<()>>,
}

type Shared = Rc<RefCell<Daemon>>;

impl Daemon {
    fn save(&self) {
        let (file, new) = (format!("{}.prefs", self.state), format!("{}.prefs.new", self.state));
        if let Err(e) = std::fs::write(&new, self.prefs.text()).and_then(|_| std::fs::rename(&new, &file)) {
            eprintln!("{file}: {e}");
        }
    }

    fn backend_state(&self) -> &'static str {
        if self.ip.is_some() {
            "Running"
        } else if self.url.is_some() || self.rejected || !self.prefs.known {
            "NeedsLogin"
        } else if self.prefs.up {
            "Starting"
        } else {
            "Stopped"
        }
    }

    fn json(&self) -> String {
        format!(
            "{{\"BackendState\":\"{}\",\"AuthURL\":\"{}\",\"TailscaleIPs\":[{}],\"Self\":{{\"HostName\":\"{}\"}}}}\n",
            self.backend_state(),
            self.url.as_deref().unwrap_or(""),
            self.ip.map(|i| format!("\"{i}\"")).unwrap_or_default(),
            self.prefs.host,
        )
    }

    fn offline(&mut self) {
        self.ip = None;
        self.ports.drain().for_each(|(_, t)| t.abort());
    }

    /// Open what `serve` asked for and is not open yet.
    fn open_ports(&mut self) {
        let (Some(dev), Some(ip)) = (&self.dev, self.ip) else { return };
        for &(port, to) in &self.prefs.serve {
            let dev = dev.clone();
            self.ports.entry(port).or_insert_with(|| tokio::task::spawn_local(forward(dev, ip, port, to)));
        }
    }
}

async fn forward(dev: Device, ip: std::net::Ipv4Addr, port: u16, to: u16) {
    loop {
        match dev.tcp_listen((ip, port).into()).await {
            Ok(l) => {
                while let Ok(s) = l.accept().await {
                    tokio::task::spawn_local(async move {
                        let Ok(c) = tokio::net::TcpStream::connect(("127.0.0.1", to)).await else { return };
                        let _ = c.set_nodelay(true);
                        let (mut sr, mut sw) = tokio::io::split(s);
                        let (mut cr, mut cw) = c.into_split();
                        let mut to_us = tokio::task::spawn_local(async move {
                            let _ = tokio::io::copy(&mut sr, &mut cw).await;
                            let _ = cw.shutdown().await;
                        });
                        let mut to_them = tokio::task::spawn_local(async move {
                            let _ = tokio::io::copy(&mut cr, &mut sw).await;
                            let _ = sw.shutdown().await;
                        });
                        // One side is done: the other may be gone without a word, so it gets a moment only.
                        let first = tokio::select! { _ = &mut to_us => true, _ = &mut to_them => false };
                        let rest = if first { to_them } else { to_us };
                        let stop = rest.abort_handle();
                        let _ = tokio::time::timeout(Duration::from_secs(5), rest).await;
                        stop.abort();
                    });
                }
            }
            Err(e) => eprintln!("listening on {ip}:{port}: {e}"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// Connect, and follow what becomes of it.
async fn connect(d: Shared, key: Option<String>) {
    let (state, host) = { let d = d.borrow(); (d.state.clone(), d.prefs.host.clone()) };
    let dev = loop {
        let r = match Config::default_with_key_file(&state).await {
            Ok(mut c) => {
                c.requested_hostname = Some(host.clone()).filter(|h| !h.is_empty());
                if let Some(u) = std::env::var("TS_CONTROL_URL").ok().and_then(|u| u.parse().ok()) {
                    c.control_server_url = u;
                }
                Device::new(&c, key.clone()).await
            }
            Err(e) => Err(e),
        };
        match r {
            Ok(dev) => break dev,
            Err(e) => eprintln!("connecting: {e}"),
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    };
    d.borrow_mut().dev = Some(dev.clone());
    let mut answered = Instant::now();
    loop {
        let r = tokio::time::timeout(Duration::from_secs(20), async {
            Ok::<_, Error>(match dev.is_authorized().await? {
                AuthState::Authorized => Ok(dev.ipv4_addr().await?),
                AuthState::NotAuthorized(url) => Err(url.to_string()),
            })
        })
        .await;
        match r {
            Ok(Ok(Ok(ip))) => {
                let mut d = d.borrow_mut();
                answered = Instant::now();
                d.url = None;
                if d.ip != Some(ip) {
                    d.offline();
                    d.ip = Some(ip);
                    d.prefs.known = true;
                    d.save();
                    eprintln!("connected as {ip}");
                }
                d.open_ports();
            }
            Ok(Ok(Err(url))) => {
                let mut d = d.borrow_mut();
                answered = Instant::now();
                d.offline();
                d.url = Some(url);
            }
            Ok(Err(Error::AuthKeyRejected)) => {
                let mut d = d.borrow_mut();
                d.offline();
                d.rejected = true;
                return;
            }
            // Reconnecting, or stuck for good; the next worker starts afresh.
            Ok(Err(_)) | Err(_) if answered.elapsed() > Duration::from_secs(90) => {
                eprintln!("no connection for 90 s, starting again");
                std::process::exit(1);
            }
            Ok(Err(_)) | Err(_) => {}
        }
        keep_alive();
        let pause = if d.borrow().ip.is_some() { 15 } else { 1 };
        tokio::time::sleep(Duration::from_secs(pause)).await;
    }
}

/// The library does not notice when the network went away under its connections. The kernel does,
/// if asked to: after about two minutes.
fn keep_alive() {
    #[cfg(any(target_os = "netbsd", target_os = "linux"))]
    for fd in 3..256 {
        let set = |level, name, v: i32| {
            // SAFETY: a plain int option; anything but a TCP socket refuses it.
            unsafe { libc::setsockopt(fd, level, name, (&v as *const i32).cast(), 4) == 0 }
        };
        if set(libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, 60) {
            set(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 15);
            set(libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 4);
            set(libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1);
        }
    }
}

fn start(d: &Shared, key: Option<String>) {
    d.borrow_mut().used = true;
    tokio::task::spawn_local(connect(d.clone(), key));
}

/// What to answer, and whether this worker is done afterwards.
type Answer = (Result<String, String>, bool);

async fn command(d: &Shared, args: &[String]) -> Answer {
    let ok = Ok(String::new());
    match args.first().map(|s| s.as_str()) {
        Some("status") => (Ok(d.borrow().json()), false),
        Some("up") => {
            let key = opt(args, "auth-key").filter(|k| !k.is_empty()).map(str::to_string);
            let limit = opt(args, "timeout").and_then(seconds);
            {
                let mut d = d.borrow_mut();
                let host = opt(args, "hostname").map(host_name).unwrap_or_else(|| d.prefs.host.clone());
                let fresh = d.rejected || host != d.prefs.host || (key.is_some() && d.ip.is_none());
                if d.used && fresh {
                    // The next worker is to wait for this call, not to connect by itself.
                    d.prefs.up = false;
                    d.save();
                    return (Err(AGAIN.trim().into()), true);
                }
                d.prefs.host = host;
                d.prefs.up = true;
                d.save();
            }
            if !d.borrow().used {
                start(d, key);
            }
            let begin = Instant::now();
            loop {
                {
                    let d = d.borrow();
                    if d.ip.is_some() {
                        return (ok, false);
                    }
                    if d.rejected {
                        return (Err("the key was refused".into()), false);
                    }
                }
                if limit.is_some_and(|l| begin.elapsed() >= l) {
                    return (Err("no connection yet".into()), false);
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        Some("down") => {
            let mut d = d.borrow_mut();
            d.prefs.up = false;
            d.save();
            (ok, true)
        }
        Some("logout") => {
            let mut d = d.borrow_mut();
            d.prefs.up = false;
            d.prefs.known = false;
            d.save();
            match std::fs::remove_file(&d.state) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => (Err(format!("{}: {e}", d.state)), true),
                _ => (ok, true),
            }
        }
        Some("serve") => {
            let Some(p) = served(args) else {
                return (Err("serve --bg --tcp=PORT tcp://127.0.0.1:PORT".into()), false);
            };
            let mut d = d.borrow_mut();
            if !d.prefs.serve.contains(&p) {
                d.prefs.serve.retain(|q| q.0 != p.0);
                if let Some(t) = d.ports.remove(&p.0) {
                    t.abort();
                }
                d.prefs.serve.push(p);
                d.save();
            }
            d.open_ports();
            (ok, false)
        }
        c => (Err(format!("{}: not in this version", c.unwrap_or("no command"))), false),
    }
}

fn worker(args: &[String]) -> i32 {
    let (Some(state), Some(sock)) = (opt(args, "state"), opt(args, "socket")) else {
        eprintln!("tailscaled --state=FILE --socket=PATH");
        return 2;
    };
    tracing_subscriber::fmt()
        .with_max_level(std::env::var("TS_LOG").ok().and_then(|l| l.parse().ok()).unwrap_or(tracing_subscriber::filter::LevelFilter::ERROR))
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();
    // SAFETY: no other thread yet. The keys and the socket are root's alone.
    unsafe { libc::umask(0o077) };
    let prefs = Prefs::parse(&std::fs::read_to_string(format!("{state}.prefs")).unwrap_or_default());
    let d: Shared = Rc::new(RefCell::new(Daemon { state: state.into(), prefs, ..Default::default() }));
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    tokio::task::LocalSet::new().block_on(&rt, async {
        let _ = std::fs::remove_file(sock);
        let l = match tokio::net::UnixListener::bind(sock) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("{sock}: {e}");
                return 1;
            }
        };
        if d.borrow().prefs.up {
            start(&d, None);
        }
        loop {
            let Ok((mut s, _)) = l.accept().await else { continue };
            let d = d.clone();
            tokio::task::spawn_local(async move {
                let mut line = String::new();
                if (&mut s).take(4096).read_to_string(&mut line).await.is_err() {
                    return;
                }
                let args: Vec<String> = line.split(SEP).map(str::to_string).collect();
                let (answer, done) = command(&d, &args).await;
                let out = match answer {
                    Ok(t) => format!("ok\n{t}"),
                    Err(e) => format!("{e}\n"),
                };
                let _ = s.write_all(out.as_bytes()).await;
                if done {
                    std::process::exit(0);
                }
            });
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Vec<String> {
        s.split(' ').map(str::to_string).collect()
    }

    #[test]
    fn reads_the_calls_the_client_makes() {
        let up = v("up --hostname=grey-fox --accept-dns=false --auth-key=tskey-x --timeout=60s");
        assert_eq!((opt(&up, "hostname"), opt(&up, "auth-key")), (Some("grey-fox"), Some("tskey-x")));
        assert_eq!(opt(&up, "timeout").and_then(seconds), Some(Duration::from_secs(60)));
        assert_eq!((seconds("2m"), seconds("x")), (Some(Duration::from_secs(120)), None));
        assert_eq!(opt(&v("--socket /s status"), "socket"), Some("/s"));
        assert_eq!(served(&v("serve --bg --tcp=4920 tcp://127.0.0.1:4920")), Some((4920, 4920)));
        assert_eq!(served(&v("serve --bg --tcp=4920 tcp://10.0.0.1:4920")), None, "this machine only");
        assert_eq!(host_name("Zoé's \"Mac\""), "Zo--s--Mac");
    }

    #[test]
    fn prefs_survive_a_restart() {
        let p = Prefs { up: true, known: true, host: "grey-fox".into(), serve: vec![(4920, 4920)] };
        assert_eq!(Prefs::parse(&p.text()), p);
        assert_eq!(Prefs::parse(""), Prefs::default());
    }

    #[test]
    fn says_what_the_client_waits_for() {
        let mut d = Daemon::default();
        assert_eq!(d.backend_state(), "NeedsLogin");
        d.prefs = Prefs { up: true, known: true, host: "grey-fox".into(), serve: vec![] };
        assert_eq!(d.backend_state(), "Starting");
        d.url = Some("https://login.tailscale.com/a/1".into());
        assert!(d.json().contains("\"BackendState\":\"NeedsLogin\",\"AuthURL\":\"https://login.tailscale.com/a/1\""));
        d.url = None;
        d.ip = Some([100, 64, 0, 7].into());
        assert!(d.json().contains("\"Running\"") && d.json().contains("[\"100.64.0.7\"]"));
        d.ip = None;
        d.prefs.up = false;
        assert_eq!(d.backend_state(), "Stopped");
    }
}
