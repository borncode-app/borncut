//! Keyboard map for the main window, following the Adobe Premiere Pro default layout where this
//! app has the feature. The UI thread intercepts editor shortcuts unless a native popup
//! or a focused control owns the keyboard.
//!
//! Keys match the Win32 virtual key. US and Thai Kedmanee report the same virtual key for every
//! physical key (only the characters differ), so one match is a physical-key match on both; a test
//! checks this against the layouts Windows has loaded. `= - \ ' /` also match their scan code,
//! for layouts that move those virtual keys.

use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use windows_reactor::{
    Callback, InputModifiers, KeyEventInfo, RoutedCallback, ScrollBarVisibility, ScrollViewer,
    StackPanel, TextBlock, View, VirtualKey,
};

use crate::{App, Message, Tab};
use windows_reactor::{Border, FocusEventInfo, ViewContext};

use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, GetKeyState, IsWindowEnabled};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetWindowThreadProcessId, EnumThreadWindows, GA_ROOT, GetAncestor, GetClassNameW, GetWindowRect, HHOOK, IsWindowVisible,
    MSG, PM_REMOVE, SetWindowsHookExW, UnhookWindowsHookEx, WH_GETMESSAGE, WM_KEYDOWN, WM_NULL,
    WM_SYSKEYDOWN,
};

static KEY_TRACE: OnceLock<Option<Mutex<File>>> = OnceLock::new();

pub(crate) fn trace(event: std::fmt::Arguments<'_>) {
    let file = KEY_TRACE.get_or_init(|| {
        let path = std::env::var_os("BORNCUT_KEY_TRACE").filter(|path| !path.is_empty())?;
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()
            .map(Mutex::new)
    });
    if let Some(file) = file && let Ok(mut file) = file.lock() {
        let _ = writeln!(file, "pid={} {event}", std::process::id());
    }
}

struct KeyboardHook {
    window: HWND,
    callback: RoutedCallback<KeyEventInfo>,
    send: Callback<Message>,
    hook: HHOOK,
}

impl Drop for KeyboardHook {
    fn drop(&mut self) {
        unsafe { UnhookWindowsHookEx(self.hook) };
    }
}

thread_local! {
    static WINDOW_KEYS: RefCell<Option<KeyboardHook>> = const { RefCell::new(None) };
    #[cfg(feature = "pointer-probe")]
    static PROBE_KEYBOARD: RefCell<Option<[u8; 256]>> = const { RefCell::new(None) };
}

/// Observe the editor thread's queued keys before XAML routes them to a focused element.
pub(crate) fn install_window_keys(
    window: HWND,
    callback: RoutedCallback<KeyEventInfo>,
    send: Callback<Message>,
) {
    WINDOW_KEYS.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_some() {
            return;
        }
        let hook = unsafe {
            SetWindowsHookExW(
                WH_GETMESSAGE,
                Some(window_key),
                std::ptr::null_mut(),
                GetCurrentThreadId(),
            )
        };
        if !hook.is_null() {
            let thread = unsafe { GetCurrentThreadId() };
            trace(format_args!("installed window={window:p} thread={thread}"));
            crate::hwwheel::start(window);
            *slot = Some(KeyboardHook {
                window,
                callback,
                send,
                hook,
            });
        } else {
            let error = format!(
                "Could not install editor keyboard hook: {}",
                std::io::Error::last_os_error()
            );
            eprintln!("{error}");
            borncut_playback::mark(&error);
            trace(format_args!("{error}"));
        }
    });
}

pub(crate) fn uninstall_window_keys() {
    crate::hwwheel::stop();
    WINDOW_KEYS.with(|slot| {
        slot.borrow_mut().take();
    });
}

#[cfg(feature = "pointer-probe")]
pub(crate) fn probe_history_key(key: usize, scan: u32) {
    probe_key(key, scan, false);
}

/// WinUI hosts ComboBox lists and MenuFlyouts in visible top-level windows on this UI thread.
/// The key message can still target the editor's InputSiteWindowClass while one is open.
pub(crate) fn popup_open() -> bool {
    let mut found = false;
    unsafe {
        EnumThreadWindows(
            GetCurrentThreadId(),
            Some(find_popup),
            (&mut found as *mut bool) as LPARAM,
        );
    }
    found
}

unsafe extern "system" fn find_popup(hwnd: HWND, data: LPARAM) -> BOOL {
    if unsafe { IsWindowVisible(hwnd) } == 0 {
        return 1;
    }
    let mut name = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32) };
    if name[..len.max(0) as usize]
        .iter()
        .copied()
        .eq("Microsoft.UI.Content.PopupWindowSiteBridge".encode_utf16())
        && !is_tooltip(hwnd)
    {
        unsafe { *(data as *mut bool) = true };
        return 0;
    }
    1
}

/// Tooltips are popup windows too, and a resting one must not take the keys or the wheel. Its
/// window is 41 px high at 100 % (57 px wrapped to two lines); the smallest menu, of one item,
/// is 66 px.
fn is_tooltip(popup: HWND) -> bool {
    let mut bounds = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let known = unsafe { GetWindowRect(popup, &mut bounds) } != 0;
    let dpi = i32::try_from(unsafe { GetDpiForWindow(popup) }.max(96)).unwrap_or(96);
    known && (bounds.bottom - bounds.top) * 96 / dpi < 60
}

/// A tooltip of this thread lies over the window without being part of it.
pub(crate) fn own_tooltip(popup: HWND) -> bool {
    !popup.is_null()
        && unsafe { GetWindowThreadProcessId(popup, std::ptr::null_mut()) }
            == unsafe { GetCurrentThreadId() }
        && is_tooltip(popup)
}

#[cfg(feature = "pointer-probe")]
pub(crate) fn probe_key(key: usize, scan: u32, shift: bool) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardState, SetKeyboardState,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_KEYUP};
    WINDOW_KEYS.with(|slot| {
        let slot = slot.borrow();
        let Some(hook) = slot.as_ref() else { return };
        let focus = unsafe { GetFocus() };
        let hwnd = if !focus.is_null() && unsafe { GetAncestor(focus, GA_ROOT) } == hook.window {
            focus
        } else {
            hook.window
        };
        borncut_playback::mark(&format!("key_probe focus={focus:p} target={hwnd:p}"));
        let mut keys = [0; 256];
        unsafe {
            if GetKeyboardState(keys.as_mut_ptr()) == 0 {
                return;
            }
            PROBE_KEYBOARD.with_borrow_mut(|saved| *saved = Some(keys));
            for modifier in [0x10, 0xa0, 0xa1, 0x12, 0xa4, 0xa5, 0x5b, 0x5c] {
                keys[modifier] &= 0x7f;
            }
            if shift {
                keys[0x10] |= 0x80;
            }
            keys[0x11] |= 0x80;
            SetKeyboardState(keys.as_ptr());
            PostMessageW(hwnd, WM_KEYDOWN, 0x11, 1 | (0x1d << 16));
            PostMessageW(hwnd, WM_KEYDOWN, key, (1 | (scan << 16)) as isize);
            PostMessageW(
                hwnd,
                WM_KEYUP,
                key,
                ((0xc0000001 | (scan << 16)) as i32) as isize,
            );
            PostMessageW(hwnd, WM_KEYUP, 0x11, (0xc21d0001u32 as i32) as isize);
        }
    });
}

unsafe extern "system" fn window_key(code: i32, removed: WPARAM, data: LPARAM) -> LRESULT {
    if code >= 0 && removed == PM_REMOVE as usize && data != 0 {
        let message = unsafe { &mut *(data as *mut MSG) };
        #[cfg(feature = "pointer-probe")]
        if message.message == windows_sys::Win32::UI::WindowsAndMessaging::WM_KEYUP
            && message.wParam == 0x11
            && message.lParam as u32 == 0xc21d0001
        {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetKeyboardState;
            if let Some(keys) = PROBE_KEYBOARD.with_borrow_mut(Option::take) {
                unsafe { SetKeyboardState(keys.as_ptr()) };
            }
            message.lParam = (0xc01d0001u32 as i32) as isize;
        }
        let wheel = WINDOW_KEYS.with(|slot| {
            let slot = slot.borrow();
            let hook = slot.as_ref()?;
            let root = unsafe { GetAncestor(message.hwnd, GA_ROOT) };
            (root == hook.window && unsafe { IsWindowEnabled(hook.window) } != 0)
                .then(|| (hook.window, hook.send.clone()))
        });
        if let Some((window, send)) = wheel {
            crate::wheel::on_message(window, message, &send);
        }
        if matches!(message.message, WM_KEYDOWN | WM_SYSKEYDOWN) {
            let callback = WINDOW_KEYS.with(|slot| {
                let slot = slot.borrow();
                let hook = slot.as_ref()?;
                let root = unsafe { GetAncestor(message.hwnd, GA_ROOT) };
                (root == hook.window && unsafe { IsWindowEnabled(hook.window) } != 0)
                    .then(|| hook.callback.clone())
            });
            if let Some(callback) = callback {
                if popup_open() {
                    trace(format_args!(
                        "key_queue hwnd={:p} vk={} owner=popup handled=false",
                        message.hwnd, message.wParam
                    ));
                    return unsafe { CallNextHookEx(std::ptr::null_mut(), code, removed, data) };
                }
                let mut modifiers = InputModifiers::NONE;
                for (key, modifier) in [
                    (0x10, InputModifiers::SHIFT),
                    (0x11, InputModifiers::CONTROL),
                    (0x12, InputModifiers::ALT),
                    (0x5b, InputModifiers::WINDOWS),
                    (0x5c, InputModifiers::WINDOWS),
                ] {
                    if unsafe { GetKeyState(key) } < 0 {
                        modifiers |= modifier;
                    }
                }
                let bits = message.lParam as u32;
                let key = VirtualKey(message.wParam as u32);
                let handled = callback.call(KeyEventInfo {
                    key,
                    original_key: key,
                    modifiers,
                    status: windows_reactor::PhysicalKeyStatus {
                        scan_code: (bits >> 16) & 0xff,
                        was_down: bits & (1 << 30) != 0,
                        ..Default::default()
                    },
                });
                trace(format_args!(
                    "key_queue hwnd={:p} focus={:p} vk={} scan={} bits={bits:x} handled={handled}",
                    message.hwnd,
                    unsafe { GetFocus() },
                    message.wParam,
                    (bits >> 16) & 0xff,
                ));
                if handled {
                    message.message = WM_NULL;
                }
            }
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, removed, data) }
}

const VK_OEM_PLUS: u32 = 0xBB;
const VK_OEM_COMMA: u32 = 0xBC;
const VK_OEM_PERIOD: u32 = 0xBE;
const VK_OEM_MINUS: u32 = 0xBD;
const VK_OEM_2: u32 = 0xBF;
const VK_OEM_5: u32 = 0xDC;
const VK_OEM_7: u32 = 0xDE;
const SCAN_MINUS: u32 = 0x0C;
const SCAN_PLUS: u32 = 0x0D;
const SCAN_QUOTE: u32 = 0x28;
const SCAN_COMMA: u32 = 0x33;
const SCAN_PERIOD: u32 = 0x34;
const SCAN_BACKSLASH: u32 = 0x2B;
const SCAN_SLASH: u32 = 0x35;

/// Low bits of the shared key state hold the page; `BUSY_BIT` is set while a scan or analysis runs.
const PAGE_MASK: u8 = 0x0f;
const BUSY_BIT: u8 = 0x10;
pub(crate) const SLIDER_FOCUSED: u8 = 0x20;

/// Packs the page and busy state that the key handler reads. Written by `view`.
pub(crate) fn pack_state(tab: Tab, busy: bool) -> u8 {
    let page = match tab {
        Tab::Editor => 1,
        Tab::Export => 2,
    };
    page | if busy { BUSY_BIT } else { 0 }
}

/// What a key press does: whether the window swallows it, and the command to run.
pub(crate) struct KeyOutcome {
    pub(crate) handled: bool,
    pub(crate) message: Option<Message>,
}

fn unhandled() -> KeyOutcome {
    KeyOutcome {
        handled: false,
        message: None,
    }
}

/// Whether the key is `code`. `scan` is the physical scan code for keys whose virtual key varies
/// with the layout; pass 0 when only the virtual key is meaningful.
fn pressed(event: &KeyEventInfo, code: u32, scan: u32) -> bool {
    event.original_key.0 == code
        || event.key.0 == code
        || (scan != 0 && event.status.scan_code == scan)
}

/// Sends the command for a press and reports whether it was handled.
/// `typing` is true while a text input has focus, `state` is the packed page and busy state.
pub(crate) fn keys_handler(
    send: Callback<Message>,
    typing: Arc<AtomicBool>,
    state: Arc<AtomicU8>,
) -> RoutedCallback<KeyEventInfo> {
    RoutedCallback::new(move |event: KeyEventInfo| {
        let is_typing = typing.load(Ordering::SeqCst);
        let page = state.load(Ordering::SeqCst);
        let outcome = key_outcome(&event, is_typing, page);
        let handled = outcome.handled;
        trace(format_args!(
            "key_outcome key={} original={} scan={} ctrl={} shift={} alt={} repeat={} typing={is_typing} page={page} handled={handled} command={}",
            event.key.0,
            event.original_key.0,
            event.status.scan_code,
            event.modifiers.contains(InputModifiers::CONTROL),
            event.modifiers.contains(InputModifiers::SHIFT),
            event.modifiers.contains(InputModifiers::ALT),
            event.status.was_down,
            command_label(outcome.message.as_ref()),
        ));
        if handled && let Some(message) = outcome.message {
            send.call(message);
        }
        handled
    })
}

fn command_label(message: Option<&Message>) -> &'static str {
    match message {
        Some(Message::Undo) => "undo",
        Some(Message::Redo) => "redo",
        Some(Message::TimelinePlayPause) => "play-pause",
        Some(Message::TimelineStepFrame(_)) => "step",
        Some(Message::TimelineDelete) => "delete",
        Some(Message::TimelineSplit) => "split",
        Some(_) => "shortcut",
        None => "none",
    }
}

/// Reactor exposes focus events on a Border, not on its ComboBox declaration.
pub(crate) fn control_focus(field: &'static str, context: &mut ViewContext<App>) -> Border {
    Border::new()
        .on_got_focus(context.callback(move |_: FocusEventInfo| Message::TextInputFocus {
            field,
            focused: true,
        }))
        .on_lost_focus(context.callback(move |_: FocusEventInfo| Message::TextInputFocus {
            field,
            focused: false,
        }))
}

/// Decides one key press. Text inputs take every key, so nothing fires while typing.
pub(crate) fn key_outcome(event: &KeyEventInfo, typing: bool, state: u8) -> KeyOutcome {
    if typing || state & PAGE_MASK == 0 || event.modifiers.contains(InputModifiers::WINDOWS) {
        return unhandled();
    }
    let tab = match state & PAGE_MASK {
        1 => Tab::Editor,
        _ => Tab::Export,
    };
    let busy = state & BUSY_BIT != 0;
    let shots = tab == Tab::Editor;
    let ctrl = event.modifiers.contains(InputModifiers::CONTROL);
    let shift = event.modifiers.contains(InputModifiers::SHIFT);
    let alt = event.modifiers.contains(InputModifiers::ALT);
    let repeat = event.status.was_down;
    let plain = !ctrl && !shift && !alt;
    let key = |code: VirtualKey| pressed(event, code.0, 0);
    let oem = |code: u32, scan: u32| pressed(event, code, scan);
    let undo = oem(VirtualKey::Z.0, 0x2c);
    let redo = oem(VirtualKey::Y.0, 0x15) && !shift;
    if state & SLIDER_FOCUSED != 0
        && [
            VirtualKey::LEFT,
            VirtualKey::RIGHT,
            VirtualKey::UP,
            VirtualKey::DOWN,
        ]
        .into_iter()
        .any(key)
    {
        return unhandled();
    }

    // Space never reaches a focused button, even where it does nothing.
    let space = key(VirtualKey::SPACE) && !ctrl && !alt;
    if ctrl && !alt && repeat && (undo || redo) {
        return KeyOutcome {
            handled: true,
            message: None,
        };
    }

    let message = if ctrl && !alt {
        if undo {
            Some(if shift { Message::Redo } else { Message::Undo })
        } else if redo {
            Some(Message::Redo)
        } else if key(VirtualKey::N) && !shift && !busy {
            Some(Message::NewProject)
        } else if key(VirtualKey::O) && !shift && !busy {
            Some(Message::OpenProject)
        } else if key(VirtualKey::A) && !shift && shots {
            Some(Message::SelectAllList)
        } else if key(VirtualKey::S) && !shift && !busy {
            Some(Message::SaveCurrent)
        } else if key(VirtualKey::S) && shift && !busy {
            Some(Message::SaveCopy)
        } else if key(VirtualKey::I) && !shift && !busy {
            Some(Message::AddFiles)
        } else if key(VirtualKey::M) && !shift && !busy {
            Some(Message::TabSelected(Tab::Export))
        } else if key(VirtualKey::M) && shift && shots && !repeat {
            Some(Message::TimelineNextMarker(-1))
        } else if (key(VirtualKey::K) || key(VirtualKey::B)) && !shift && shots && !repeat {
            Some(Message::TimelineSplit)
        } else if key(VirtualKey::X) && shift && shots && !repeat {
            Some(Message::TimelineClearRange)
        } else if oem(VK_OEM_2, SCAN_SLASH) && shift && shots && !repeat {
            Some(Message::TimelineDuplicateSelected)
        } else {
            None
        }
    } else if alt {
        // Alt+Backspace removes the selection, like Backspace.
        if key(VirtualKey::BACK) && shots && !repeat {
            Some(Message::TimelineDelete)
        } else {
            None
        }
    } else if shots && (key(VirtualKey::DELETE) || key(VirtualKey::BACK)) {
        // Delete and Backspace (with or without Shift) remove the selection. The Export page
        // shows no clips, so nothing is removed there.
        (!repeat).then_some(Message::TimelineDelete)
    } else if shots {
        shots_message(event, repeat, plain, shift, &key, &oem)
    } else {
        None
    };

    let handled = space || message.is_some();
    KeyOutcome { handled, message }
}

/// Plain and Shift keys on the Shots page.
fn shots_message(
    event: &KeyEventInfo,
    repeat: bool,
    plain: bool,
    shift: bool,
    key: &dyn Fn(VirtualKey) -> bool,
    oem: &dyn Fn(u32, u32) -> bool,
) -> Option<Message> {
    // Step and zoom keys repeat when held; everything else acts once per press.
    if key(VirtualKey::LEFT) {
        let step = if shift { 5 } else { 1 };
        return Some(Message::TimelineStepFrame(-step));
    }
    if key(VirtualKey::RIGHT) {
        let step = if shift { 5 } else { 1 };
        return Some(Message::TimelineStepFrame(step));
    }
    let nudge = if shift { 5 } else { 1 };
    if oem(VK_OEM_COMMA, SCAN_COMMA) {
        return Some(Message::TimelineNudge(-nudge));
    }
    if oem(VK_OEM_PERIOD, SCAN_PERIOD) {
        return Some(Message::TimelineNudge(nudge));
    }
    if oem(VK_OEM_PLUS, SCAN_PLUS) {
        return Some(Message::TimelineZoomStep(1));
    }
    if oem(VK_OEM_MINUS, SCAN_MINUS) {
        return Some(Message::TimelineZoomStep(-1));
    }
    if repeat {
        return None;
    }
    if key(VirtualKey::SPACE) && plain {
        return Some(Message::TimelinePlayPause);
    }
    if key(VirtualKey::UP) && plain {
        return Some(Message::TimelinePrevCut);
    }
    if key(VirtualKey::DOWN) && plain {
        return Some(Message::TimelineNextCut);
    }
    if key(VirtualKey::HOME) && plain {
        return Some(Message::TimelineSeekEdge(false));
    }
    if key(VirtualKey::END) && plain {
        return Some(Message::TimelineSeekEdge(true));
    }
    if key(VirtualKey::PAGE_UP) && plain {
        return Some(Message::TimelinePageStep(-1));
    }
    if key(VirtualKey::PAGE_DOWN) && plain {
        return Some(Message::TimelinePageStep(1));
    }
    if key(VirtualKey::ESCAPE) && plain {
        return Some(Message::TimelineCancelGesture);
    }
    if key(VirtualKey::K) && plain {
        return Some(Message::TimelinePause);
    }
    if key(VirtualKey::L) && plain {
        return Some(Message::TimelinePlay);
    }
    if key(VirtualKey::Q) && plain {
        return Some(Message::TimelineStartHere);
    }
    if key(VirtualKey::W) && plain {
        return Some(Message::TimelineEndHere);
    }
    if key(VirtualKey::I) && plain {
        return Some(Message::TimelineSetRangeEdge(false));
    }
    if key(VirtualKey::O) && plain {
        return Some(Message::TimelineSetRangeEdge(true));
    }
    if key(VirtualKey::Z) && shift && !event.modifiers.contains(InputModifiers::CONTROL) {
        return Some(Message::TimelineToggleFit);
    }
    if key(VirtualKey::S) && plain {
        return Some(Message::TimelineToggleSnap);
    }
    if key(VirtualKey::M) && plain {
        return Some(Message::TimelineAddMarkerAtPlayhead);
    }
    if key(VirtualKey::M) && shift && !event.modifiers.contains(InputModifiers::CONTROL) {
        return Some(Message::TimelineNextMarker(1));
    }
    if key(VirtualKey::E) && shift {
        return Some(Message::TimelineToggleSelectedEnabled);
    }
    if oem(VK_OEM_5, SCAN_BACKSLASH) && plain {
        return Some(Message::TimelineFitAll);
    }
    if oem(VK_OEM_7, SCAN_QUOTE) && plain {
        return Some(Message::TimelineRemoveRange);
    }
    None
}

/// One group of the "Keyboard shortcuts" list: a heading and `(keys, action)` rows.
pub(crate) struct ShortcutGroup {
    pub(crate) title: &'static str,
    pub(crate) rows: &'static [(&'static str, &'static str)],
}

/// The shortcut list shown from the ••• menu, grouped as in the Premiere defaults.
pub(crate) const SHORTCUT_GROUPS: &[ShortcutGroup] = &[
    ShortcutGroup {
        title: "Playback",
        rows: &[
            ("Space", "Play / pause"),
            ("K", "Pause"),
            ("L", "Play"),
            ("Left / Right", "Previous / next frame"),
            ("Shift+Left / Shift+Right", "Back / forward 5 frames"),
            ("Up / Down", "Previous / next cut"),
            ("Home / End", "Start / end"),
            ("Page Up / Page Down", "Previous / next screen"),
        ],
    },
    ShortcutGroup {
        title: "Edit",
        rows: &[
            ("Ctrl+K, Ctrl+B", "Split at playhead"),
            ("Q / W", "Trim start / end to playhead"),
            (", / .", "Move the selected edit point 1 frame"),
            ("Shift+, / Shift+.", "Move the selected edit point 5 frames"),
            (
                "Delete, Shift+Delete, Backspace, Alt+Backspace",
                "Remove selected clip",
            ),
            ("Shift+E", "Enable / disable clip"),
            ("Ctrl+Shift+/", "Duplicate clip"),
            ("Ctrl+Z", "Undo"),
            ("Ctrl+Shift+Z, Ctrl+Y", "Redo"),
        ],
    },
    ShortcutGroup {
        title: "Range",
        rows: &[
            ("I / O", "Set range in / out at playhead"),
            ("Ctrl+Shift+X", "Clear range"),
            ("'", "Remove range"),
        ],
    },
    ShortcutGroup {
        title: "Markers",
        rows: &[
            ("M", "Add beat marker at playhead"),
            ("Shift+M", "Next beat marker"),
            ("Ctrl+Shift+M", "Previous beat marker"),
        ],
    },
    ShortcutGroup {
        title: "View",
        rows: &[
            ("= / -", "Zoom in / out around playhead"),
            ("\\", "Fit timeline to window"),
            ("S", "Snap on / off"),
            ("Shift+Z", "Fit / previous zoom"),
            ("Ctrl+wheel, Shift+wheel, Alt+wheel", "Zoom around pointer"),
            ("Wheel", "Scroll left / right"),
            ("Ctrl+Shift+wheel", "Track height"),
            ("Middle-button drag", "Pan in time"),
            ("Esc", "Cancel drag"),
        ],
    },
    ShortcutGroup {
        title: "Lists",
        rows: &[
            ("Ctrl+click", "Add or remove a row"),
            ("Shift+click", "Select from the anchor to this row"),
            ("Ctrl+Shift+click", "Add the range to the selection"),
            ("Ctrl+A", "Select all rows of the list used last"),
            ("Esc", "Clear the list selection"),
        ],
    },
    ShortcutGroup {
        title: "SHOTS",
        rows: &[("Delete", "Remove selected SHOTS from the project (files stay)")],
    },
    ShortcutGroup {
        title: "File",
        rows: &[
            ("Ctrl+N", "New project"),
            ("Ctrl+O", "Open project"),
            ("Ctrl+S", "Save project"),
            ("Ctrl+Shift+S", "Save a copy"),
            ("Ctrl+I", "Add files"),
            ("Ctrl+M", "Export"),
        ],
    },
];

/// The "Keyboard shortcuts" dialog body: each group heading, then its keys and action.
pub(crate) fn shortcut_list() -> View {
    let mut parts: Vec<View> = Vec::new();
    for group in SHORTCUT_GROUPS {
        parts.push(TextBlock::new().text(group.title).font_size(13.0).into());
        for (keys, action) in group.rows {
            parts.push(
                TextBlock::new()
                    .text(format!("{keys}    {action}"))
                    .font_size(12.0)
                    .into(),
            );
        }
    }
    ScrollViewer::new()
        .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
        .content(StackPanel::new().spacing(4.0).children(parts))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_reactor::PhysicalKeyStatus;

    fn event(key: u32, scan: u32, modifiers: InputModifiers, was_down: bool) -> KeyEventInfo {
        KeyEventInfo {
            key: VirtualKey(key),
            original_key: VirtualKey(key),
            status: PhysicalKeyStatus {
                scan_code: scan,
                was_down,
                ..PhysicalKeyStatus::default()
            },
            modifiers,
        }
    }

    fn press(key: VirtualKey) -> KeyEventInfo {
        event(key.0, 0, InputModifiers::NONE, false)
    }

    fn with(key: VirtualKey, modifiers: InputModifiers) -> KeyEventInfo {
        event(key.0, 0, modifiers, false)
    }

    fn held(key: VirtualKey) -> KeyEventInfo {
        event(key.0, 0, InputModifiers::NONE, true)
    }
    const SHOTS: u8 = 1;
    const EXPORT: u8 = 2;
    const SHOTS_BUSY: u8 = SHOTS | BUSY_BIT;
    const CTRL: InputModifiers = InputModifiers::CONTROL;
    const SHIFT: InputModifiers = InputModifiers::SHIFT;
    const ALT: InputModifiers = InputModifiers::ALT;

    /// Combines two modifiers (`InputModifiers` has `|=` but no `|`).
    fn both(first: InputModifiers, second: InputModifiers) -> InputModifiers {
        let mut combined = first;
        combined |= second;
        combined
    }

    fn message(event: &KeyEventInfo, state: u8) -> Option<Message> {
        key_outcome(event, false, state).message
    }

    // `Message` has no PartialEq (it holds projects), so assertions match on patterns.
    macro_rules! assert_msg {
        ($event:expr, $state:expr, $pat:pat) => {
            assert!(
                matches!(message(&$event, $state), Some($pat)),
                "expected {} for state {}",
                stringify!($pat),
                $state
            )
        };
    }

    macro_rules! assert_no_msg {
        ($event:expr, $state:expr) => {
            assert!(
                message(&$event, $state).is_none(),
                "expected no command for state {}",
                $state
            )
        };
    }

    #[test]
    fn ctrl_a_selects_the_last_list_only_on_the_editor_page() {
        let select_all = with(VirtualKey::A, CTRL);
        assert_msg!(select_all, SHOTS, Message::SelectAllList);
        assert_msg!(select_all, SHOTS_BUSY, Message::SelectAllList);
        assert_no_msg!(select_all, EXPORT);
        assert_no_msg!(with(VirtualKey::A, both(CTRL, SHIFT)), SHOTS);
        assert_no_msg!(press(VirtualKey::A), SHOTS);
        assert!(key_outcome(&select_all, true, SHOTS).message.is_none());
    }

    #[test]
    fn space_is_always_swallowed_but_plays_only_on_shots() {
        let space = press(VirtualKey::SPACE);
        let on_shots = key_outcome(&space, false, SHOTS);
        assert!(on_shots.handled);
        assert!(matches!(on_shots.message, Some(Message::TimelinePlayPause)));
        // On Export, Space is swallowed so a focused button cannot be clicked.
        for state in [EXPORT] {
            let outcome = key_outcome(&space, false, state);
            assert!(outcome.handled, "state {state}");
            assert!(outcome.message.is_none());
        }
        // A held Space does not toggle again, but is still swallowed.
        let repeat = key_outcome(&held(VirtualKey::SPACE), false, SHOTS);
        assert!(repeat.handled);
        assert!(repeat.message.is_none());
    }

    #[test]
    fn typing_takes_every_key() {
        for event in [press(VirtualKey::SPACE), with(VirtualKey::Z, CTRL)] {
            let outcome = key_outcome(&event, true, SHOTS);
            assert!(!outcome.handled && outcome.message.is_none());
        }
    }

    #[test]
    fn letters_map_to_premiere_commands_on_shots() {
        assert_msg!(press(VirtualKey::K), SHOTS, Message::TimelinePause);
        assert_msg!(press(VirtualKey::L), SHOTS, Message::TimelinePlay);
        assert_no_msg!(press(VirtualKey::J), SHOTS);
        assert_msg!(press(VirtualKey::Q), SHOTS, Message::TimelineStartHere);
        assert_msg!(press(VirtualKey::W), SHOTS, Message::TimelineEndHere);
        assert_msg!(press(VirtualKey::I), SHOTS, Message::TimelineSetRangeEdge(false));
        assert_msg!(press(VirtualKey::O), SHOTS, Message::TimelineSetRangeEdge(true));
        assert_msg!(press(VirtualKey::S), SHOTS, Message::TimelineToggleSnap);
        assert_msg!(press(VirtualKey::M), SHOTS, Message::TimelineAddMarkerAtPlayhead);
        assert_msg!(with(VirtualKey::M, SHIFT), SHOTS, Message::TimelineNextMarker(1));
        assert_msg!(
            with(VirtualKey::M, both(CTRL, SHIFT)),
            SHOTS,
            Message::TimelineNextMarker(-1)
        );
        assert_msg!(
            with(VirtualKey::E, SHIFT),
            SHOTS,
            Message::TimelineToggleSelectedEnabled
        );
        // Plain E does nothing; Shift+E is the enable toggle.
        assert_no_msg!(press(VirtualKey::E), SHOTS);
    }

    #[test]
    fn ctrl_split_clear_range_and_file_keys() {
        assert_msg!(with(VirtualKey::K, CTRL), SHOTS, Message::TimelineSplit);
        assert_msg!(with(VirtualKey::B, CTRL), SHOTS, Message::TimelineSplit);
        assert_msg!(with(VirtualKey::X, both(CTRL, SHIFT)), SHOTS, Message::TimelineClearRange);
        assert_msg!(with(VirtualKey::N, CTRL), SHOTS, Message::NewProject);
        assert_msg!(with(VirtualKey::O, CTRL), SHOTS, Message::OpenProject);
        assert_msg!(with(VirtualKey::S, CTRL), SHOTS, Message::SaveCurrent);
        assert_msg!(with(VirtualKey::S, both(CTRL, SHIFT)), SHOTS, Message::SaveCopy);
        assert_msg!(with(VirtualKey::I, CTRL), SHOTS, Message::AddFiles);
        assert_msg!(with(VirtualKey::M, CTRL), EXPORT, Message::TabSelected(Tab::Export));
        assert_msg!(with(VirtualKey::M, CTRL), SHOTS, Message::TabSelected(Tab::Export));
    }

    #[test]
    fn oem_keys_match_by_virtual_key_or_scan_code() {
        // US layout: "=" reports VK_OEM_PLUS.
        assert_msg!(
            event(VK_OEM_PLUS, 0, InputModifiers::NONE, false),
            SHOTS,
            Message::TimelineZoomStep(1)
        );
        // A layout that reports another virtual key still matches the physical key.
        assert_msg!(
            event(0, SCAN_MINUS, InputModifiers::NONE, false),
            SHOTS,
            Message::TimelineZoomStep(-1)
        );
        assert_msg!(
            event(VK_OEM_5, 0, InputModifiers::NONE, false),
            SHOTS,
            Message::TimelineFitAll
        );
        assert_msg!(
            event(0, SCAN_BACKSLASH, InputModifiers::NONE, false),
            SHOTS,
            Message::TimelineFitAll
        );
        assert_msg!(
            event(VK_OEM_7, 0, InputModifiers::NONE, false),
            SHOTS,
            Message::TimelineRemoveRange
        );
        assert_msg!(
            event(0, SCAN_QUOTE, InputModifiers::NONE, false),
            SHOTS,
            Message::TimelineRemoveRange
        );
        assert_msg!(
            event(VK_OEM_2, 0, both(CTRL, SHIFT), false),
            SHOTS,
            Message::TimelineDuplicateSelected
        );
        assert_msg!(
            event(0, SCAN_SLASH, both(CTRL, SHIFT), false),
            SHOTS,
            Message::TimelineDuplicateSelected
        );
    }

    #[test]
    fn only_step_and_zoom_keys_repeat() {
        assert_msg!(held(VirtualKey::RIGHT), SHOTS, Message::TimelineStepFrame(1));
        assert_msg!(
            event(VK_OEM_MINUS, 0, InputModifiers::NONE, true),
            SHOTS,
            Message::TimelineZoomStep(-1)
        );
        for key in [
            VirtualKey::K,
            VirtualKey::L,
            VirtualKey::S,
            VirtualKey::I,
            VirtualKey::Q,
        ] {
            assert_no_msg!(held(key), SHOTS);
        }
        assert_no_msg!(held(VirtualKey::UP), SHOTS);
        assert_no_msg!(held(VirtualKey::DELETE), SHOTS);
    }

    #[test]
    fn arrows_step_frames_and_shift_steps_five() {
        assert_msg!(press(VirtualKey::LEFT), SHOTS, Message::TimelineStepFrame(-1));
        assert_msg!(with(VirtualKey::LEFT, SHIFT), SHOTS, Message::TimelineStepFrame(-5));
        assert_msg!(with(VirtualKey::RIGHT, SHIFT), SHOTS, Message::TimelineStepFrame(5));
    }

    #[test]
    fn home_end_paging_and_cuts() {
        assert_msg!(press(VirtualKey::HOME), SHOTS, Message::TimelineSeekEdge(false));
        assert_msg!(press(VirtualKey::END), SHOTS, Message::TimelineSeekEdge(true));
        assert_msg!(press(VirtualKey::PAGE_UP), SHOTS, Message::TimelinePageStep(-1));
        assert_msg!(press(VirtualKey::PAGE_DOWN), SHOTS, Message::TimelinePageStep(1));
        assert_msg!(press(VirtualKey::UP), SHOTS, Message::TimelinePrevCut);
        assert_msg!(press(VirtualKey::DOWN), SHOTS, Message::TimelineNextCut);
    }

    #[test]
    fn delete_and_backspace_do_nothing_on_the_export_page() {
        let export = pack_state(Tab::Export, false);
        for key in [VirtualKey::DELETE, VirtualKey::BACK] {
            assert_no_msg!(press(key), export);
            assert_no_msg!(with(key, SHIFT), export);
        }
        assert_no_msg!(with(VirtualKey::BACK, ALT), export);
    }

    #[test]
    fn delete_and_backspace_remove() {
        for state in [SHOTS] {
            for key in [VirtualKey::DELETE, VirtualKey::BACK] {
                assert_msg!(press(key), state, Message::TimelineDelete);
                assert_msg!(with(key, SHIFT), state, Message::TimelineDelete);
            }
            assert_msg!(with(VirtualKey::BACK, ALT), state, Message::TimelineDelete);
        }
    }

    #[test]
    fn timeline_keys_do_nothing_on_export() {
        for key in [
            VirtualKey::K,
            VirtualKey::Q,
            VirtualKey::I,
            VirtualKey::M,
            VirtualKey::LEFT,
        ] {
            assert_no_msg!(press(key), EXPORT);
        }
        assert_msg!(with(VirtualKey::Z, CTRL), SHOTS, Message::Undo);
    }

    #[test]
    fn file_keys_are_blocked_while_busy() {
        for key in [VirtualKey::N, VirtualKey::O, VirtualKey::S, VirtualKey::I, VirtualKey::M] {
            assert_no_msg!(with(key, CTRL), SHOTS_BUSY);
        }
    }

    #[test]
    fn undo_and_redo_keys() {
        assert_msg!(with(VirtualKey::Z, CTRL), SHOTS, Message::Undo);
        assert_msg!(with(VirtualKey::Z, both(CTRL, SHIFT)), SHOTS, Message::Redo);
        assert_msg!(with(VirtualKey::Y, CTRL), SHOTS, Message::Redo);
    }

    #[test]
    fn inactive_shell_leaves_keys_alone_and_held_undo_fires_once() {
        let undo = with(VirtualKey::Z, CTRL);
        assert!(!key_outcome(&undo, false, 0).handled);
        assert!(!key_outcome(&undo, true, SHOTS).handled);
        let repeat = event(VirtualKey::Z.0, 0x2c, CTRL, true);
        let outcome = key_outcome(&repeat, false, SHOTS);
        assert!(outcome.handled && outcome.message.is_none());
    }

    #[test]
    fn ime_process_key_uses_physical_history_keys_with_ctrl() {
        let process_z = event(0xe5, 0x2c, CTRL, false);
        assert_msg!(process_z, SHOTS, Message::Undo);
        assert_msg!(event(0xe5, 0x15, CTRL, false), SHOTS, Message::Redo);
        assert!(!key_outcome(&event(0xe5, 0x2c, ALT, false), false, SHOTS).handled);
        assert!(!key_outcome(&process_z, true, SHOTS).handled);
    }

    #[test]
    fn slider_owns_arrows_without_disabling_history() {
        let state = SHOTS | SLIDER_FOCUSED;
        assert!(!key_outcome(&press(VirtualKey::LEFT), false, state).handled);
        assert_msg!(with(VirtualKey::Z, CTRL), state, Message::Undo);
    }

    #[test]
    fn escape_cancels_only_on_shots() {
        assert_msg!(press(VirtualKey::ESCAPE), SHOTS, Message::TimelineCancelGesture);
    }

    #[test]
    fn pack_state_round_trips_page_and_busy() {
                assert_eq!(pack_state(Tab::Editor, true), SHOTS_BUSY);
        assert_eq!(pack_state(Tab::Export, false), EXPORT);
    }

    /// Every listed keyboard shortcut as (name, scan code, virtual key, modifiers, page, command).
    /// Scan codes above 0xFF are extended keys.
    type Shortcut = (&'static str, u32, u32, InputModifiers, u8, fn(&Message) -> bool);

    fn shortcuts() -> Vec<Shortcut> {
        const NONE: InputModifiers = InputModifiers::NONE;
        let cs = both(CTRL, SHIFT);
        macro_rules! is {
            ($pat:pat) => {
                |message: &Message| matches!(message, $pat)
            };
        }
        vec![
            ("Space", 0x39, 0x20, NONE, SHOTS, is!(Message::TimelinePlayPause)),
            ("K", 0x25, 0x4B, NONE, SHOTS, is!(Message::TimelinePause)),
            ("L", 0x26, 0x4C, NONE, SHOTS, is!(Message::TimelinePlay)),
            ("Left", 0xE04B, 0x25, NONE, SHOTS, is!(Message::TimelineStepFrame(-1))),
            ("Right", 0xE04D, 0x27, NONE, SHOTS, is!(Message::TimelineStepFrame(1))),
            ("Shift+Left", 0xE04B, 0x25, SHIFT, SHOTS, is!(Message::TimelineStepFrame(-5))),
            ("Shift+Right", 0xE04D, 0x27, SHIFT, SHOTS, is!(Message::TimelineStepFrame(5))),
            ("Up", 0xE048, 0x26, NONE, SHOTS, is!(Message::TimelinePrevCut)),
            ("Down", 0xE050, 0x28, NONE, SHOTS, is!(Message::TimelineNextCut)),
            ("Home", 0xE047, 0x24, NONE, SHOTS, is!(Message::TimelineSeekEdge(false))),
            ("End", 0xE04F, 0x23, NONE, SHOTS, is!(Message::TimelineSeekEdge(true))),
            ("Page Up", 0xE049, 0x21, NONE, SHOTS, is!(Message::TimelinePageStep(-1))),
            ("Page Down", 0xE051, 0x22, NONE, SHOTS, is!(Message::TimelinePageStep(1))),
            ("Ctrl+K", 0x25, 0x4B, CTRL, SHOTS, is!(Message::TimelineSplit)),
            ("Ctrl+B", 0x30, 0x42, CTRL, SHOTS, is!(Message::TimelineSplit)),
            ("Q", 0x10, 0x51, NONE, SHOTS, is!(Message::TimelineStartHere)),
            ("W", 0x11, 0x57, NONE, SHOTS, is!(Message::TimelineEndHere)),
            (",", 0x33, 0xBC, NONE, SHOTS, is!(Message::TimelineNudge(-1))),
            (".", 0x34, 0xBE, NONE, SHOTS, is!(Message::TimelineNudge(1))),
            ("Shift+,", 0x33, 0xBC, SHIFT, SHOTS, is!(Message::TimelineNudge(-5))),
            ("Shift+.", 0x34, 0xBE, SHIFT, SHOTS, is!(Message::TimelineNudge(5))),
            ("Delete", 0xE053, 0x2E, NONE, SHOTS, is!(Message::TimelineDelete)),
            ("Shift+Delete", 0xE053, 0x2E, SHIFT, SHOTS, is!(Message::TimelineDelete)),
            ("Backspace", 0x0E, 0x08, NONE, SHOTS, is!(Message::TimelineDelete)),
            ("Alt+Backspace", 0x0E, 0x08, ALT, SHOTS, is!(Message::TimelineDelete)),
            ("Shift+E", 0x12, 0x45, SHIFT, SHOTS, is!(Message::TimelineToggleSelectedEnabled)),
            ("Ctrl+Shift+/", 0x35, 0xBF, cs, SHOTS, is!(Message::TimelineDuplicateSelected)),
            ("Ctrl+Z", 0x2C, 0x5A, CTRL, SHOTS, is!(Message::Undo)),
            ("Ctrl+Shift+Z", 0x2C, 0x5A, cs, SHOTS, is!(Message::Redo)),
            ("Ctrl+Y", 0x15, 0x59, CTRL, SHOTS, is!(Message::Redo)),
            ("I", 0x17, 0x49, NONE, SHOTS, is!(Message::TimelineSetRangeEdge(false))),
            ("O", 0x18, 0x4F, NONE, SHOTS, is!(Message::TimelineSetRangeEdge(true))),
            ("Ctrl+Shift+X", 0x2D, 0x58, cs, SHOTS, is!(Message::TimelineClearRange)),
            ("'", 0x28, 0xDE, NONE, SHOTS, is!(Message::TimelineRemoveRange)),
            ("M", 0x32, 0x4D, NONE, SHOTS, is!(Message::TimelineAddMarkerAtPlayhead)),
            ("Shift+M", 0x32, 0x4D, SHIFT, SHOTS, is!(Message::TimelineNextMarker(1))),
            ("Ctrl+Shift+M", 0x32, 0x4D, cs, SHOTS, is!(Message::TimelineNextMarker(-1))),
            ("=", 0x0D, 0xBB, NONE, SHOTS, is!(Message::TimelineZoomStep(1))),
            ("-", 0x0C, 0xBD, NONE, SHOTS, is!(Message::TimelineZoomStep(-1))),
            ("\\", 0x2B, 0xDC, NONE, SHOTS, is!(Message::TimelineFitAll)),
            ("S", 0x1F, 0x53, NONE, SHOTS, is!(Message::TimelineToggleSnap)),
            ("Shift+Z", 0x2C, 0x5A, SHIFT, SHOTS, is!(Message::TimelineToggleFit)),
            ("Esc", 0x01, 0x1B, NONE, SHOTS, is!(Message::TimelineCancelGesture)),
            ("Delete again", 0xE053, 0x2E, NONE, SHOTS, is!(Message::TimelineDelete)),
            ("Ctrl+N", 0x31, 0x4E, CTRL, SHOTS, is!(Message::NewProject)),
            ("Ctrl+O", 0x18, 0x4F, CTRL, SHOTS, is!(Message::OpenProject)),
            ("Ctrl+S", 0x1F, 0x53, CTRL, SHOTS, is!(Message::SaveCurrent)),
            ("Ctrl+Shift+S", 0x1F, 0x53, cs, SHOTS, is!(Message::SaveCopy)),
            ("Ctrl+I", 0x17, 0x49, CTRL, SHOTS, is!(Message::AddFiles)),
            ("Ctrl+M", 0x32, 0x4D, CTRL, SHOTS, is!(Message::TabSelected(Tab::Export))),
        ]
    }

    fn physical(scan: u32, key: u32, modifiers: InputModifiers) -> KeyEventInfo {
        event(key, scan & 0xff, modifiers, false)
    }

    #[test]
    fn every_shortcut_fires_from_its_physical_key_and_never_while_typing() {
        for (name, scan, key, modifiers, state, expected) in shortcuts() {
            let event = physical(scan, key, modifiers);
            let got = message(&event, state);
            assert!(got.as_ref().is_some_and(expected), "{name}");
            let typing = key_outcome(&event, true, state);
            assert!(!typing.handled && typing.message.is_none(), "{name} while typing");
        }
    }

    /// Reads the layouts already loaded in this session; loads and activates nothing.
    #[test]
    fn us_and_thai_layouts_report_the_table_keys() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            GetKeyboardLayoutList, MAPVK_VSC_TO_VK_EX, MapVirtualKeyExW,
        };
        let mut layouts = [std::ptr::null_mut(); 32];
        let count = unsafe { GetKeyboardLayoutList(32, layouts.as_mut_ptr()) };
        for layout in &layouts[..usize::try_from(count).unwrap_or(0)] {
            let id = *layout as usize as u32;
            if id != 0x0409_0409 && id != 0x041E_041E {
                continue;
            }
            println!("checking layout {id:08X}");
            for (name, scan, key, ..) in shortcuts() {
                let scan = if scan > 0xff { 0xE000 | (scan & 0xff) } else { scan };
                let got = unsafe { MapVirtualKeyExW(scan, MAPVK_VSC_TO_VK_EX, *layout) };
                assert_eq!(got, key, "{name} on layout {id:08X}");
            }
        }
    }

    #[test]
    fn shortcut_list_covers_every_group_and_has_no_empty_rows() {
        assert!(SHORTCUT_GROUPS.len() >= 6);
        for group in SHORTCUT_GROUPS {
            assert!(!group.title.is_empty());
            assert!(!group.rows.is_empty(), "{} has rows", group.title);
            for (keys, action) in group.rows {
                assert!(!keys.is_empty() && !action.is_empty());
            }
        }
    }
}
