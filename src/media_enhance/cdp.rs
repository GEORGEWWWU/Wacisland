use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;
use serde::Deserialize;
use serde_json::{json, Value};
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const HTTP_READ_TIMEOUT: Duration = Duration::from_millis(1200);
const WS_CONNECT_TIMEOUT: Duration = Duration::from_millis(2000);
const WS_IO_TIMEOUT: Duration = Duration::from_millis(2500);
const MAX_HTTP_BODY: usize = 2 * 1024 * 1024;
const MAX_WS_MESSAGE: usize = 4 * 1024 * 1024;
const MAX_WS_FRAMES_PER_MESSAGE: usize = 256;
#[derive(Debug, Clone, Default)]
pub struct CdpTarget {
    pub url: String,
    pub ws_url: String,
}
#[derive(Deserialize)]
struct RawTarget {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "webSocketDebuggerUrl", default)]
    ws_url: String,
}
fn localhost(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}
fn http_json(port: u16) -> Option<String> {
    let mut stream = TcpStream::connect_timeout(&localhost(port), HTTP_CONNECT_TIMEOUT).ok()?;
    stream.set_read_timeout(Some(HTTP_READ_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(HTTP_READ_TIMEOUT)).ok()?;
    let request = format!(
        "GET /json HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).ok()?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if raw.len() > MAX_HTTP_BODY {
                    return None;
                }
            }
            Err(_) => break,
        }
    }
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    if !raw.starts_with(b"HTTP/1.") {
        return None;
    }
    let status_line = std::str::from_utf8(&raw[..split]).ok()?;
    if !status_line.starts_with("HTTP/1.1 200") && !status_line.starts_with("HTTP/1.0 200") {
        return None;
    }
    String::from_utf8(raw[split..].to_vec()).ok()
}
fn parse_targets(body: &str) -> Vec<CdpTarget> {
    let Ok(list) = serde_json::from_str::<Vec<RawTarget>>(body) else {
        return Vec::new();
    };
    list.into_iter()
        .filter(|t| t.kind == "page" && !t.ws_url.is_empty())
        .map(|t| CdpTarget {
            url: t.url,
            ws_url: t.ws_url,
        })
        .collect()
}
pub fn discover(
    port: u16,
    include: &[&str],
    exclude: &[&str],
    allow_fallback: bool,
) -> Option<CdpTarget> {
    let targets = parse_targets(&http_json(port)?);
    pick_page(&targets, include, exclude, allow_fallback)
}
pub fn pick_page(
    targets: &[CdpTarget],
    include: &[&str],
    exclude: &[&str],
    allow_fallback: bool,
) -> Option<CdpTarget> {
    let mut fallback = None;
    for target in targets {
        let url = target.url.to_ascii_lowercase();
        if exclude
            .iter()
            .any(|keyword| url.contains(&keyword.to_ascii_lowercase()))
        {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(target.clone());
        }
    }
    for keyword in include {
        let keyword = keyword.to_ascii_lowercase();
        if let Some(target) = targets.iter().find(|target| {
            let url = target.url.to_ascii_lowercase();
            url.contains(&keyword)
                && !exclude
                    .iter()
                    .any(|excluded| url.contains(&excluded.to_ascii_lowercase()))
        }) {
            return Some(target.clone());
        }
    }
    allow_fallback.then_some(fallback).flatten()
}
pub struct CdpConnection {
    stream: TcpStream,
    next_id: u32,
}
impl CdpConnection {
    pub fn connect(ws_url: &str) -> Option<Self> {
        let rest = ws_url
            .strip_prefix("ws://")
            .or_else(|| ws_url.strip_prefix("wss://"))?;
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, "/"),
        };
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, port.parse::<u16>().ok()?),
            None => (authority, 80),
        };
        let address = if host.eq_ignore_ascii_case("localhost") {
            localhost(port)
        } else {
            host.parse::<Ipv4Addr>().ok().map(|ip| SocketAddr::from((ip, port)))?
        };
        let mut stream = TcpStream::connect_timeout(&address, WS_CONNECT_TIMEOUT).ok()?;
        stream.set_read_timeout(Some(WS_IO_TIMEOUT)).ok()?;
        stream.set_write_timeout(Some(WS_IO_TIMEOUT)).ok()?;
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).ok()?;
        let mut header = Vec::new();
        let mut byte = [0u8; 1];
        while header.len() < 16 * 1024 {
            if stream.read(&mut byte).ok()? == 0 {
                return None;
            }
            header.push(byte[0]);
            if header.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        let head = std::str::from_utf8(&header).ok()?;
        if !head.starts_with("HTTP/1.1 101") && !head.starts_with("HTTP/1.0 101") {
            return None;
        }
        Some(Self {
            stream,
            next_id: 1,
        })
    }
    fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Option<()> {
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | opcode);
        let mask = 0x37u8;
        match payload.len() {
            len if len < 126 => frame.push(0x80 | len as u8),
            len if len <= u16::MAX as usize => {
                frame.push(0x80 | 126);
                frame.extend_from_slice(&(len as u16).to_be_bytes());
            }
            len => {
                frame.push(0x80 | 127);
                frame.extend_from_slice(&(len as u64).to_be_bytes());
            }
        }
        let mask = [mask, 0xfa, 0x21, 0x3d];
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.stream.write_all(&frame).ok()
    }
    fn read_exact(&mut self, buffer: &mut [u8]) -> Option<()> {
        self.stream.read_exact(buffer).ok()
    }
    fn read_frame(&mut self) -> Option<(bool, u8, Vec<u8>)> {
        let mut head = [0u8; 2];
        self.read_exact(&mut head)?;
        let fin = head[0] & 0x80 != 0;
        let opcode = head[0] & 0x0f;
        let masked = head[1] & 0x80 != 0;
        let mut length = (head[1] & 0x7f) as usize;
        if length == 126 {
            let mut ext = [0u8; 2];
            self.read_exact(&mut ext)?;
            length = u16::from_be_bytes(ext) as usize;
        } else if length == 127 {
            let mut ext = [0u8; 8];
            self.read_exact(&mut ext)?;
            length = usize::try_from(u64::from_be_bytes(ext)).ok()?;
        }
        if length > MAX_WS_MESSAGE {
            return None;
        }
        let mut mask = [0u8; 4];
        if masked {
            self.read_exact(&mut mask)?;
        }
        let mut payload = vec![0u8; length];
        if length > 0 {
            self.read_exact(&mut payload)?;
        }
        if masked {
            for (i, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[i % 4];
            }
        }
        Some((fin, opcode, payload))
    }
    fn read_message(&mut self) -> Option<(u8, Vec<u8>)> {
        let mut message = Vec::new();
        let mut message_opcode = None;
        for _ in 0..MAX_WS_FRAMES_PER_MESSAGE {
            let (fin, opcode, payload) = self.read_frame()?;
            match opcode {
                0x9 => {
                    self.write_frame(0xA, &payload)?;
                    continue;
                }
                0xA => continue,
                0x8 => return None,
                0x1 | 0x2 => {
                    message_opcode = Some(opcode);
                    message = payload;
                }
                0x0 => {
                    if message.len() + payload.len() > MAX_WS_MESSAGE {
                        return None;
                    }
                    message.extend_from_slice(&payload);
                }
                _ => {}
            }
            if fin {
                return Some((message_opcode.unwrap_or(1), message));
            }
        }
        None
    }
    fn send_command(&mut self, method: &str, params: Value) -> Option<Value> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let message = json!({ "id": id, "method": method, "params": params });
        self.write_frame(0x1, message.to_string().as_bytes())?;
        for _ in 0..32 {
            let (opcode, payload) = self.read_message()?;
            if opcode != 0x1 {
                continue;
            }
            let Ok(value) = serde_json::from_slice::<Value>(&payload) else {
                continue;
            };
            if value.get("id").and_then(Value::as_u64) != Some(u64::from(id)) {
                continue;
            }
            return Some(value);
        }
        None
    }
    pub fn evaluate(&mut self, expression: &str) -> Option<Value> {
        let reply = self.send_command(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": true,
            }),
        )?;
        let result = reply.get("result")?;
        if let Some(details) = result.get("exceptionDetails") {
            if !details.is_null() {
                return None;
            }
        }
        let inner = result.get("result")?;
        if inner.get("subtype").and_then(Value::as_str) == Some("error") {
            return None;
        }
        inner.get("value").cloned()
    }
    pub fn evaluate_string(&mut self, expression: &str) -> Option<String> {
        match self.evaluate(expression)? {
            Value::String(text) => Some(text),
            _ => None,
        }
    }
}
