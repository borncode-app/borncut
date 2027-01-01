//! Waking once per vertical blank. `DwmFlush` alone returns a whole refresh or more late on a few
//! percent of the calls at 165 Hz, which holds the picture that long on screen, so the wait is a
//! high-resolution timer on the compositor's own blank grid. `DwmFlush` stays as the fallback.

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForSingleObject,
};

/// How long after the blank to wake. Measured at 165 Hz: 2-3 ms showed 99.9 % of frames for the
/// intended number of refreshes; 1, 4 and 5 ms were 98, 97 and 84 %.
const AFTER_SECONDS: f64 = 0.0025;

pub(crate) struct Blank {
    timer: Option<HANDLE>,
    frequency: i64,
    /// The last time waited for, so that one blank is not served twice.
    last: i64,
}

impl Blank {
    pub(crate) fn new() -> Self {
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .ok();
        let mut frequency = 0;
        let _ = unsafe { QueryPerformanceFrequency(&mut frequency) };
        Self {
            timer,
            frequency,
            last: 0,
        }
    }

    pub(crate) fn wait(&mut self) {
        if self.on_the_grid().is_none() {
            unsafe {
                let _ = DwmFlush();
            }
        }
    }

    fn on_the_grid(&mut self) -> Option<()> {
        let timer = self.timer?;
        let mut info = DWM_TIMING_INFO {
            cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
            ..Default::default()
        };
        unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut info) }.ok()?;
        let mut now = 0;
        unsafe { QueryPerformanceCounter(&mut now) }.ok()?;
        let target = next(
            info.qpcVBlank as i64 + (AFTER_SECONDS * self.frequency as f64) as i64,
            info.qpcRefreshPeriod as i64,
            now,
            self.last,
        )?;
        // Relative due times are negative, in units of 100 ns.
        let due = -((target - now) * 10_000_000 / self.frequency.max(1)).max(1);
        unsafe {
            SetWaitableTimer(timer, &due, 0, None, None, false).ok()?;
            WaitForSingleObject(timer, 100);
        }
        self.last = target;
        Some(())
    }
}

impl Drop for Blank {
    fn drop(&mut self) {
        if let Some(timer) = self.timer {
            unsafe {
                let _ = CloseHandle(timer);
            }
        }
    }
}

/// The first point of the grid through `anchor` after `now` and at least half a period after `last`.
/// None when the compositor reports nothing usable.
fn next(anchor: i64, period: i64, now: i64, last: i64) -> Option<i64> {
    if period <= 0 || (now - anchor).abs() / period > 1000 {
        return None;
    }
    let after = now.max(last + period / 2);
    Some(anchor + (after - anchor).div_euclid(period) * period + period)
}

#[cfg(test)]
mod tests {
    use super::next;

    #[test]
    fn each_blank_is_served_once() {
        assert_eq!(next(100, 60, 105, 0), Some(160));
        assert_eq!(next(100, 60, 159, 160), Some(220));
        assert_eq!(next(400, 60, 165, 160), Some(220));
        assert_eq!(next(100, 0, 105, 0), None);
    }
}
