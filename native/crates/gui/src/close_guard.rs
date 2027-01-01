//! Holds the main window's close until the editor has settled its changes.
//!
//! The UI framework does not expose a close veto, so this subclasses this process's main window.
//! A WM_CLOSE (the X button, Alt+F4) becomes a request the app polls; the app lets the close
//! through with [`close_now`] once the save prompt or the busy prompt has been answered. Windows
//! shutdown does not send WM_CLOSE and is not intercepted: the draft, written as edits happen,
//! is what remains.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW,
    WM_CLOSE, WM_DISPLAYCHANGE,
};

/// The main window's title bar text.
const MAIN_TITLE: &str = "BornCut";
const SUBCLASS_ID: usize = 0xB0C0;

static REQUESTED: AtomicBool = AtomicBool::new(false);
static ALLOWED: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicIsize = AtomicIsize::new(0);
static DISPLAY_CHANGED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if message == WM_CLOSE && !ALLOWED.load(Ordering::SeqCst) {
        REQUESTED.store(true, Ordering::SeqCst);
        return 0;
    }
    if message == WM_DISPLAYCHANGE {
        DISPLAY_CHANGED.store(true, Ordering::SeqCst);
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

unsafe extern "system" fn find_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
    let found = lparam as *mut Option<HWND>;
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == std::process::id() && IsWindowVisible(hwnd) != 0 {
            let mut buffer = [0u16; 64];
            let len = GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
            if len > 0 && String::from_utf16_lossy(&buffer[..len as usize]) == MAIN_TITLE {
                *found = Some(hwnd);
                return 0;
            }
        }
    }
    1
}

/// Attaches to this process's main window once it exists. True when attached (also on later
/// calls, once attached).
pub fn install() -> bool {
    if WINDOW.load(Ordering::SeqCst) != 0 {
        return true;
    }
    let mut found: Option<HWND> = None;
    unsafe {
        EnumWindows(Some(find_proc), &mut found as *mut Option<HWND> as LPARAM);
    }
    let Some(hwnd) = found else {
        return false;
    };
    let attached = unsafe { SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, 0) } != 0;
    if attached {
        WINDOW.store(hwnd as isize, Ordering::SeqCst);
    }
    attached
}

/// True once per close request (the X button or Alt+F4 since the last call).
pub fn take_requested() -> bool {
    REQUESTED.swap(false, Ordering::SeqCst)
}

pub fn take_display_changed() -> bool {
    DISPLAY_CHANGED.swap(false, Ordering::SeqCst)
}

#[cfg(test)]
pub(crate) fn test_handle() -> isize {
    assert!(install());
    WINDOW.load(Ordering::SeqCst)
}

/// Lets the next close through and sends it. False when the window was not found.
pub fn close_now() -> bool {
    ALLOWED.store(true, Ordering::SeqCst);
    let hwnd = WINDOW.load(Ordering::SeqCst);
    if hwnd == 0 {
        return false;
    }
    unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) != 0 }
}
