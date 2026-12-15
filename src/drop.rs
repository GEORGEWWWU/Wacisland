use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows::core::{implement, Error, Result, PCWSTR};
use windows::Win32::Foundation::{
    BOOL, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HWND, LPARAM, POINTL,
    S_OK, WPARAM,
};
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, RegisterDragDrop,
    ReleaseStgMedium, RevokeDragDrop, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK,
    DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MK_RBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, DragQueryFileW, ILCreateFromPathW, ILFree,
    SHCreateShellItemArrayFromIDLists, HDROP,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

/// Posted to the island window whenever an OLE drag-in event is queued.
pub const WM_APP_FILE_DROP: u32 = 0x8000 + 207;

const CF_HDROP_ID: u16 = 15;

/// File paths and pointer metadata delivered when files are dropped onto the island.
/// Records source paths only — never reads, copies, locks, or alters the files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropPayload {
    pub paths: Vec<PathBuf>,
    pub screen_pos: (i32, i32),
    pub key_state: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropEvent {
    Enter {
        screen_pos: (i32, i32),
        key_state: u32,
        has_files: bool,
    },
    Over {
        screen_pos: (i32, i32),
        key_state: u32,
    },
    Leave,
    Drop(DropPayload),
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropAction {
    None,
    Copy,
    Move,
    Link,
}

/// Extension interface for island drop consumers (file relay, plugin installer, screenshot staging).
#[allow(dead_code)]
pub trait DropHandler {
    fn on_drag_hover(&mut self, _has_files: bool, _screen_pos: (i32, i32)) -> DropAction {
        DropAction::None
    }
    fn on_drag_leave(&mut self) {}
    /// Return `true` if the dropped payload was consumed and should not fall through.
    fn on_drop(&mut self, payload: &DropPayload) -> bool;
}

/// Thread-safe event queue decoupling OLE `IDropTarget` callbacks from `IslandWindow` borrows.
#[derive(Clone, Default)]
pub struct DropQueue {
    inner: Arc<Mutex<VecDeque<DropEvent>>>,
}

impl DropQueue {
    pub fn push(&self, event: DropEvent) {
        if let Ok(mut q) = self.inner.lock() {
            if matches!(event, DropEvent::Over { .. })
                && matches!(q.back(), Some(DropEvent::Over { .. }))
            {
                *q.back_mut().unwrap() = event;
            } else {
                q.push_back(event);
            }
        }
    }

    pub fn drain(&self) -> Vec<DropEvent> {
        self.inner
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default()
    }
}

/// Dispatches queued drop events to registered handlers in priority order.
#[derive(Default)]
pub struct DropRouter {
    handlers: Vec<Box<dyn DropHandler>>,
    hovering: bool,
}

impl DropRouter {
    #[allow(dead_code)]
    pub fn register(&mut self, handler: Box<dyn DropHandler>) {
        self.handlers.push(handler);
    }

    pub fn is_hovering(&self) -> bool {
        self.hovering
    }

    /// Processes all pending drop events; returns any unhandled payloads for logging/fallback.
    pub fn dispatch(&mut self, queue: &DropQueue) -> Vec<DropPayload> {
        let mut unhandled = Vec::new();
        for ev in queue.drain() {
            match ev {
                DropEvent::Enter {
                    screen_pos,
                    has_files,
                    ..
                } => {
                    self.hovering = has_files;
                    for h in &mut self.handlers {
                        let _ = h.on_drag_hover(has_files, screen_pos);
                    }
                }
                DropEvent::Over { screen_pos, .. } => {
                    for h in &mut self.handlers {
                        let _ = h.on_drag_hover(self.hovering, screen_pos);
                    }
                }
                DropEvent::Leave => {
                    self.hovering = false;
                    for h in &mut self.handlers {
                        h.on_drag_leave();
                    }
                }
                DropEvent::Drop(payload) => {
                    self.hovering = false;
                    let mut consumed = false;
                    for h in &mut self.handlers {
                        if h.on_drop(&payload) {
                            consumed = true;
                            break;
                        }
                    }
                    if !consumed {
                        unhandled.push(payload);
                    }
                }
            }
        }
        unhandled
    }
}

/// RAII registration guard: revokes the window's OLE `IDropTarget` before destruction.
pub struct DropTargetGuard {
    hwnd: HWND,
}

impl DropTargetGuard {
    pub fn register(hwnd: HWND) -> Result<(Self, DropQueue)> {
        let queue = DropQueue::default();
        let target: IDropTarget = IslandDropTarget {
            hwnd_raw: hwnd.0 as isize,
            queue: queue.clone(),
            has_files: AtomicBool::new(false),
        }
        .into();
        unsafe {
            RegisterDragDrop(hwnd, &target)?;
        }
        Ok((Self { hwnd }, queue))
    }
}

impl Drop for DropTargetGuard {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = RevokeDragDrop(self.hwnd);
            }
        }
    }
}

fn hdrop_formatetc() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP_ID,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// Never returns `DROPEFFECT_MOVE` on drop-in so Explorer/source apps never alter source files.
fn pick_non_destructive_effect(allowed: DROPEFFECT, accept: bool) -> DROPEFFECT {
    if !accept {
        return DROPEFFECT_NONE;
    }
    if (allowed.0 & DROPEFFECT_LINK.0) != 0 {
        DROPEFFECT_LINK
    } else if (allowed.0 & DROPEFFECT_COPY.0) != 0 {
        DROPEFFECT_COPY
    } else {
        DROPEFFECT_NONE
    }
}

fn has_hdrop(data: Option<&IDataObject>) -> bool {
    let Some(obj) = data else {
        return false;
    };
    let fmt = hdrop_formatetc();
    unsafe { obj.QueryGetData(&fmt).is_ok() }
}

fn extract_hdrop_paths(data: Option<&IDataObject>) -> Vec<PathBuf> {
    let Some(obj) = data else {
        return Vec::new();
    };
    let fmt = hdrop_formatetc();
    let Ok(mut medium) = (unsafe { obj.GetData(&fmt) }) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    unsafe {
        if medium.tymed == TYMED_HGLOBAL.0 as u32 && !medium.u.hGlobal.0.is_null() {
            let hdrop = HDROP(medium.u.hGlobal.0);
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            let mut buf = Vec::<u16>::new();
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None) as usize;
                if len == 0 {
                    continue;
                }
                buf.resize(len + 1, 0);
                let written = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
                if written > 0 {
                    paths.push(PathBuf::from(OsString::from_wide(&buf[..written])));
                }
            }
        }
        ReleaseStgMedium(&mut medium);
    }
    paths
}

#[implement(IDropTarget)]
struct IslandDropTarget {
    hwnd_raw: isize,
    queue: DropQueue,
    has_files: AtomicBool,
}

impl IslandDropTarget {
    fn notify(&self, event: DropEvent) {
        self.queue.push(event);
        unsafe {
            let _ = PostMessageW(
                HWND(self.hwnd_raw as *mut _),
                WM_APP_FILE_DROP,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

impl IDropTarget_Impl for IslandDropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: Option<&IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        let has_files = has_hdrop(pdataobj);
        self.has_files.store(has_files, Ordering::Relaxed);
        if !pdweffect.is_null() {
            unsafe {
                *pdweffect = pick_non_destructive_effect(*pdweffect, has_files);
            }
        }
        self.notify(DropEvent::Enter {
            screen_pos: (pt.x, pt.y),
            key_state: grfkeystate.0,
            has_files,
        });
        Ok(())
    }

    fn DragOver(
        &self,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        let has_files = self.has_files.load(Ordering::Relaxed);
        if !pdweffect.is_null() {
            unsafe {
                *pdweffect = pick_non_destructive_effect(*pdweffect, has_files);
            }
        }
        self.notify(DropEvent::Over {
            screen_pos: (pt.x, pt.y),
            key_state: grfkeystate.0,
        });
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.has_files.store(false, Ordering::Relaxed);
        self.notify(DropEvent::Leave);
        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: Option<&IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        self.has_files.store(false, Ordering::Relaxed);
        let paths = extract_hdrop_paths(pdataobj);
        let accepted = !paths.is_empty();
        if !pdweffect.is_null() {
            unsafe {
                *pdweffect = pick_non_destructive_effect(*pdweffect, accepted);
            }
        }
        if accepted {
            self.notify(DropEvent::Drop(DropPayload {
                paths,
                screen_pos: (pt.x, pt.y),
                key_state: grfkeystate.0,
            }));
        } else {
            self.notify(DropEvent::Leave);
        }
        Ok(())
    }
}

#[implement(IDropSource)]
struct IslandDropSource;

impl IDropSource_Impl for IslandDropSource_Impl {
    fn QueryContinueDrag(
        &self,
        fescapepressed: BOOL,
        grfkeystate: MODIFIERKEYS_FLAGS,
    ) -> windows::core::HRESULT {
        if fescapepressed.as_bool() || (grfkeystate.0 & MK_RBUTTON.0) != 0 {
            DRAGDROP_S_CANCEL
        } else if (grfkeystate.0 & MK_LBUTTON.0) == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> windows::core::HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Starts a native Windows Shell drag-out operation for previously recorded file paths.
/// Acts purely as a bridge: Windows Explorer / the target app performs the actual move or copy.
#[allow(dead_code)]
pub fn start_file_drag_out(paths: &[PathBuf], allow_move: bool) -> Result<DropAction> {
    let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(paths.len());
    for p in paths {
        if !p.exists() {
            continue;
        }
        let wide: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
        let pidl = unsafe { ILCreateFromPathW(PCWSTR(wide.as_ptr())) };
        if !pidl.is_null() {
            pidls.push(pidl);
        }
    }
    if pidls.is_empty() {
        return Ok(DropAction::None);
    }

    let const_pidls: Vec<*const ITEMIDLIST> = pidls.iter().map(|&p| p as *const _).collect();
    let data_obj: Result<IDataObject> = unsafe {
        SHCreateShellItemArrayFromIDLists(&const_pidls)
            .and_then(|arr| arr.BindToHandler(None, &BHID_DataObject))
    };
    for pidl in pidls {
        unsafe {
            ILFree(Some(pidl as *const _));
        }
    }
    let data_obj = data_obj?;
    let source: IDropSource = IslandDropSource.into();
    let allowed = if allow_move {
        DROPEFFECT_MOVE | DROPEFFECT_COPY | DROPEFFECT_LINK
    } else {
        DROPEFFECT_COPY | DROPEFFECT_LINK
    };
    let mut performed = DROPEFFECT_NONE;
    let hr = unsafe { DoDragDrop(&data_obj, &source, allowed, &mut performed) };
    if hr == DRAGDROP_S_DROP {
        Ok(if (performed.0 & DROPEFFECT_MOVE.0) != 0 {
            DropAction::Move
        } else if (performed.0 & DROPEFFECT_COPY.0) != 0 {
            DropAction::Copy
        } else if (performed.0 & DROPEFFECT_LINK.0) != 0 {
            DropAction::Link
        } else {
            DropAction::None
        })
    } else if hr == DRAGDROP_S_CANCEL || hr.is_ok() {
        Ok(DropAction::None)
    } else {
        Err(Error::from(hr))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn non_destructive_effect_never_returns_move() {
        let all = DROPEFFECT_MOVE | DROPEFFECT_COPY | DROPEFFECT_LINK;
        assert_eq!(pick_non_destructive_effect(all, true), DROPEFFECT_LINK);
        assert_eq!(
            pick_non_destructive_effect(DROPEFFECT_MOVE | DROPEFFECT_COPY, true),
            DROPEFFECT_COPY
        );
        assert_eq!(
            pick_non_destructive_effect(DROPEFFECT_MOVE, true),
            DROPEFFECT_NONE
        );
        assert_eq!(pick_non_destructive_effect(all, false), DROPEFFECT_NONE);
    }

    #[test]
    fn drop_queue_coalesces_consecutive_over_events() {
        let q = DropQueue::default();
        q.push(DropEvent::Enter {
            screen_pos: (10, 10),
            key_state: 0,
            has_files: true,
        });
        q.push(DropEvent::Over {
            screen_pos: (12, 10),
            key_state: 0,
        });
        q.push(DropEvent::Over {
            screen_pos: (20, 15),
            key_state: 0,
        });
        q.push(DropEvent::Leave);

        let drained = q.drain();
        assert_eq!(drained.len(), 3);
        assert_eq!(
            drained[1],
            DropEvent::Over {
                screen_pos: (20, 15),
                key_state: 0
            }
        );
    }

    struct RecordingHandler {
        accept_ext: &'static str,
        seen: Rc<RefCell<Vec<PathBuf>>>,
        leaves: Rc<RefCell<usize>>,
    }

    impl DropHandler for RecordingHandler {
        fn on_drag_leave(&mut self) {
            *self.leaves.borrow_mut() += 1;
        }

        fn on_drop(&mut self, payload: &DropPayload) -> bool {
            if payload
                .paths
                .iter()
                .all(|p| p.extension().and_then(|e| e.to_str()) == Some(self.accept_ext))
            {
                self.seen.borrow_mut().extend(payload.paths.clone());
                true
            } else {
                false
            }
        }
    }

    #[test]
    fn router_dispatches_in_priority_order_and_tracks_hover() {
        let mut router = DropRouter::default();
        let plugin_seen = Rc::new(RefCell::new(Vec::new()));
        let leaves = Rc::new(RefCell::new(0usize));
        router.register(Box::new(RecordingHandler {
            accept_ext: "wacplugin",
            seen: plugin_seen.clone(),
            leaves: leaves.clone(),
        }));

        let q = DropQueue::default();
        q.push(DropEvent::Enter {
            screen_pos: (100, 10),
            key_state: 0,
            has_files: true,
        });
        assert!(router.dispatch(&q).is_empty());
        assert!(router.is_hovering());

        q.push(DropEvent::Drop(DropPayload {
            paths: vec![PathBuf::from("I:\\demo.wacplugin")],
            screen_pos: (100, 10),
            key_state: 0,
        }));
        let unhandled = router.dispatch(&q);
        assert!(unhandled.is_empty());
        assert!(!router.is_hovering());
        assert_eq!(
            plugin_seen.borrow().as_slice(),
            &[PathBuf::from("I:\\demo.wacplugin")]
        );

        q.push(DropEvent::Drop(DropPayload {
            paths: vec![PathBuf::from("I:\\photo.png")],
            screen_pos: (100, 10),
            key_state: 0,
        }));
        let unhandled = router.dispatch(&q);
        assert_eq!(unhandled.len(), 1);
        assert_eq!(unhandled[0].paths, vec![PathBuf::from("I:\\photo.png")]);

        q.push(DropEvent::Enter {
            screen_pos: (100, 10),
            key_state: 0,
            has_files: true,
        });
        q.push(DropEvent::Leave);
        router.dispatch(&q);
        assert!(!router.is_hovering());
        assert_eq!(*leaves.borrow(), 1);
    }

    #[test]
    fn real_ole_register_and_revoke_on_message_window() {
        use windows::core::w;
        use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };

        unsafe {
            let hr = OleInitialize(None);
            assert!(hr.is_ok(), "OleInitialize failed: {hr:?}");
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("wacisland_drop_test"),
                WINDOW_STYLE(0),
                0,
                0,
                1,
                1,
                HWND_MESSAGE,
                None,
                None,
                None,
            )
            .expect("create message window");
            {
                let (guard, _queue) =
                    DropTargetGuard::register(hwnd).expect("RegisterDragDrop must succeed");
                drop(guard);
            }
            let _ = DestroyWindow(hwnd);
            OleUninitialize();
        }
    }
}
