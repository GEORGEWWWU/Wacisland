use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use serde::Deserialize;
use serde_json::{json, Value};
use crate::config::AppConfig;
use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA1_ALG_HANDLE};
use crate::smtc::MediaSnapshot;
pub const NETEASE_PORT: u16 = 9222;
pub const KUGOU_PORT: u16 = 12233;
pub const BILIBILI_PORT: u16 = 9333;
const TICK: Duration = Duration::from_millis(500);
type Wake = Arc<(Mutex<()>, Condvar)>;
#[derive(Clone)]
struct Live {
    pos: f64,
    dur: f64,
    title: String,
}
pub struct EnhanceState {
    pub enabled: bool,
    providers: [bool; 3],
    wanted: bool,
    wanted_kugou: bool,
    wanted_bilibili: bool,
    playing: bool,
    live: Option<Live>,
    live_kugou: Option<Live>,
    live_bilibili: Option<Live>,
    wake: Wake,
}
fn normalize(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}
fn same_track(cdp: &str, smtc: &str) -> bool {
    let cdp = normalize(cdp);
    let smtc = normalize(smtc);
    !cdp.is_empty() && !smtc.is_empty() && (cdp == smtc || cdp.contains(&smtc) || smtc.contains(&cdp))
}
pub fn merge_into(base: &mut MediaSnapshot, shared: &Arc<Mutex<EnhanceState>>) {
    let Ok(mut state) = shared.lock() else { return };
    let app = base.app_id.to_ascii_lowercase();
    let is_netease = app.contains("cloudmusic");
    let is_kugou = app.contains("kugou") || app.contains("kgmusic");
    let is_bilibili = app.contains("bilibili");
    let was_wanted = (state.wanted, state.wanted_kugou, state.wanted_bilibili);
    state.playing = base.is_playing;
    state.wanted = state.enabled && state.providers[0] && is_netease && base.has_session;
    state.wanted_kugou = state.enabled && state.providers[1] && is_kugou && base.has_session;
    state.wanted_bilibili = state.enabled && state.providers[2] && is_bilibili && base.has_session;
    if (state.wanted && !was_wanted.0) || (state.wanted_kugou && !was_wanted.1) || (state.wanted_bilibili && !was_wanted.2) {
        state.wake.1.notify_all();
    }
    let live = if state.wanted { state.live.clone() }
        else if state.wanted_kugou { state.live_kugou.clone() }
        else if state.wanted_bilibili { state.live_bilibili.clone() }
        else { None };
    let Some(live) = live else { return };
    if !same_track(&live.title, &base.title) { return; }
    let mut position = live.pos;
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
    let split = raw.windows(4).position(|window| window == b"\r\n\r\n")? + 4;
    let head = String::from_utf8_lossy(&raw[..split]).to_ascii_lowercase();
    if !head.starts_with("http/1.1 200") && !head.starts_with("http/1.0 200") {
        return None;
    }
    let body = raw[split..].to_vec();
    if head.contains("transfer-encoding: chunked") {
        decode_chunked(&body)
    } else {
        String::from_utf8(body).ok()
    }
}
fn decode_chunked(body: &[u8]) -> Option<String> {
    let mut out = Vec::new();
    let mut rest = body;
    loop {
        let line_end = rest.windows(2).position(|window| window == b"\r\n")?;
        let size = usize::from_str_radix(std::str::from_utf8(&rest[..line_end]).ok()?.trim(), 16).ok()?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            break;
        }
        if rest.len() < size {
            return None;
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[(size + 2).min(rest.len())..];
    }
    String::from_utf8(out).ok()
}
fn pick_page_for(port: u16, require: &[&str], exclude: &[&str], include: &[&str]) -> Option<String> {
    let targets: Vec<TargetRaw> = serde_json::from_str(&http_json(port)?).ok()?;
    let pages: Vec<TargetRaw> = targets
        .into_iter()
        .filter(|target| target.kind == "page" && !target.ws.is_empty())
        .filter(|target| {
            let url = target.url.to_ascii_lowercase();
            require.iter().any(|keyword| url.contains(&keyword.to_ascii_lowercase()))
                && !exclude.iter().any(|keyword| url.contains(&keyword.to_ascii_lowercase()))
        })
        .collect();
    for keyword in include {
        let keyword = keyword.to_ascii_lowercase();
        if let Some(target) = pages.iter().find(|target| target.url.to_ascii_lowercase().contains(&keyword)) {
            return Some(target.ws.clone());
        }
    }
    pages.first().map(|target| target.ws.clone())
}
fn pick_page() -> Option<String> {
    let targets: Vec<TargetRaw> = serde_json::from_str(&http_json(NETEASE_PORT)?).ok()?;
    let pages: Vec<TargetRaw> = targets
        .into_iter()
        .filter(|target| target.kind == "page" && !target.ws.is_empty())
        .filter(|target| {
            let url = target.url.to_ascii_lowercase();
            (url.contains("music.163.com") || url.contains("orpheus")) && !url.contains("subapp")
        })
        .collect();
    for keyword in ["pub/app.html", "orpheus"] {
        if let Some(target) = pages.iter().find(|target| target.url.to_ascii_lowercase().contains(keyword)) {
            return Some(target.ws.clone());
        }
    }
    pages.first().map(|target| target.ws.clone())
}
fn random_bytes(len: usize) -> Vec<u8> {
    let mut seed = SystemTime::now().duration_since(UNIX_EPOCH).map(|time| time.as_nanos() as u64).unwrap_or(0x9E37_79B9_7F4A_7C15);
    (0..len)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 24) as u8
        })
        .collect()
}
fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        out.push(TABLE[(b[0] >> 2) as usize] as char);
        out.push(TABLE[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(b[2] & 63) as usize] as char } else { '=' });
    }
    out
}
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut out = [0u8; 20];
    unsafe {
        let _ = BCryptHash(BCRYPT_SHA1_ALG_HANDLE, None, data, &mut out);
    }
    out
}
struct Ws {
    stream: TcpStream,
    next_id: u32,
    mask: [u8; 4],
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
        let key = base64(&random_bytes(16));
        stream.write_all(format!("GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").as_bytes()).ok()?;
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
        let head = String::from_utf8_lossy(&header).to_ascii_lowercase();
        if !head.starts_with("http/1.1 101") && !head.starts_with("http/1.0 101") {
            return None;
        }
        let expected = format!("{}258EAFA5-E914-47DA-95CA-C5AB0DC85B11", key);
        let accept = base64(&sha1(expected.as_bytes()));
        if !head.contains(&format!("sec-websocket-accept: {}", accept.to_ascii_lowercase())) {
            return None;
        }
        let mask = random_bytes(4);
        Some(Self { stream, next_id: 1, mask: [mask[0], mask[1], mask[2], mask[3]] })
    }
    fn send(&mut self, opcode: u8, payload: &[u8]) -> Option<()> {
        let mask = self.mask;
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
struct Player {
    ws: Option<Ws>,
    sec: f64,
    sec_at: Instant,
}
impl Player {
    fn new() -> Self { Self { ws: None, sec: -1.0, sec_at: Instant::now() } }
    fn reset(&mut self) {
        self.ws = None;
        self.sec = -1.0;
    }
    fn poll(&mut self, now: Instant) -> Option<Live> {
        let text = self.eval_netease()?;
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
        if raw.title.trim().is_empty() || raw.pos < 0.0 {
            self.reset();
            return None;
        }
        if raw.pos != self.sec {
            self.sec = raw.pos;
            self.sec_at = now;
        }
        let fraction = now.saturating_duration_since(self.sec_at).as_secs_f64();
        if fraction > 2.0 {
            return None;
        }
        Some(Live { pos: raw.pos + fraction.min(0.95), dur: raw.dur.max(0.0), title: raw.title })
    }
    fn eval_kugou(&mut self) -> Option<String> {
        if let Some(connection) = self.ws.as_mut() {
            if let Some(value) = connection.eval(KUGOU) {
                if let Some(text) = value.as_str() {
                    return Some(text.to_string());
                }
            }
            self.ws = None;
        }
        let url = pick_page_for(KUGOU_PORT, &["kugou", "desktop-popup"], &[], &["desktop-popup", "kugou"])?;
        let mut connection = Ws::connect(&url)?;
        let value = connection.eval(KUGOU)?;
        let text = value.as_str()?.to_string();
        self.ws = Some(connection);
        Some(text)
    }
    fn poll_kugou(&mut self) -> Option<Live> {
        let text = self.eval_kugou()?;
        let value: Value = serde_json::from_str(&text).ok()?;
        let title = value.get("filename").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if title.is_empty() { self.reset(); return None; }
        let number = |key: &str| -> f64 {
            value.get(key).map_or(0.0, |raw| raw.as_f64().or_else(|| raw.as_str().and_then(|text| text.trim().parse().ok())).unwrap_or(0.0))
        };
        let dur_ms = number("duration").max(0.0);
        let raw = number("progress").max(0.0);
        let pos_ms = if dur_ms > 0.0 && raw > dur_ms * 2.0 { raw / 10_000.0 } else { raw };
        Some(Live { pos: (pos_ms / 1000.0).max(0.0), dur: dur_ms / 1000.0, title })
    }
    fn eval_bilibili(&mut self) -> Option<String> {
        if let Some(connection) = self.ws.as_mut() {
            if let Some(value) = connection.eval(BILIBILI) {
                if let Some(text) = value.as_str() { return Some(text.to_string()); }
            }
            self.ws = None;
        }
        let url = pick_page_for(BILIBILI_PORT, &["bilibili"], &[], &["player.html", "index.html"])?;
        let mut connection = Ws::connect(&url)?;
        let value = connection.eval(BILIBILI)?;
        let text = value.as_str()?.to_string();
        self.ws = Some(connection);
        Some(text)
    }
    fn poll_bilibili(&mut self) -> Option<Live> {
        let text = self.eval_bilibili()?;
        #[derive(Deserialize, Default)]
        struct Raw { #[serde(default)] has: bool, #[serde(default)] pos: f64, #[serde(default)] dur: f64, #[serde(default)] title: String }
        let raw: Raw = serde_json::from_str(&text).ok()?;
        if !raw.has || !raw.dur.is_finite() || raw.dur <= 0.0 { self.reset(); return None; }
        Some(Live { pos: raw.pos.max(0.0), dur: raw.dur, title: raw.title })
    }
    fn eval_netease(&mut self) -> Option<String> {
        if let Some(connection) = self.ws.as_mut() {
            if let Some(value) = connection.eval(NETEASE) {
                if let Some(text) = value.as_str() {
                    return Some(text.to_string());
                }
            }
            self.ws = None;
        }
        let url = match pick_page() {
            Some(url) => url,
            None => {
                static LAST: Mutex<Option<Instant>> = Mutex::new(None);
                if let Ok(mut last) = LAST.lock() {
                    if last.is_none_or(|at| at.elapsed() > Duration::from_secs(15)) {
                        *last = Some(Instant::now());
                        crate::logger::warn("MEDIA", "网易云 CDP 连接失败：端口未开或未找到 orpheus 页面");
                    }
                }
                return None;
            }
        };
        let mut connection = Ws::connect(&url)?;
        crate::logger::info("MEDIA", &format!("网易云 CDP 已连接: {url}"));
        let value = connection.eval(NETEASE)?;
        let text = value.as_str()?.to_string();
        self.ws = Some(connection);
        Some(text)
    }
}
pub struct MediaEnhanceController {
    shared: Arc<Mutex<EnhanceState>>,
    active: Arc<AtomicBool>,
    worker: Mutex<Option<Worker>>,
}
struct Worker {
    stop: Arc<AtomicBool>,
    handle: thread::JoinHandle<()>,
}
fn wake_wait(wake: &Wake, timeout: Duration) {
    if let Ok(guard) = wake.0.lock() {
        let _ = wake.1.wait_timeout(guard, timeout);
    }
}
impl MediaEnhanceController {
    pub fn start(cfg: &AppConfig) -> Self {
        let wake: Wake = Arc::new((Mutex::new(()), Condvar::new()));
        let shared = Arc::new(Mutex::new(EnhanceState {
            enabled: cfg.media_enhance_enabled,
            providers: [cfg.media_enhance_netease, cfg.media_enhance_kugou, cfg.media_enhance_bilibili],
            wanted: false,
            wanted_kugou: false,
            wanted_bilibili: false,
            playing: false,
            live: None,
            live_kugou: None,
            live_bilibili: None,
            wake,
        }));
        let active = Arc::new(AtomicBool::new(cfg.media_enhance_enabled));
        let controller = Self { shared, active, worker: Mutex::new(None) };
        if cfg.media_enhance_enabled {
            controller.ensure_worker();
        }
        controller
    }
    pub fn shared(&self) -> Arc<Mutex<EnhanceState>> { Arc::clone(&self.shared) }
    pub fn active_flag(&self) -> Arc<AtomicBool> { Arc::clone(&self.active) }
    fn notify(&self) {
        if let Ok(state) = self.shared.lock() {
            state.wake.1.notify_all();
        }
    }
    fn ensure_worker(&self) {
        let Ok(mut slot) = self.worker.lock() else { return };
        if slot.is_some() { return; }
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::clone(&self.shared);
        let worker_stop = Arc::clone(&stop);
        if let Ok(handle) = thread::Builder::new().name("wacisland-media-cdp".into()).stack_size(128 * 1024)
            .spawn(move || worker_loop(shared, worker_stop)) {
            *slot = Some(Worker { stop, handle });
        }
    }
    fn stop_worker(&self, join: bool) {
        let Ok(mut slot) = self.worker.lock() else { return };
        let Some(worker) = slot.take() else { return };
        worker.stop.store(true, Ordering::Relaxed);
        self.notify();
        if join { let _ = worker.handle.join(); }
    }
    pub fn set_config(&self, cfg: &AppConfig) {
        self.active.store(cfg.media_enhance_enabled, Ordering::Relaxed);
        if let Ok(mut state) = self.shared.lock() {
            state.enabled = cfg.media_enhance_enabled;
            state.providers = [cfg.media_enhance_netease, cfg.media_enhance_kugou, cfg.media_enhance_bilibili];
            if !cfg.media_enhance_enabled {
                state.live = None;
                state.live_kugou = None;
                state.live_bilibili = None;
            }
        }
        if cfg.media_enhance_enabled { self.ensure_worker() } else { self.stop_worker(true) }
        self.notify();
    }
}
impl Drop for MediaEnhanceController {
    fn drop(&mut self) {
        self.stop_worker(false);
    }
}
fn worker_loop(shared: Arc<Mutex<EnhanceState>>, stop: Arc<AtomicBool>) {
    let mut player = Player::new();
    let mut kugou = Player::new();
    let mut bilibili = Player::new();
    let wake = shared.lock().map(|state| Arc::clone(&state.wake)).unwrap_or_else(|_| Arc::new((Mutex::new(()), Condvar::new())));
    while !stop.load(Ordering::Relaxed) {
        let (enabled, wanted, kugou_wanted, bilibili_wanted, playing) = shared.lock()
            .map(|state| (state.enabled, state.wanted, state.wanted_kugou, state.wanted_bilibili, state.playing))
            .unwrap_or((false, false, false, false, false));
        if !enabled || (!wanted && !kugou_wanted && !bilibili_wanted) {
            player.reset();
            kugou.reset();
            bilibili.reset();
            if let Ok(mut state) = shared.lock() {
                state.live = None;
                state.live_kugou = None;
                state.live_bilibili = None;
            }
            wake_wait(&wake, Duration::from_secs(30));
            continue;
        }
        let now = Instant::now();
        let live = if wanted { player.poll(now) } else { player.reset(); None };
        let live_kugou = if kugou_wanted { kugou.poll_kugou() } else { kugou.reset(); None };
        let live_bilibili = if bilibili_wanted { bilibili.poll_bilibili() } else { bilibili.reset(); None };
        if let Ok(mut state) = shared.lock() {
            state.live = live;
            state.live_kugou = live_kugou;
            state.live_bilibili = live_bilibili;
        }
        wake_wait(&wake, if playing { TICK } else { Duration::from_secs(2) });
    }
    player.reset();
    kugou.reset();
    bilibili.reset();
}
const NETEASE: &str = r#"(function(){try{
var bar=document.querySelector('.default-bar-wrapper');var title='';
if(bar){var box=bar.querySelector('.main-title');if(box){var t=box.querySelector('.title');title=((t||box).textContent||'').trim();}}
var timeEl=document.querySelector('.slider-default .curtime-thumb')||document.querySelector('.curtime-thumb');
function sec(s){var p=(''+s).split(':');if(p.length===3)return(+p[0])*3600+(+p[1])*60+(+p[2]);if(p.length===2)return(+p[0])*60+(+p[1]);return -1;}
var pos=-1,dur=0;
if(timeEl){var m=/^\s*([0-9:]+)\s*\/\s*([0-9:]+)\s*$/.exec((timeEl.textContent||'').trim());if(m){pos=sec(m[1]);dur=sec(m[2]);}}
return JSON.stringify({title:title,pos:pos,dur:dur});
}catch(e){return null;}})()"#;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn websocket_accept_matches_rfc6455_example() {
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let accept = base64(&sha1(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes()));
        assert_eq!(accept, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }
    #[test]
    fn chunked_body_is_decoded() {
        assert_eq!(decode_chunked(b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n").as_deref(), Some("Wikipedia"));
    }
    #[test]
    fn track_identity_requires_a_match() {
        assert!(same_track("晴天 - 周杰伦", "晴天"));
        assert!(!same_track("七里香", "晴天"));
    }
}
const KUGOU: &str = r#"new Promise(function(resolve){
var name='wacislandCdp_'+Date.now()+'_'+Math.floor(Math.random()*1e5);var done=false;
function cleanup(){try{delete window[name];}catch(e){}}
window[name]=function(data){if(done)return;done=true;cleanup();resolve(typeof data==='string'?data:JSON.stringify(data));};
try{window.external.SuperCall(864,JSON.stringify({callback:name}));}catch(e){done=true;cleanup();resolve('');}
setTimeout(function(){if(done)return;done=true;cleanup();resolve('');},2000);})"#;
const BILIBILI: &str = r#"(function(){try{var vids=document.querySelectorAll('video');var v=null;for(var i=0;i<vids.length;i++){var c=vids[i];if(!isFinite(c.duration)||c.duration<=0)continue;if(v===null||(!c.paused&&v.paused)||(c.paused===v.paused&&c.duration>v.duration))v=c;}if(!v)return '{"has":false}';return JSON.stringify({has:true,pos:v.currentTime,dur:v.duration,title:document.title||''});}catch(e){return '{"has":false}'};})()"#;
