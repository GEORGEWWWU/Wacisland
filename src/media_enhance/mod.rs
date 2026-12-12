use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::config::AppConfig;
use crate::smtc::MediaSnapshot;

pub const NETEASE_PORT: u16 = 9222;
const TICK: Duration = Duration::from_millis(500);

#[derive(Clone, Copy)]
struct Live {
    pos: f64,
    dur: f64,
    at: Instant,
}

pub struct EnhanceState {
    pub enabled: bool,
    live: Option<Live>,
}

#[derive(Default)]
pub struct MergeState;

pub fn merge_into(base: &mut MediaSnapshot, shared: &Arc<Mutex<EnhanceState>>, _merge: &mut MergeState) {
    let Ok(state) = shared.lock() else { return };
    if !state.enabled || !base.app_id.to_ascii_lowercase().contains("cloudmusic") {
        return;
    }
    let Some(live) = state.live else { return };
    let elapsed = live.at.elapsed().as_secs_f64();
    let mut position = live.pos + if base.is_playing { elapsed } else { 0.0 };
    if live.dur > 1.0 {
        position = position.min(live.dur);
        base.duration_secs = live.dur;
    }
    base.position_secs = position.max(0.0);
    base.captured_at = Instant::now();
}

#[derive(Deserialize)]
struct TargetRaw {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "webSocketDebuggerUrl", default)]
    ws: String,
}

fn http_json(port: u16) -> Option<String> {
    let mut stream = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), Duration::from_millis(300)).ok()?;
    stream.set_read_timeout(Some(Duration::from_millis(1200))).ok()?;
    stream.set_write_timeout(Some(Duration::from_millis(1200))).ok()?;
    stream.write_all(format!("GET /json HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n").as_bytes()).ok()?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
        if raw.len() > 2 * 1024 * 1024 {
            return None;
        }
    }
    if !raw.starts_with(b"HTTP/1.1 200") && !raw.starts_with(b"HTTP/1.0 200") {
        return None;
    }
    let split = raw.windows(4).position(|window| window == b"\r\n\r\n")? + 4;
    String::from_utf8(raw[split..].to_vec()).ok()
}

fn pick_page() -> Option<String> {
    let targets: Vec<TargetRaw> = serde_json::from_str(&http_json(NETEASE_PORT)?).ok()?;
    let pages: Vec<TargetRaw> = targets
        .into_iter()
        .filter(|target| target.kind == "page" && !target.ws.is_empty())
        .filter(|target| !target.url.to_ascii_lowercase().contains("subapp"))
        .collect();
    for keyword in ["pub/app.html", "orpheus", "music.163.com"] {
        if let Some(target) = pages.iter().find(|target| target.url.to_ascii_lowercase().contains(keyword)) {
            return Some(target.ws.clone());
        }
    }
    pages.first().map(|target| target.ws.clone())
}

struct Ws {
    stream: TcpStream,
    next_id: u32,
}

impl Ws {
    fn connect(url: &str) -> Option<Self> {
        let rest = url.strip_prefix("ws://")?;
        let (authority, path) = rest.find('/').map_or((rest, "/"), |index| (&rest[..index], &rest[index..]));
        let (host, port) = authority.rsplit_once(':')?;
        let port = port.parse::<u16>().ok()?;
        let ip = if host.eq_ignore_ascii_case("localhost") { Ipv4Addr::LOCALHOST } else { host.parse::<Ipv4Addr>().ok()? };
        let mut stream = TcpStream::connect_timeout(&SocketAddr::from((ip, port)), Duration::from_millis(2000)).ok()?;
        stream.set_read_timeout(Some(Duration::from_millis(2500))).ok()?;
        stream.set_write_timeout(Some(Duration::from_millis(2500))).ok()?;
        stream.write_all(format!("GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n").as_bytes()).ok()?;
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
        if !header.starts_with(b"HTTP/1.1 101") && !header.starts_with(b"HTTP/1.0 101") {
            return None;
        }
        Some(Self { stream, next_id: 1 })
    }

    fn send(&mut self, opcode: u8, payload: &[u8]) -> Option<()> {
        let mask = [0x37u8, 0xfa, 0x21, 0x3d];
        let mut frame = vec![0x80 | opcode];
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
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(index, byte)| byte ^ mask[index % 4]));
        self.stream.write_all(&frame).ok()
    }

    fn frame(&mut self) -> Option<(bool, u8, Vec<u8>)> {
        let mut head = [0u8; 2];
        self.stream.read_exact(&mut head).ok()?;
        let fin = head[0] & 0x80 != 0;
        let opcode = head[0] & 0x0f;
        let masked = head[1] & 0x80 != 0;
        let mut length = (head[1] & 0x7f) as usize;
        if length == 126 {
            let mut ext = [0u8; 2];
            self.stream.read_exact(&mut ext).ok()?;
            length = u16::from_be_bytes(ext) as usize;
        } else if length == 127 {
            let mut ext = [0u8; 8];
            self.stream.read_exact(&mut ext).ok()?;
            length = usize::try_from(u64::from_be_bytes(ext)).ok()?;
        }
        if length > 4 * 1024 * 1024 {
            return None;
        }
        let mut mask = [0u8; 4];
        if masked {
            self.stream.read_exact(&mut mask).ok()?;
        }
        let mut payload = vec![0u8; length];
        if length > 0 {
            self.stream.read_exact(&mut payload).ok()?;
        }
        if masked {
            for (index, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[index % 4];
            }
        }
        Some((fin, opcode, payload))
    }

    fn message(&mut self) -> Option<(u8, Vec<u8>)> {
        let mut payload = Vec::new();
        for _ in 0..64 {
            let (fin, opcode, data) = self.frame()?;
            match opcode {
                0x9 => {
                    self.send(0xA, &data)?;
                    continue;
                }
                0xA => continue,
                0x8 => return None,
                0x1 | 0x2 => payload = data,
                0x0 => payload.extend_from_slice(&data),
                _ => {}
            }
            if fin {
                return Some((opcode, payload));
            }
        }
        None
    }

    fn eval(&mut self, expression: &str) -> Option<Value> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.send(0x1, json!({"id": id, "method": "Runtime.evaluate", "params": {"expression": expression, "returnByValue": true, "awaitPromise": true}}).to_string().as_bytes())?;
        for _ in 0..32 {
            let (opcode, payload) = self.message()?;
            if opcode != 0x1 {
                continue;
            }
            let Ok(value) = serde_json::from_slice::<Value>(&payload) else { continue };
            if value.get("id").and_then(Value::as_u64) != Some(u64::from(id)) {
                continue;
            }
            return value.get("result")?.get("result")?.get("value").cloned();
        }
        None
    }
}

pub struct MediaEnhanceController {
    shared: Arc<Mutex<EnhanceState>>,
    active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    cmd_tx: mpsc::Sender<()>,
    worker: Option<thread::JoinHandle<()>>,
}

impl MediaEnhanceController {
    pub fn start(cfg: &AppConfig) -> Self {
        let shared = Arc::new(Mutex::new(EnhanceState { enabled: cfg.media_enhance_enabled, live: None }));
        let active = Arc::new(AtomicBool::new(cfg.media_enhance_enabled));
        let stop = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let worker = {
            let shared = Arc::clone(&shared);
            let stop = Arc::clone(&stop);
            thread::Builder::new().name("wacisland-media-cdp".into()).stack_size(256 * 1024)
                .spawn(move || worker_loop(shared, cmd_rx, stop)).ok()
        };
        Self { shared, active, stop, cmd_tx, worker }
    }
    pub fn shared(&self) -> Arc<Mutex<EnhanceState>> { Arc::clone(&self.shared) }
    pub fn active_flag(&self) -> Arc<AtomicBool> { Arc::clone(&self.active) }
    pub fn set_config(&self, cfg: &AppConfig) {
        self.active.store(cfg.media_enhance_enabled, Ordering::Relaxed);
        if let Ok(mut state) = self.shared.lock() {
            state.enabled = cfg.media_enhance_enabled;
        }
        let _ = self.cmd_tx.send(());
    }
}

impl Drop for MediaEnhanceController {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.cmd_tx.send(());
        self.worker.take();
    }
}

fn worker_loop(shared: Arc<Mutex<EnhanceState>>, cmd_rx: mpsc::Receiver<()>, stop: Arc<AtomicBool>) {
    let mut ws: Option<Ws> = None;
    while !stop.load(Ordering::Relaxed) {
        let enabled = shared.lock().map(|state| state.enabled).unwrap_or(false);
        let live = if enabled { poll_netease(&mut ws) } else { None };
        if let Ok(mut state) = shared.lock() {
            state.live = live;
        }
        let wait = if enabled { TICK } else { Duration::from_secs(2) };
        match cmd_rx.recv_timeout(wait) {
            Ok(()) => continue,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn poll_netease(ws: &mut Option<Ws>) -> Option<Live> {
    let text = eval_netease(ws)?;
    #[derive(Deserialize, Default)]
    struct Raw {
        #[serde(default)]
        title: String,
        #[serde(default)]
        pos: f64,
        #[serde(default)]
        dur: f64,
    }
    let raw: Raw = serde_json::from_str(&text).ok()?;
    if raw.title.trim().is_empty() {
        return None;
    }
    Some(Live { pos: (raw.pos + 0.5).max(0.0), dur: raw.dur.max(0.0), at: Instant::now() })
}

fn eval_netease(ws: &mut Option<Ws>) -> Option<String> {
    if let Some(connection) = ws.as_mut() {
        if let Some(value) = connection.eval(NETEASE) {
            if let Some(text) = value.as_str() {
                return Some(text.to_string());
            }
        }
        *ws = None;
    }
    let url = pick_page()?;
    let mut connection = Ws::connect(&url)?;
    let value = connection.eval(NETEASE)?;
    let text = value.as_str()?.to_string();
    *ws = Some(connection);
    Some(text)
}

const NETEASE: &str = r#"(function(){try{
var bar=document.querySelector('.default-bar-wrapper');var title='';
if(bar){var box=bar.querySelector('.main-title');if(box){var t=box.querySelector('.title');title=((t||box).textContent||'').trim();}}
var timeEl=document.querySelector('.slider-default .curtime-thumb')||document.querySelector('.curtime-thumb');
function sec(s){var p=(''+s).split(':');if(p.length===3)return(+p[0])*3600+(+p[1])*60+(+p[2]);if(p.length===2)return(+p[0])*60+(+p[1]);return 0;}
var pos=0,dur=0;
if(timeEl){var m=/^\s*([0-9:]+)\s*\/\s*([0-9:]+)\s*$/.exec((timeEl.textContent||'').trim());if(m){pos=sec(m[1]);dur=sec(m[2]);}}
return JSON.stringify({title:title,pos:pos,dur:dur});
}catch(e){return null;}})()"#;
