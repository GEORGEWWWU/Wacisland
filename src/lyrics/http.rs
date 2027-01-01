use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::ERROR_IO_PENDING;
use windows::Win32::Networking::WinHttp::*;

const BUFFER_SIZE: usize = 8 * 1024;
const MAX_RESPONSE_BYTES: usize = 512 * 1024;

pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/125.0.0.0 Safari/537.36";

struct InternetHandle(*mut c_void);

impl InternetHandle {
    fn new(handle: *mut c_void) -> Option<Self> {
        if handle.is_null() {
            None
        } else {
            Some(Self(handle))
        }
    }
}

impl Drop for InternetHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

enum Notification {
    Sent,
    Headers,
    Read(usize),
    Failed,
}

struct CallbackState {
    notify: Sender<Notification>,
    buffer: *mut [u8; BUFFER_SIZE],
    // 异步 WinHttpSendRequest 的 lpOptional 须持续有效至 HANDLE_CLOSING
    request_body: Option<*mut [u8]>,
}

impl Drop for CallbackState {
    fn drop(&mut self) {
        unsafe {
            drop(Box::from_raw(self.buffer));
            if let Some(body) = self.request_body {
                drop(Box::from_raw(body));
            }
        }
    }
}

struct PendingState(*mut CallbackState);

impl Drop for PendingState {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                drop(Box::from_raw(self.0));
            }
        }
    }
}

unsafe extern "system" fn callback(
    _: *mut c_void,
    context: usize,
    status: u32,
    info: *mut c_void,
    length: u32,
) {
    if context == 0 {
        return;
    }
    let state = context as *mut CallbackState;
    if status == WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING {
        drop(Box::from_raw(state));
        return;
    }
    let notification = match status {
        WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE => Notification::Sent,
        WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE => Notification::Headers,
        WINHTTP_CALLBACK_STATUS_READ_COMPLETE if length == 0 => Notification::Read(0),
        WINHTTP_CALLBACK_STATUS_READ_COMPLETE if length as usize <= BUFFER_SIZE => {
            let _ = info;
            Notification::Read(length as usize)
        }
        WINHTTP_CALLBACK_STATUS_REQUEST_ERROR => Notification::Failed,
        _ => return,
    };
    let _ = (*state).notify.send(notification);
}

fn pending(result: windows::core::Result<()>) -> bool {
    match result {
        Ok(()) => true,
        Err(err) => err.code() == windows::core::HRESULT::from_win32(ERROR_IO_PENDING.0),
    }
}

fn wait_event(
    rx: &Receiver<Notification>,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<Notification> {
    loop {
        if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return None;
        }
        let remain = deadline.saturating_duration_since(Instant::now());
        let step = remain.min(Duration::from_millis(35));
        match rx.recv_timeout(step) {
            Ok(Notification::Failed) => return None,
            Ok(event) => return Some(event),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return None,
        }
    }
}

pub enum StreamAction {
    Continue,
    Stop,
}

pub fn http_get(
    host: &str,
    path: &str,
    headers: &str,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<(u32, Vec<u8>)> {
    http_request("GET", host, 443, true, path, headers, None, cancel, deadline, MAX_RESPONSE_BYTES, 2900)
}

pub fn http_get_with_limit(
    host: &str, port: u16, secure: bool, path: &str, headers: &str, cancel: &AtomicBool, deadline: Instant, max_bytes: usize,
) -> Option<(u32, Vec<u8>)> {
    http_request("GET", host, port, secure, path, headers, None, cancel, deadline, max_bytes, 15_000)
}

/// 流式 GET：启用 WinHTTP gzip/deflate 自动解压，按 8KB 分块回调，可返回 Stop 提前中止连接。
#[allow(clippy::too_many_arguments)]
pub fn http_get_stream(
    host: &str,
    port: u16,
    secure: bool,
    path: &str,
    headers: &str,
    cancel: &AtomicBool,
    deadline: Instant,
    max_bytes: usize,
    mut on_chunk: impl FnMut(&[u8]) -> StreamAction,
) -> Option<u32> {
    http_request_inner(
        "GET",
        host,
        port,
        secure,
        path,
        headers,
        None,
        cancel,
        deadline,
        max_bytes,
        15_000,
        true,
        Some(&mut on_chunk),
    )
    .map(|(st, _)| st)
}

pub fn http_post(
    host: &str,
    path: &str,
    headers: &str,
    body: &[u8],
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<(u32, Vec<u8>)> {
    http_request("POST", host, 443, true, path, headers, Some(body), cancel, deadline, MAX_RESPONSE_BYTES, 2900)
}

pub fn http_post_local(
    host: &str,
    port: u16,
    secure: bool,
    path: &str,
    headers: &str,
    body: &[u8],
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<(u32, Vec<u8>)> {
    http_request("POST", host, port, secure, path, headers, Some(body), cancel, deadline, MAX_RESPONSE_BYTES, 3000)
}

#[allow(clippy::too_many_arguments)]
fn http_request(
    method: &str,
    host: &str,
    port: u16,
    secure: bool,
    path: &str,
    headers: &str,
    body: Option<&[u8]>,
    cancel: &AtomicBool,
    deadline: Instant,
    max_response_bytes: usize,
    max_stage_timeout_ms: u128,
) -> Option<(u32, Vec<u8>)> {
    http_request_inner(
        method,
        host,
        port,
        secure,
        path,
        headers,
        body,
        cancel,
        deadline,
        max_response_bytes,
        max_stage_timeout_ms,
        false,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn http_request_inner(
    method: &str,
    host: &str,
    port: u16,
    secure: bool,
    path: &str,
    headers: &str,
    body: Option<&[u8]>,
    cancel: &AtomicBool,
    deadline: Instant,
    max_response_bytes: usize,
    max_stage_timeout_ms: u128,
    enable_decompression: bool,
    mut stream_cb: Option<&mut dyn FnMut(&[u8]) -> StreamAction>,
) -> Option<(u32, Vec<u8>)> {
    if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
        return None;
    }
    let remain_ms = deadline
        .saturating_duration_since(Instant::now())
        .as_millis()
        .clamp(250, max_stage_timeout_ms) as i32;

    unsafe {
        let session = InternetHandle::new(WinHttpOpen(
            &HSTRING::from(USER_AGENT),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            WINHTTP_FLAG_ASYNC,
        ))?;
        let _ = WinHttpSetTimeouts(session.0, remain_ms, remain_ms, remain_ms, remain_ms);
        let server = InternetHandle::new(WinHttpConnect(
            session.0,
            &HSTRING::from(host),
            port,
            0,
        ))?;
        let verb = if method == "POST" { w!("POST") } else { w!("GET") };
        let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let request = InternetHandle::new(WinHttpOpenRequest(
            server.0,
            verb,
            &HSTRING::from(path),
            PCWSTR::null(),
            PCWSTR::null(),
            null(),
            flags,
        ))?;

        if enable_decompression {
            // 仅在流式请求启用原生 gzip/deflate 自动解压，降低网络传输与延迟
            let decomp: u32 = WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE;
            let _ = WinHttpSetOption(
                Some(request.0),
                WINHTTP_OPTION_DECOMPRESSION,
                Some(&decomp.to_ne_bytes()),
            );
        }

        let (tx, rx) = mpsc::channel();
        let (request_body_raw, body_len) = match body {
            Some(b) if !b.is_empty() => {
                let len = u32::try_from(b.len()).ok()?;
                (Some(Box::into_raw(Box::<[u8]>::from(b))), len)
            }
            _ => (None, 0),
        };
        let buffer_ptr = Box::into_raw(Box::new([0u8; BUFFER_SIZE]));
        let state_guard = PendingState(Box::into_raw(Box::new(CallbackState {
            notify: tx,
            buffer: buffer_ptr,
            request_body: request_body_raw,
        })));
        let buffer = buffer_ptr.cast::<c_void>();
        let body_ptr = request_body_raw.map(|p| (p as *const u8).cast::<c_void>());
        let context = state_guard.0 as usize;
        if WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_CONTEXT_VALUE,
            Some(&context.to_ne_bytes()),
        )
        .is_err()
        {
            return None;
        }
        let previous = WinHttpSetStatusCallback(
            request.0,
            Some(callback),
            WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE
                | WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE
                | WINHTTP_CALLBACK_STATUS_READ_COMPLETE
                | WINHTTP_CALLBACK_STATUS_REQUEST_ERROR
                | WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING,
            0,
        );
        if previous.is_some_and(|f| f as usize == usize::MAX) {
            return None;
        }
        // 回调注册成功后所有权移交 HANDLE_CLOSING 回调释放
        std::mem::forget(state_guard);

        let header_wide: Vec<u16> = headers.encode_utf16().collect();
        let header_slice = (!header_wide.is_empty()).then_some(header_wide.as_slice());
        if !pending(WinHttpSendRequest(
            request.0,
            header_slice,
            body_ptr,
            body_len,
            body_len,
            context,
        )) {
            return None;
        }
        if !matches!(wait_event(&rx, cancel, deadline)?, Notification::Sent) {
            return None;
        }
        if !pending(WinHttpReceiveResponse(request.0, null_mut())) {
            return None;
        }
        if !matches!(wait_event(&rx, cancel, deadline)?, Notification::Headers) {
            return None;
        }
        let mut status = 0u32;
        if WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(std::ptr::from_mut(&mut status).cast()),
            &mut 4,
            null_mut(),
        )
        .is_err()
        {
            return None;
        }
        let mut bytes = Vec::new();
        if status == 200 {
            if let Some(cb) = stream_cb.as_deref_mut() {
                let mut total_read = 0usize;
                loop {
                    if !pending(WinHttpReadData(
                        request.0,
                        buffer,
                        BUFFER_SIZE as u32,
                        null_mut(),
                    )) {
                        return None;
                    }
                    let Notification::Read(n) = wait_event(&rx, cancel, deadline)? else {
                        return None;
                    };
                    if n == 0 {
                        break;
                    }
                    let chunk = std::slice::from_raw_parts(buffer_ptr.cast::<u8>(), n);
                    if matches!(cb(chunk), StreamAction::Stop) {
                        break;
                    }
                    total_read = total_read.saturating_add(n);
                    if total_read >= max_response_bytes {
                        break;
                    }
                }
            } else {
                const MAX_INITIAL_PREALLOC_BYTES: usize = 128 * 1024;
                let mut cl_buf = [0u16; 32];
                let mut cl_bytes = (cl_buf.len() * std::mem::size_of::<u16>()) as u32;
                let expected_len = if WinHttpQueryHeaders(
                    request.0,
                    WINHTTP_QUERY_CONTENT_LENGTH,
                    PCWSTR::null(),
                    Some(cl_buf.as_mut_ptr().cast()),
                    &mut cl_bytes,
                    null_mut(),
                )
                .is_ok()
                {
                    let units = (cl_bytes as usize / std::mem::size_of::<u16>()).min(cl_buf.len());
                    parse_content_length_utf16(&cl_buf[..units])
                } else {
                    None
                };
                if let Some(len) = expected_len {
                    if len > max_response_bytes {
                        return None;
                    }
                    // 预分配封顶 128KB，防止服务端虚报超大 Content-Length 触发瞬间内存峰值
                    bytes = Vec::with_capacity(len.min(MAX_INITIAL_PREALLOC_BYTES));
                }
                loop {
                    if !pending(WinHttpReadData(
                        request.0,
                        buffer,
                        BUFFER_SIZE as u32,
                        null_mut(),
                    )) {
                        return None;
                    }
                    let Notification::Read(n) = wait_event(&rx, cancel, deadline)? else {
                        return None;
                    };
                    if n == 0 {
                        break;
                    }
                    if bytes.len() + n > max_response_bytes {
                        return None;
                    }
                    let chunk = std::slice::from_raw_parts(buffer_ptr.cast::<u8>(), n);
                    bytes.extend_from_slice(chunk);
                }
            }
        }
        Some((status, bytes))
    }
}

fn parse_content_length_utf16(units: &[u16]) -> Option<usize> {
    let is_trim = |u: &u16| *u == 0 || matches!(*u, 0x20 | 0x09 | 0x0D | 0x0A);
    let start = units.iter().position(|u| !is_trim(u))?;
    let end = units.iter().rposition(|u| !is_trim(u))?;
    let mut parsed = 0usize;
    for &u in &units[start..=end] {
        if (b'0' as u16..=b'9' as u16).contains(&u) {
            parsed = parsed
                .checked_mul(10)
                .and_then(|v| v.checked_add((u - b'0' as u16) as usize))
                .unwrap_or(usize::MAX);
        } else {
            return None;
        }
    }
    Some(parsed)
}

pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{parse_content_length_utf16, url_encode};

    #[test]
    fn url_encodes_utf8_and_reserved_chars() {
        assert_eq!(url_encode("晴天"), "%E6%99%B4%E5%A4%A9");
        assert_eq!(url_encode("a b&c=d"), "a%20b%26c%3Dd");
        assert_eq!(url_encode("Hello_World-1.0~"), "Hello_World-1.0~");
    }

    #[test]
    fn parses_utf16_content_length_safely() {
        let to_u16 = |s: &str| -> Vec<u16> { s.encode_utf16().collect() };
        assert_eq!(parse_content_length_utf16(&to_u16("4096\0")), Some(4096));
        assert_eq!(parse_content_length_utf16(&to_u16("  123456 \r\n")), Some(123_456));
        assert_eq!(parse_content_length_utf16(&to_u16("99999999999999999999999999")), Some(usize::MAX));
        assert_eq!(parse_content_length_utf16(&to_u16("")), None);
        assert_eq!(parse_content_length_utf16(&to_u16("12ab")), None);
        assert_eq!(parse_content_length_utf16(&to_u16("100 200")), None);
        assert_eq!(parse_content_length_utf16(&to_u16("10\t20")), None);
    }

    #[test]
    fn callback_state_keeps_request_body_raw_pointer_valid_until_drop() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let payload = b"s=hello&type=1";
        let body_raw = Box::into_raw(Box::<[u8]>::from(&payload[..]));
        let body_ptr = body_raw as *const u8;
        let raw = Box::into_raw(Box::new(super::CallbackState {
            notify: tx,
            buffer: Box::into_raw(Box::new([0u8; super::BUFFER_SIZE])),
            request_body: Some(body_raw),
        }));
        unsafe {
            let view = std::slice::from_raw_parts(body_ptr, payload.len());
            assert_eq!(view, payload);
            drop(Box::from_raw(raw));
        }
    }
}
