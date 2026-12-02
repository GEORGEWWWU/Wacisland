use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::ERROR_IO_PENDING;
use windows::Win32::Networking::WinHttp::*;

use super::{Error, Result};

const BUFFER_SIZE: usize = 32 * 1024;

struct InternetHandle(*mut c_void);

impl InternetHandle {
    fn new(handle: *mut c_void) -> Result<Self> {
        if handle.is_null() {
            return Err(windows::core::Error::from_win32().into());
        }
        Ok(Self(handle))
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
    Read(Vec<u8>),
    Failed(u32),
}

struct CallbackState {
    notify: Sender<Notification>,
    buffer: *mut [u8; BUFFER_SIZE],
}

impl Drop for CallbackState {
    fn drop(&mut self) {
        unsafe {
            drop(Box::from_raw(self.buffer));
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
    // WinHTTP delivers HANDLE_CLOSING after the last callback for this request.
    if status == WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING {
        drop(Box::from_raw(state));
        return;
    }
    let notification = match status {
        WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE => Notification::Sent,
        WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE => Notification::Headers,
        WINHTTP_CALLBACK_STATUS_READ_COMPLETE if length == 0 => Notification::Read(Vec::new()),
        WINHTTP_CALLBACK_STATUS_READ_COMPLETE if length as usize <= BUFFER_SIZE => {
            Notification::Read(
                std::slice::from_raw_parts(info.cast::<u8>(), length as usize).to_vec(),
            )
        }
        WINHTTP_CALLBACK_STATUS_REQUEST_ERROR => {
            Notification::Failed((*info.cast::<WINHTTP_ASYNC_RESULT>()).dwError)
        }
        _ => return,
    };
    let _ = (*state).notify.send(notification);
}

fn pending(result: windows::core::Result<()>) -> Result<()> {
    match result {
        Err(err) if err.code() != windows::core::HRESULT::from_win32(ERROR_IO_PENDING.0) => {
            Err(err.into())
        }
        _ => Ok(()),
    }
}

fn wait(
    rx: &Receiver<Notification>,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Notification> {
    loop {
        super::check_cancel(cancel)?;
        if Instant::now() >= deadline {
            return Err(Error::Message("连接超时，请重试。"));
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(Notification::Failed(code)) => {
                return Err(windows::core::Error::from_hresult(
                    windows::core::HRESULT::from_win32(code),
                )
                .into());
            }
            Ok(event) => return Ok(event),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(Error::Message("下载连接已断开。")),
        }
    }
}

pub(super) struct Request<'a> {
    pub host: &'a str,
    pub path: &'a str,
    pub headers: &'a [u16],
    pub limit: usize,
    pub timeout: Duration,
    #[cfg(test)]
    pub test_port: Option<u16>,
}

impl Request<'_> {
    pub fn get(
        &self,
        cancel: &AtomicBool,
        mut progress: impl FnMut(u32),
    ) -> Result<(u32, Vec<u8>)> {
        let deadline = Instant::now() + self.timeout;
        super::check_cancel(cancel)?;
        #[cfg(not(test))]
        let (port, flags) = (443, WINHTTP_FLAG_SECURE);
        #[cfg(test)]
        let (port, flags) = self.test_port.map_or((443, WINHTTP_FLAG_SECURE), |port| {
            (port, WINHTTP_OPEN_REQUEST_FLAGS(0))
        });
        // Keep production requests on HTTPS. WinHTTP's default redirect policy blocks downgrades.
        unsafe {
            let session = InternetHandle::new(WinHttpOpen(
                &HSTRING::from(concat!("Wacisland/", env!("CARGO_PKG_VERSION"))),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                WINHTTP_FLAG_ASYNC,
            ))?;
            WinHttpSetTimeouts(session.0, 10_000, 15_000, 15_000, 15_000)?;
            let server = InternetHandle::new(WinHttpConnect(
                session.0,
                &HSTRING::from(self.host),
                port,
                0,
            ))?;
            let request = InternetHandle::new(WinHttpOpenRequest(
                server.0,
                w!("GET"),
                &HSTRING::from(self.path),
                PCWSTR::null(),
                PCWSTR::null(),
                null(),
                flags,
            ))?;
            let (tx, rx) = mpsc::channel();
            let mut state = Box::new(CallbackState {
                notify: tx,
                buffer: Box::into_raw(Box::new([0; BUFFER_SIZE])),
            });
            let buffer = state.buffer.cast::<c_void>();
            let context = std::ptr::from_mut(&mut *state) as usize;
            WinHttpSetOption(
                Some(request.0),
                WINHTTP_OPTION_CONTEXT_VALUE,
                Some(&context.to_ne_bytes()),
            )?;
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
                return Err(windows::core::Error::from_win32().into());
            }
            // The request handle owns the context and read buffer from here through HANDLE_CLOSING.
            let _ = Box::into_raw(state);
            let headers = (!self.headers.is_empty()).then_some(self.headers);
            pending(WinHttpSendRequest(request.0, headers, None, 0, 0, context))?;
            if !matches!(wait(&rx, cancel, deadline)?, Notification::Sent) {
                return Err(Error::Message("发送更新请求失败。"));
            }
            pending(WinHttpReceiveResponse(request.0, null_mut()))?;
            if !matches!(wait(&rx, cancel, deadline)?, Notification::Headers) {
                return Err(Error::Message("读取更新响应失败。"));
            }
            let mut status = 0u32;
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(std::ptr::from_mut(&mut status).cast()),
                &mut 4,
                null_mut(),
            )?;
            let mut bytes = Vec::new();
            if status == 200 {
                loop {
                    pending(WinHttpReadData(
                        request.0,
                        buffer,
                        BUFFER_SIZE as u32,
                        null_mut(),
                    ))?;
                    let Notification::Read(chunk) = wait(&rx, cancel, deadline)? else {
                        return Err(Error::Message("读取更新数据失败。"));
                    };
                    if chunk.is_empty() {
                        break;
                    }
                    if bytes.len() + chunk.len() > self.limit {
                        return Err(Error::Message("更新文件大小异常。"));
                    }
                    bytes.extend_from_slice(&chunk);
                    progress(bytes.len() as u32);
                }
            }
            Ok((status, bytes))
        }
    }
}
