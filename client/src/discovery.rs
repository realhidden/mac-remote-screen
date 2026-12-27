//! DNS-SD service discovery for the remote-screen server.

#[cfg(any(target_os = "netbsd", target_os = "macos"))]
use std::io::{BufRead, BufReader};
#[cfg(any(target_os = "netbsd", target_os = "macos"))]
use std::process::Command;
#[cfg(any(target_os = "netbsd", target_os = "macos"))]
use std::process::{Child, Stdio};

/// A discovered server endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub instance: String,
}

/// Find the first `_macremote._tcp` service and resolve its endpoint.
/// `dns-sd` has its own timeout, so `timeout` is not used.
#[allow(unused_variables)]
pub fn browse(service: &str, timeout: std::time::Duration) -> Result<Endpoint, String> {
    let regtype = if service.ends_with("._tcp") {
        service.to_owned()
    } else {
        format!("{service}._tcp")
    };

    #[cfg(any(target_os = "netbsd", target_os = "macos"))]
    {
        browse_dns_sd(&regtype)
    }
    #[cfg(not(any(target_os = "netbsd", target_os = "macos")))]
    {
        Err(format!("no Bonjour browser for {regtype} on this platform"))
    }
}

/// Read a child's stdout lines on a helper thread and hand them to the
/// caller through a channel, so a `dns-sd` that never prints again cannot
/// block the client forever.
///
/// `dns-sd -B` and `dns-sd -L` are written to run until interrupted, so the
/// child is killed once the caller has what it came for. Reading them
/// directly on this thread meant that anything less than the expected output
/// - a responder that vanished, a name that resolves to nothing - was an
/// indefinite hang rather than a failure, and the appliance sat on "browsing
/// Bonjour" with nothing in the log to say why.
#[cfg(any(target_os = "netbsd", target_os = "macos"))]
fn read_lines_with_deadline(
    child: &mut Child,
    limit: usize,
    deadline: std::time::Duration,
) -> Result<Vec<String>, String> {
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "dns-sd child has no stdout".to_string())?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                return; // caller gave up
            }
        }
    });

    let mut lines = Vec::new();
    let start = std::time::Instant::now();
    while lines.len() < limit {
        let left = match deadline.checked_sub(start.elapsed()) {
            Some(d) if !d.is_zero() => d,
            _ => break,
        };
        match rx.recv_timeout(left) {
            Ok(line) => lines.push(line),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
            Err(_) => break,
        }
    }
    Ok(lines)
}

#[cfg(any(target_os = "netbsd", target_os = "macos"))]
fn browse_dns_sd(regtype: &str) -> Result<Endpoint, String> {
    let mut browser = Command::new("dns-sd")
        .args(["-B", regtype, "local"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("start dns-sd browse: {e}"))?;
    let lines = read_lines_with_deadline(
        &mut browser,
        64,
        std::time::Duration::from_secs(20),
    );
    stop_child(&mut browser);
    let lines = lines?;
    let instance = lines
        .iter()
        .find(|l| l.contains(" Add ") && l.contains(regtype))
        .and_then(|l| l.split_whitespace().last())
        .map(str::to_owned)
        .ok_or_else(|| {
            format!("no {regtype} service seen in {} dns-sd line(s)", lines.len())
        })?;
    log::info!("[MRS 11a] Bonjour found {instance}");
    resolve_dns_sd(&instance, regtype)
}

#[cfg(any(target_os = "netbsd", target_os = "macos"))]
fn resolve_dns_sd(instance: &str, regtype: &str) -> Result<Endpoint, String> {
    let mut resolver = Command::new("dns-sd")
        .args(["-L", instance, regtype, "local"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("start dns-sd resolve: {e}"))?;
    let lines = read_lines_with_deadline(
        &mut resolver,
        16,
        std::time::Duration::from_secs(20),
    );
    stop_child(&mut resolver);
    let lines = lines?;
    for l in &lines {
        log::info!("[MRS 11b] dns-sd: {l}");
    }
    let mut endpoint: Option<Endpoint> = None;
    // The TXT record carries `host=<IPv4>`. Prefer it over the SRV target.
    //
    // The SRV record names the responder by hostname ("R2D2-2.local"), and
    // the appliance cannot resolve that: nothing on it answers mDNS for the
    // Mac, so the TCP connect then hangs with no error and the client sits
    // on "browsing Bonjour" forever. The address is in the TXT record
    // precisely so the client does not have to resolve a name, so use it.
    let mut txt_host: Option<String> = None;
    for line in &lines {
        for field in line.split_whitespace() {
            if let Some(v) = field.strip_prefix("host=") {
                let v = v.trim();
                if v.parse::<std::net::Ipv4Addr>().is_ok() {
                    txt_host = Some(v.to_owned());
                }
            }
        }
        if endpoint.is_none() {
            if let Some((_, address)) = line.split_once(" can be reached at ") {
                // "host.local.:4918 (interface 1) Flags: 1" - the port is the
                // last colon-delimited field of the *target*, which is only
                // the first whitespace-delimited word here. Splitting the
                // whole remainder at the last colon split "Flags: 1" and the
                // parse failed, so a perfectly good answer was reported as
                // "no endpoint".
                let target = address.split_whitespace().next().unwrap_or("");
                if let Some((host, port)) = target.trim_end_matches('.').rsplit_once(':')
                {
                    if let Ok(port) = port.parse() {
                        endpoint = Some(Endpoint {
                            host: host.trim_end_matches('.').to_owned(),
                            port,
                            instance: instance.to_owned(),
                        });
                    }
                }
            }
        }
    }
    let mut endpoint: Endpoint = endpoint.ok_or_else(|| {
        format!("dns-sd resolve produced no endpoint in {} line(s)", lines.len())
    })?;
    if let Some(ip) = txt_host {
        endpoint.host = ip;
    }
    Ok(endpoint)
}

#[cfg(any(target_os = "netbsd", target_os = "macos"))]
fn stop_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

