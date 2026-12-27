//! Capture the production H.264 bitstream to a file, for offline decoding.
//!
//! Decoding something synthetic would not settle the question: H.264 cost moves
//! a lot with profile, CABAC vs CAVLC, reference structure, slice count and the
//! encoder's rate-control decisions. What matters is the bytes this server
//! actually produces, so those are what get saved.
//!
//! Writes the raw frame payloads back to back, with a 16-byte header each so the
//! reader can tell frame boundaries and flags:
//!   magic "MRSR" | u32 payload_len | u8 flags | 7 bytes reserved

use std::io::{Read, Write};
use std::net::TcpStream;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let host = args.get(1).cloned().unwrap_or_else(|| "127.0.0.1".into());
    let port: u16 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(4918);
    let out = args.get(3).cloned().unwrap_or_else(|| "/tmp/mrs/prod.h264".into());
    let want: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(300);

    let mut s = TcpStream::connect((host.as_str(), port)).expect("connect");
    s.set_read_timeout(Some(std::time::Duration::from_secs(20))).ok();

    // Handshake: "MRS1\n" ... "\n\n"
    let mut hs = Vec::new();
    let mut byte = [0u8; 1];
    while hs.len() < 4096 {
        if s.read(&mut byte).unwrap_or(0) == 0 { break; }
        hs.push(byte[0]);
        if hs.len() >= 6 && hs[hs.len() - 2..] == *b"\n\n" { break; }
    }
    let text = String::from_utf8_lossy(&hs);
    eprintln!("handshake: {}", text.replace('\n', " "));

    let mut f = std::io::BufWriter::new(std::fs::File::create(&out).expect("create"));
    let mut buf: Vec<u8> = Vec::with_capacity(1 << 20);
    let mut chunk = [0u8; 64 * 1024];
    let mut frames = 0usize;

    'outer: loop {
        let n = match s.read(&mut chunk) { Ok(n) if n > 0 => n, _ => break };
        buf.extend_from_slice(&chunk[..n]);
        while buf.len() >= 10 {
            if buf[0] != b'F' {
                // resync rather than give up
                buf.remove(0);
                continue;
            }
            let flags = buf[1];
            let len = u32::from_be_bytes(buf[6..10].try_into().unwrap()) as usize;
            if buf.len() < 10 + len { break; }
            f.write_all(b"MRSR").unwrap();
            f.write_all(&(len as u32).to_be_bytes()).unwrap();
            f.write_all(&[flags]).unwrap();
            f.write_all(&[0u8; 7]).unwrap();
            f.write_all(&buf[10..10 + len]).unwrap();
            buf.drain(..10 + len);
            frames += 1;
            if frames >= want { break 'outer; }
        }
    }
    f.flush().ok();
    eprintln!("wrote {frames} frames to {out}");
}
