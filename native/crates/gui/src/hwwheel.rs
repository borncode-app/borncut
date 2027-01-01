//! The mouse wheel of real hardware. WinUI takes pointer input without window messages, so neither
//! the message hook nor a window subclass ever sees it. A low-level mouse hook does.
//!
//! Every mouse event of the whole PC passes through such a hook, so it exists only while BornCut is
//! in the foreground and not minimised, on its own high-priority thread, and its callback only
//! posts wheel notches to the window (wheel.rs handles them) and passes every event on. The same
//! thread follows foreground and minimise changes and installs and removes the hook.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId, SetThreadPriority,
    THREAD_PRIORITY_ABOVE_NORMAL,
};
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EVENT_OBJECT_DESTROY, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND,
    EVENT_SYSTEM_MINIMIZESTART, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HHOOK,
    IsIconic, IsWindow, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostMessageW,
    PostQuitMessage, PostThreadMessageW, RegisterWindowMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_MOUSE_LL, WINEVENT_OUTOFCONTEXT, WM_MOUSEHWHEEL, WM_MOUSEWHEEL,
    WM_QUIT,
};

use crate::keys;

pub(crate) const CTRL: usize = 1;
pub(crate) const SHIFT: usize = 2;
pub(crate) const ALT: usize = 4;
pub(crate) const HORIZONTAL: usize = 8;

/// One notch as posted to the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Notch {
    pub(crate) delta: i32,
    pub(crate) flags: usize,
    /// Screen position of the pointer.
    pub(crate) x: i32,
    pub(crate) y: i32,
}

impl Notch {
    pub(crate) fn pack(self) -> (usize, isize) {
        let wparam = self.flags << 16 | usize::from(self.delta as i16 as u16);
        let lparam = u32::from(self.y as i16 as u16) << 16 | u32::from(self.x as i16 as u16);
        (wparam, lparam as i32 as isize)
    }

    pub(crate) fn unpack(wparam: usize, lparam: isize) -> Self {
        Self {
            delta: i32::from(wparam as u16 as i16),
            flags: wparam >> 16,
            x: i32::from(lparam as u16 as i16),
            y: i32::from((lparam >> 16) as u16 as i16),
        }
    }
}

/// The message a notch is posted as.
pub(crate) fn message() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    *MESSAGE.get_or_init(|| {
        let name: Vec<u16> = "BornCut.Wheel\0".encode_utf16().collect();
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    })
}

/// What decides whether the hook should exist.
#[derive(Clone, Copy)]
struct Window {
    /// The foreground window belongs to this process: the main window, a dialog or a popup.
    ours_in_front: bool,
    minimised: bool,
    closed: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    Install,
    Remove,
    Keep,
}

fn change(installed: bool, window: Window) -> Change {
    let wanted = window.ours_in_front && !window.minimised && !window.closed;
    match (installed, wanted) {
        (false, true) => Change::Install,
        (true, false) => Change::Remove,
        _ => Change::Keep,
    }
}

static TARGET: AtomicIsize = AtomicIsize::new(0);
static THREAD: AtomicU32 = AtomicU32::new(0);
static STOP: AtomicBool = AtomicBool::new(false);
static WORKER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
#[cfg(test)]
static TEST_FRONT: AtomicU32 = AtomicU32::new(0);
#[cfg(test)]
static INSTALLED: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
const TEST_UPDATE: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 22;

thread_local! {
    /// The mouse hook, on the hook thread only.
    static HOOK: Cell<HHOOK> = const { Cell::new(std::ptr::null_mut()) };
}

/// Starts following `window`, once per process.
pub(crate) fn start(window: HWND) {
    let mut worker = WORKER.lock().unwrap();
    if worker.is_some() {
        return;
    }
    TARGET.store(window as isize, Ordering::SeqCst);
    STOP.store(false, Ordering::SeqCst);
    match std::thread::Builder::new().name("wheel".into()).spawn(run) {
        Ok(handle) => *worker = Some(handle),
        Err(_) => {
            keys::trace(format_args!("hwwheel not_started thread"));
        }
    }
}

pub(crate) fn stop() {
    let mut worker = WORKER.lock().unwrap();
    STOP.store(true, Ordering::SeqCst);
    let thread = THREAD.load(Ordering::SeqCst);
    if thread != 0 {
        unsafe { PostThreadMessageW(thread, WM_QUIT, 0, 0) };
    }
    if let Some(handle) = worker.take() {
        let _ = handle.join();
    }
    TARGET.store(0, Ordering::SeqCst);
}

fn run() {
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    // Publish an ID only after Windows has created the queue. If stop won the race before
    // publication, the STOP check below avoids waiting for a message that was never posted.
    unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) };
    THREAD.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
    // Registered here so that the hook callback never has to.
    let wheel_message = message();
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
    let follow = |first: u32, last: u32, process: u32| unsafe {
        SetWinEventHook(
            first,
            last,
            std::ptr::null_mut(),
            Some(on_event),
            process,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    let own = unsafe { GetCurrentProcessId() };
    let events = [
        // Any process: another one coming to the front is our deactivation.
        follow(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, 0),
        follow(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND, own),
        follow(EVENT_OBJECT_DESTROY, EVENT_OBJECT_DESTROY, own),
    ];
    if wheel_message != 0
        && events.iter().all(|event| !event.is_null())
        && !STOP.load(Ordering::SeqCst)
    {
        // Sample after subscribing: activation may have happened before the thread existed.
        update(false);
        // Both kinds of callback run while this thread waits here.
        while !STOP.load(Ordering::SeqCst)
            && unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0
        {
            #[cfg(test)]
            if msg.message == TEST_UPDATE {
                update(false);
            }
        }
    }
    remove_mouse_hook();
    for event in events {
        if !event.is_null() {
            unsafe { UnhookWinEvent(event) };
        }
    }
    THREAD.store(0, Ordering::SeqCst);
    keys::trace(format_args!("hwwheel thread_end"));
}

pub(crate) fn in_foreground() -> bool {
    let mut front = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut front) };
    let foreground = front == unsafe { GetCurrentProcessId() }
        || cfg!(feature = "pointer-probe") && std::env::var_os("BORNCUT_TEST_IN_FRONT").is_some();
    #[cfg(test)]
    match TEST_FRONT.load(Ordering::SeqCst) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    foreground
}

fn remove_mouse_hook() {
    let hook = HOOK.with(|slot| slot.replace(std::ptr::null_mut()));
    if !hook.is_null() {
        unsafe { UnhookWindowsHookEx(hook) };
    }
    #[cfg(test)]
    INSTALLED.store(false, Ordering::SeqCst);
}

/// Installs or removes the hook to match the window. Windows silently removes a hook whose callback
/// was too slow; installing it anew at each activation covers that.
fn update(closed: bool) {
    let target = TARGET.load(Ordering::SeqCst) as HWND;
    let window = Window {
        ours_in_front: in_foreground(),
        minimised: unsafe { IsIconic(target) } != 0,
        closed: closed || STOP.load(Ordering::SeqCst) || unsafe { IsWindow(target) } == 0,
    };
    let installed = HOOK.with(|slot| !slot.get().is_null());
    match change(installed, window) {
        Change::Install => {
            let module = unsafe { GetModuleHandleW(std::ptr::null()) };
            let hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), module, 0) };
            HOOK.with(|slot| slot.set(hook));
            #[cfg(test)]
            INSTALLED.store(!hook.is_null(), Ordering::SeqCst);
        }
        Change::Remove => remove_mouse_hook(),
        Change::Keep => {}
    }
}

unsafe extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    window: HWND,
    object: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    if event != EVENT_OBJECT_DESTROY {
        update(false);
    } else if object == 0 && child == 0 && window as isize == TARGET.load(Ordering::SeqCst) {
        update(true);
        unsafe { PostQuitMessage(0) };
    }
}

#[cfg(test)]
pub(crate) fn test_foreground(front: bool) {
    TEST_FRONT.store(if front { 1 } else { 2 }, Ordering::SeqCst);
    let thread = THREAD.load(Ordering::SeqCst);
    if thread != 0 {
        unsafe { PostThreadMessageW(thread, TEST_UPDATE, 0, 0) };
    }
}

#[cfg(test)]
pub(crate) fn test_installed() -> bool {
    INSTALLED.load(Ordering::SeqCst)
}

unsafe extern "system" fn on_mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && matches!(wparam as u32, WM_MOUSEWHEEL | WM_MOUSEHWHEEL) && lparam != 0 {
        let event = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        let down = |key: u16| unsafe { GetAsyncKeyState(i32::from(key)) } < 0;
        let flags = usize::from(down(VK_CONTROL)) * CTRL
            | usize::from(down(VK_SHIFT)) * SHIFT
            | usize::from(down(VK_MENU)) * ALT
            | usize::from(wparam as u32 == WM_MOUSEHWHEEL) * HORIZONTAL;
        let notch = Notch {
            delta: i32::from((event.mouseData >> 16) as u16 as i16),
            flags,
            x: event.pt.x,
            y: event.pt.y,
        };
        let (w, l) = notch.pack();
        unsafe { PostMessageW(TARGET.load(Ordering::SeqCst) as HWND, message(), w, l) };
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notch_survives_the_post() {
        // Negative positions: a monitor left of or above the primary one.
        for notch in [
            Notch {
                delta: -120,
                flags: CTRL | SHIFT | ALT | HORIZONTAL,
                x: -1700,
                y: -40,
            },
            Notch {
                delta: 30,
                flags: 0,
                x: 2559,
                y: 1439,
            },
        ] {
            let (w, l) = notch.pack();
            assert_eq!(Notch::unpack(w, l), notch);
        }
    }

    #[test]
    fn the_hook_exists_only_while_our_window_is_in_front() {
        let window = |ours_in_front, minimised, closed| Window {
            ours_in_front,
            minimised,
            closed,
        };
        let active = window(true, false, false);
        // Activation installs; one of our dialogs or popups in front keeps it.
        assert_eq!(change(false, active), Change::Install);
        assert_eq!(change(true, active), Change::Keep);
        for gone in [
            window(false, false, false),
            window(true, true, false),
            window(true, false, true),
            window(false, true, true),
        ] {
            assert_eq!(change(true, gone), Change::Remove);
            assert_eq!(change(false, gone), Change::Keep);
        }
    }
}
