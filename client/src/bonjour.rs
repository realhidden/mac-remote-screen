//! Advertising this appliance on the LAN as `_macremote-display._tcp`.
//!
//! The service name is the machine name ("Green Leopard"), which is what the Mac's menu
//! shows, so it is the same word as on this screen. The name depends on the IP address
//! and the model, so it changes (and the advertisement is re-registered) when DHCP
//! hands out a different address.
//!
//! `dns-sd -R` registers for as long as it runs. It is a child process that does not watch
//! its parent, and an advertisement for a port nothing listens on is worse than none: the
//! Mac finds a "display" it can never reach. So the child gets its own process group and
//! the whole group is killed on drop, replace, and exit.

use std::process::{Child, Command, Stdio};

extern "C" {
    #[link_name = "setpgid"]
    fn c_setpgid(pid: i32, pgid: i32) -> i32;
    #[link_name = "killpg"]
    fn c_killpg(pgid: i32, sig: i32) -> i32;
}
const SIGTERM: i32 = 15;

struct Registration {
    child: Child,
    pgid: i32,
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: plain syscalls on a pid we own.
        unsafe { c_killpg(self.pgid, SIGTERM) };
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What a registration says; compared to decide whether to re-register.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Service {
    pub name: String,
    pub port: u16,
    pub width: usize,
    pub height: usize,
    pub fps: u32,
    pub ip: String,
    pub model: String,
}

/// The Mac then encodes in a way that takes little decoding (CX264/x264enc.c). Said here and on
/// every connection, for a Mac that has this screen by address. 32-bit Intel: the Core Duo Macs of 2006.
pub const SLOW: bool = cfg!(any(target_arch = "powerpc", target_arch = "x86"));

impl Service {
    /// The `dns-sd -R` arguments.
    pub fn args(&self) -> Vec<String> {
        let mut v = vec![
            "-R".into(),
            self.name.clone(),
            "_macremote-display._tcp".into(),
            "local".into(),
            self.port.to_string(),
            format!("res={}x{}", self.width, self.height),
            format!("fps={}", self.fps),
            "kind=display".into(),
            // The mDNS host name of every appliance is the same ("mrs.local"), so the Mac
            // is told the address to dial.
            format!("host={}", self.ip),
        ];
        if SLOW {
            v.push("slow=1".into());
        }
        if !self.model.is_empty() {
            v.push(format!("model={}", self.model));
        }
        v
    }
}

#[derive(Default)]
pub struct Advertiser {
    current: Option<(Service, Registration)>,
}

impl Advertiser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `svc`, replacing the old registration if it differs or its process died.
    /// Cheap to call often.
    pub fn update(&mut self, svc: Service) {
        if let Some((cur, reg)) = self.current.as_mut() {
            let alive = matches!(reg.child.try_wait(), Ok(None));
            if *cur == svc && alive {
                return;
            }
        }
        self.current = None; // kills the old one first
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new("dns-sd");
        cmd.args(svc.args()).stdout(Stdio::piped()).stderr(Stdio::null());
        // SAFETY: setpgid is async-signal-safe and touches no memory.
        unsafe {
            cmd.pre_exec(|| {
                c_setpgid(0, 0);
                Ok(())
            });
        }
        match cmd.spawn() {
            Ok(mut child) => {
                let pgid = child.id() as i32;
                log::info!("[MRS 24] advertising \"{}\" (_macremote-display._tcp, port {}, host {})", svc.name, svc.port, svc.ip);
                crate::bootmark::mark("mrsd: advertising");
                // dns-sd says when mDNS probing is over and the name is live: from then on
                // the Mac can see this screen. Read it to the end so dns-sd never blocks.
                if let Some(out) = child.stdout.take() {
                    std::thread::spawn(move || {
                        use std::io::BufRead;
                        for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                            if line.contains("registered and active") {
                                crate::bootmark::mark("mrsd: advert registered");
                            }
                        }
                    });
                }
                self.current = Some((svc, Registration { child, pgid }));
            }
            Err(e) => log::warn!("[MRS 24] cannot advertise ({e}); is dns-sd/mdnsd installed?"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_arguments() {
        let s = Service { name: "Green Leopard".into(), port: 4920, width: 1366, height: 768, fps: 30, ip: "192.168.1.20".into(), model: "MacBookAir6,2".into() };
        let a = s.args();
        assert_eq!(&a[..5], ["-R", "Green Leopard", "_macremote-display._tcp", "local", "4920"]);
        assert!(a.contains(&"res=1366x768".to_string()));
        assert!(a.contains(&"host=192.168.1.20".to_string()));
        assert!(a.contains(&"model=MacBookAir6,2".to_string()));
    }
}
