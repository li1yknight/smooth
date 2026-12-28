//! Logitech G HUB answers about its devices on a WebSocket of this computer. Only what is needed
//! of the protocol is here: one connection, text messages, nothing kept open.
use smooth_core::mice::{self, Device};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

const PORT: u16 = 9010;

/// Every device with a battery; nothing when G HUB is not running.
pub fn devices() -> Vec<Device> {
    let Some(mut s) = connect() else { return vec![] };
    let Some(list) = ask(&mut s, "/devices/list") else { return vec![] };
    mice::with_battery(&list).into_iter().filter_map(|(id, name)| mice::battery(&ask(&mut s, &format!("/battery/{id}/state"))?, &name)).collect()
}

fn connect() -> Option<TcpStream> {
    let mut s = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], PORT)), Duration::from_millis(500)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    let hello = format!(
        "GET / HTTP/1.1\r\nHost: localhost:{PORT}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: c21vb3RoLWJhdHRlcmllcw==\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: json\r\nOrigin: file://\r\n\r\n"
    );
    s.write_all(hello.as_bytes()).ok()?;
    // The answer to the handshake ends with an empty line.
    let mut head = vec![];
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        s.read_exact(&mut b).ok()?;
        head.push(b[0]);
        if head.len() > 4096 {
            return None;
        }
    }
    head.starts_with(b"HTTP/1.1 101").then_some(s)
}

/// Send a GET for `path` and wait for the message about it; others come too.
fn ask(s: &mut TcpStream, path: &str) -> Option<String> {
    send(s, mice::request(path).as_bytes()).ok()?;
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        let m = receive(s)?;
        if mice::is_about(&m, path) {
            return Some(m);
        }
    }
    None
}

/// A text frame. What a client sends must be masked; the mask may be anything.
fn send(s: &mut TcpStream, data: &[u8]) -> std::io::Result<()> {
    const MASK: [u8; 4] = [0x53, 0x6d, 0x6f, 0x6f];
    let mut f = vec![0x81];
    match data.len() {
        n if n < 126 => f.push(0x80 | n as u8),
        n if n <= 0xffff => {
            f.push(0x80 | 126);
            f.extend((n as u16).to_be_bytes());
        }
        n => {
            f.push(0x80 | 127);
            f.extend((n as u64).to_be_bytes());
        }
    }
    f.extend(MASK);
    f.extend(data.iter().enumerate().map(|(i, b)| b ^ MASK[i % 4]));
    s.write_all(&f)
}

/// One whole text message; pings and other frames are passed over.
fn receive(s: &mut TcpStream) -> Option<String> {
    let mut whole = vec![];
    loop {
        let mut h = [0u8; 2];
        s.read_exact(&mut h).ok()?;
        let (fin, op, masked) = (h[0] & 0x80 != 0, h[0] & 0x0f, h[1] & 0x80 != 0);
        let len = match h[1] & 0x7f {
            126 => {
                let mut n = [0u8; 2];
                s.read_exact(&mut n).ok()?;
                u16::from_be_bytes(n) as u64
            }
            127 => {
                let mut n = [0u8; 8];
                s.read_exact(&mut n).ok()?;
                u64::from_be_bytes(n)
            }
            n => n as u64,
        };
        if len > 8 << 20 {
            return None;
        }
        let mut mask = [0u8; 4];
        if masked {
            s.read_exact(&mut mask).ok()?;
        }
        let mut data = vec![0u8; len as usize];
        s.read_exact(&mut data).ok()?;
        if masked {
            data.iter_mut().enumerate().for_each(|(i, b)| *b ^= mask[i % 4]);
        }
        match op {
            8 => return None,
            0 | 1 => whole.extend(data),
            _ => continue,
        }
        if fin {
            return String::from_utf8(whole).ok();
        }
    }
}
