//! Display scaling. WinUI lays out in scale-independent units; what is left to this app is the
//! size the window starts at and how many pixels its thumbnails need.

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETWORKAREA, SystemParametersInfoW};

/// Room for the title bar, borders and the gap to the screen's edges.
const FRAME: (f64, f64) = (16.0, 40.0);

/// Test builds only: `BORNCUT_UI_SCALE=1.5` draws the page as a 150 % display would on this
/// one. Always 1 in a release.
pub(crate) fn test_scale() -> f64 {
    #[cfg(feature = "pointer-probe")]
    if let Some(scale) = std::env::var("BORNCUT_UI_SCALE")
        .ok()
        .and_then(|text| text.parse::<f64>().ok())
        .filter(|scale| (1.0..=2.0).contains(scale))
    {
        return scale;
    }
    1.0
}

/// Physical pixels per layout unit on the primary display.
pub(crate) fn display_scale() -> f64 {
    f64::from(unsafe { GetDpiForSystem() }.max(96)) / 96.0 * test_scale()
}

/// `wanted` cut down to what the primary display's work area holds, in layout units.
pub(crate) fn fit_to_screen(wanted: (f64, f64)) -> (f64, f64) {
    let mut area = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let known = unsafe {
        SystemParametersInfoW(SPI_GETWORKAREA, 0, std::ptr::from_mut(&mut area).cast(), 0)
    } != 0;
    if !known {
        return wanted;
    }
    let scale = display_scale();
    fit(
        wanted,
        (
            f64::from(area.right - area.left) / scale,
            f64::from(area.bottom - area.top) / scale,
        ),
    )
}

fn fit(wanted: (f64, f64), work: (f64, f64)) -> (f64, f64) {
    (
        wanted.0.min(work.0 - FRAME.0).floor(),
        wanted.1.min(work.1 - FRAME.1).floor(),
    )
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn the_window_starts_inside_the_screen() {
        // 1920 x 1080 with a taskbar, at 100, 125 and 150 %.
        assert_eq!(fit((1180.0, 780.0), (1920.0, 1032.0)), (1180.0, 780.0));
        assert_eq!(fit((1180.0, 780.0), (1536.0, 825.6)), (1180.0, 780.0));
        let (width, height) = fit((1180.0, 780.0), (1280.0, 688.0));
        assert_eq!((width, height), (1180.0, 648.0));
        // Still no smaller than the window's minimum.
        assert!(width >= 920.0 && height >= 620.0);
    }
}
