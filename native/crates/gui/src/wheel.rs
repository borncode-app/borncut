//! Mouse wheel over the timeline and the preview volume. Notches come from a low-level hook
//! (hwwheel.rs), posted to the window and taken in the UI thread's message hook (see keys.rs).
//! That is the only path: WinUI gets real wheel input without any window message.
//!
//! Whether a notch is over the timeline comes from where the pointer was at the notch and the
//! window's size at that moment, never from remembered pointer state.

use std::cell::Cell;

use windows_reactor::Callback;
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_MENU;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetClientRect, MSG, WM_KEYUP, WM_NULL, WM_SYSKEYDOWN, WM_SYSKEYUP,
    WindowFromPoint,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;

use crate::timeline::{CANVAS_LEFT, PAGE_BOTTOM, PAGE_SIDE, canvas_top_in_card};
use crate::{Message, keys, hwwheel, rows, scale};

/// Where on the timeline card a notch happened, in canvas coordinates. `y` is negative over the
/// toolbar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WheelAt {
    pub(crate) x: f64,
    pub(crate) y: f64,
}

/// What the view last drew: whether the timeline can take the wheel at all, and the height taken
/// below the page by the export status line.
#[derive(Clone, Copy, Default)]
pub(crate) struct Area {
    pub(crate) active: bool,
    pub(crate) below: f64,
}

thread_local! {
    static AREA: Cell<Area> = const { Cell::new(Area { active: false, below: 0.0 }) };
    /// Alt took part in a zoom, so releasing it must not open the window menu.
    static ALT_USED: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn set_area(area: Area) {
    AREA.set(area);
}

/// The canvas position of a point of the window's content (`x`, `y` and `size` in layout units),
/// or `None` outside the timeline card.
fn locate(x: f64, y: f64, size: (f64, f64), below: f64, card_h: f64) -> Option<WheelAt> {
    let bottom = size.1 - below - PAGE_BOTTOM;
    let top = bottom - card_h;
    ((PAGE_SIDE..size.0 - PAGE_SIDE).contains(&x) && (top..bottom).contains(&y)).then(|| WheelAt {
        x: x - CANVAS_LEFT,
        y: y - top - canvas_top_in_card(),
    })
}

/// Handles one queued message of `window` or a child of it. A wheel notch over the timeline is
/// sent to the app and the message emptied, so that it acts exactly once.
pub(crate) fn on_message(window: HWND, message: &mut MSG, send: &Callback<Message>) {
    if message.message == WM_SYSKEYDOWN && message.wParam == usize::from(VK_MENU) {
        if message.lParam & (1 << 30) == 0 {
            ALT_USED.set(false);
        }
        return;
    }
    if message.message == WM_SYSKEYUP && message.wParam == usize::from(VK_MENU) {
        if ALT_USED.replace(false) {
            keys::trace(format_args!("wheel alt_release menu=suppressed"));
            message.message = WM_KEYUP;
        }
        return;
    }
    if message.message != hwwheel::message() {
        return;
    }
    let notch = hwwheel::Notch::unpack(message.wParam, message.lParam);
    message.message = WM_NULL;
    if !hwwheel::in_foreground() || unsafe { IsWindowEnabled(window) } == 0 {
        return;
    }
    let delta = notch.delta;
    let has = |flag: usize| notch.flags & flag != 0;
    let (ctrl, shift, alt) = (
        has(hwwheel::CTRL),
        has(hwwheel::SHIFT),
        has(hwwheel::ALT),
    );
    let horizontal = has(hwwheel::HORIZONTAL);
    let screen = POINT {
        x: notch.x,
        y: notch.y,
    };
    keys::trace(format_args!(
        "hwwheel delta={delta} flags={} screen={},{}",
        notch.flags, screen.x, screen.y
    ));
    // The hook sees the whole PC: only a pointer that is really over this window counts. Another
    // window on top, a list that is open and the desktop all have a different root.
    let under = unsafe { GetAncestor(WindowFromPoint(screen), GA_ROOT) };
    let ours = under == window || keys::own_tooltip(under);
    let mut point = screen;
    let mut client = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let known = ours && unsafe {
        ScreenToClient(window, &mut point) != 0 && GetClientRect(window, &mut client) != 0
    };
    let area = AREA.get();
    let unit = f64::from(unsafe { GetDpiForWindow(window) }.max(96)) / 96.0 * scale::test_scale();
    let at = (known && area.active)
        .then(|| {
            locate(
                f64::from(point.x) / unit,
                f64::from(point.y) / unit,
                (
                    f64::from(client.right) / unit,
                    f64::from(client.bottom) / unit,
                ),
                area.below,
                rows::card_h(),
            )
        })
        .flatten();
    let popup = at.is_some() && keys::popup_open();
    let take = at.filter(|_| !popup && delta != 0);
    keys::trace(format_args!(
        "wheel delta={delta} ctrl={ctrl} shift={shift} alt={alt} screen={},{} ours={ours} active={} popup={popup} over_timeline={} at={:?}",
        screen.x,
        screen.y,
        area.active,
        take.is_some(),
        at,
    ));
    let Some(at) = take else {
        // Over the preview volume a notch is 5 %.
        if known && area.active && delta != 0 && crate::volume::hovered() && !keys::popup_open() {
            send.call(Message::PreviewVolumeStep(delta.signum() * crate::volume::STEP));
        }
        return;
    };
    ALT_USED.set(ALT_USED.get() || alt);
    send.call(Message::TimelineWheel {
        delta,
        ctrl,
        alt,
        shift,
        horizontal,
        at,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_card_takes_the_wheel() {
        let size = (1180.0, 780.0);
        let card = 200.0;
        let top = 780.0 - PAGE_BOTTOM - card;
        let at = locate(CANVAS_LEFT + 300.0, top + canvas_top_in_card() + 5.0, size, 0.0, card);
        assert_eq!(at, Some(WheelAt { x: 300.0, y: 5.0 }));
        // The toolbar is part of the card, above the canvas.
        assert!(locate(600.0, top + 2.0, size, 0.0, card).is_some_and(|at| at.y < 0.0));
        // The clip list and preview above, the margins around, the status line below.
        assert_eq!(locate(600.0, top - 1.0, size, 0.0, card), None);
        assert_eq!(locate(PAGE_SIDE - 1.0, top + 50.0, size, 0.0, card), None);
        assert_eq!(locate(1180.0 - PAGE_SIDE, top + 50.0, size, 0.0, card), None);
        assert_eq!(locate(600.0, 779.0, size, 0.0, card), None);
        // With an export status line the card sits higher.
        assert!(locate(600.0, top - 20.0, size, 30.0, card).is_some());
        assert_eq!(locate(600.0, 780.0 - PAGE_BOTTOM - 10.0, size, 30.0, card), None);
    }
}
