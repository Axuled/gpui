use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use gpui::FrameRequestSource;
use gpui_util::ResultExt;
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HWND, WAIT_OBJECT_0},
        Graphics::Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo},
        System::{
            Performance::QueryPerformanceFrequency,
            Threading::{
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE,
                SetWaitableTimer, TIMER_ALL_ACCESS, WaitForSingleObject,
            },
        },
    },
    core::PCWSTR,
};

static QPC_TICKS_PER_SECOND: LazyLock<u64> = LazyLock::new(|| {
    let mut frequency = 0;
    // SAFETY: The output pointer is valid for the duration of the call.
    if unsafe { QueryPerformanceFrequency(&mut frequency) }.is_err() {
        return 0;
    }
    frequency.try_into().unwrap_or_default()
});

const VSYNC_INTERVAL_THRESHOLD: Duration = Duration::from_millis(1);
const DEFAULT_VSYNC_INTERVAL: Duration = Duration::from_micros(16_666); // ~60Hz
const MAX_DWM_EARLY_WAKE_ATTEMPTS: usize = 2;

/// Reusable high-resolution Windows waitable timer (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`)
/// so fallback waits honor 120/165/240 Hz intervals instead of rounding up to ~15.6 ms.
struct HighResTimer(Option<HANDLE>);

impl HighResTimer {
    fn new() -> Self {
        let handle = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .ok();
        Self(handle)
    }

    fn sleep(&self, duration: Duration) {
        if duration.is_zero() {
            return;
        }
        if let Some(handle) = self.0 {
            let ticks_100ns = (duration.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64;
            let due_time = -ticks_100ns;
            if unsafe { SetWaitableTimer(handle, &due_time, 0, None, None, false) }.is_ok()
                && unsafe { WaitForSingleObject(handle, INFINITE) } == WAIT_OBJECT_0
            {
                return;
            }
        }
        std::thread::sleep(duration);
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        if let Some(handle) = self.0 {
            let _ = unsafe { CloseHandle(handle) };
        }
    }
}

pub(crate) struct VSyncProvider {
    interval: Duration,
    timer: HighResTimer,
    f: Box<dyn Fn() -> bool>,
}

impl VSyncProvider {
    pub(crate) fn new() -> Self {
        let interval = get_dwm_interval()
            .context("Failed to get DWM interval")
            .log_err()
            .unwrap_or(DEFAULT_VSYNC_INTERVAL);
        let f = Box::new(|| unsafe { DwmFlush().is_ok() });
        Self {
            interval,
            timer: HighResTimer::new(),
            f,
        }
    }

    pub(crate) fn refresh_interval(&mut self) {
        self.refresh_interval_with(get_dwm_interval);
    }

    fn refresh_interval_with(&mut self, query: impl FnOnce() -> Result<Duration>) {
        if let Some(interval) = query().context("Failed to refresh DWM interval").log_err() {
            self.interval = interval;
        }
    }

    pub(crate) fn wait_for_vsync(&self) -> FrameRequestSource {
        // When waking from idle right before a vblank (< 1 ms away), the first DwmFlush()
        // returns early even though DWM is healthy. Retry once so active wakes stay locked
        // to the compositor clock instead of dropping frames into a fallback sleep. Only
        // fall back to the high-resolution waitable timer when DwmFlush fails or returns
        // early twice in a row (monitor asleep or desktop occluded).
        let mut wait_succeeded = false;
        let mut elapsed = Duration::ZERO;
        for attempt in 0..MAX_DWM_EARLY_WAKE_ATTEMPTS {
            let vsync_start = Instant::now();
            wait_succeeded = (self.f)();
            elapsed = vsync_start.elapsed();
            if !wait_succeeded || elapsed >= VSYNC_INTERVAL_THRESHOLD {
                break;
            }
            if attempt == 0 {
                log::trace!("VSyncProvider::wait_for_vsync() early wake, retrying compositor wait");
            }
        }
        if !wait_succeeded || elapsed < VSYNC_INTERVAL_THRESHOLD {
            log::trace!("VSyncProvider::wait_for_vsync() took less time than expected");
            self.timer.sleep(self.interval);
            FrameRequestSource::LocalSchedule
        } else {
            FrameRequestSource::NativeCallback
        }
    }
}

fn get_dwm_interval() -> Result<Duration> {
    let mut timing_info = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut timing_info) }?;
    Ok(refresh_interval(&timing_info, *QPC_TICKS_PER_SECOND))
}

fn refresh_interval(timing: &DWM_TIMING_INFO, frequency: u64) -> Duration {
    // DWM has reported a qpcRefreshPeriod of 60 ticks. In that case use the
    // refresh rate in frames per second, inverted to seconds per frame.
    retrieve_duration(timing.qpcRefreshPeriod, frequency)
        .or_else(|| {
            retrieve_duration(
                timing.rateRefresh.uiDenominator.into(),
                timing.rateRefresh.uiNumerator.into(),
            )
        })
        .unwrap_or(DEFAULT_VSYNC_INTERVAL)
}

fn retrieve_duration(counts: u64, ticks_per_second: u64) -> Option<Duration> {
    if counts > ticks_per_second {
        return None;
    }

    // Scale before dividing. The frequency may be below one MHz or fractional
    // in MHz. Reject implausible intervals before narrowing or sleeping.
    let micros = (u128::from(counts) * 1_000_000).checked_div(ticks_per_second.into())?;
    (micros >= VSYNC_INTERVAL_THRESHOLD.as_micros()).then(|| Duration::from_micros(micros as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    fn timing(period: u64, numerator: u32, denominator: u32) -> DWM_TIMING_INFO {
        let mut timing = DWM_TIMING_INFO {
            qpcRefreshPeriod: period,
            ..Default::default()
        };
        timing.rateRefresh.uiNumerator = numerator;
        timing.rateRefresh.uiDenominator = denominator;
        timing
    }

    #[test]
    fn qpc_frequency_need_not_be_a_whole_number_of_mhz() {
        assert_eq!(
            refresh_interval(&timing(240_000, 120, 1), 14_400_000),
            Duration::from_micros(16_666)
        );
    }

    #[test]
    fn implausible_qpc_period_uses_the_fractional_refresh_rate() {
        for period in [60, 10_000_001] {
            assert_eq!(
                refresh_interval(&timing(period, 60_000, 1001), 10_000_000),
                Duration::from_micros(16_683)
            );
        }
    }

    #[test]
    fn one_second_is_valid_but_missing_timing_uses_the_default() {
        assert_eq!(
            refresh_interval(&timing(10_000_000, 0, 0), 10_000_000),
            Duration::from_secs(1)
        );
        assert_eq!(
            refresh_interval(&timing(0, 0, 0), 0),
            DEFAULT_VSYNC_INTERVAL
        );
    }

    #[test]
    fn successful_compositor_wait_reports_native_callback() {
        let provider = VSyncProvider {
            interval: Duration::ZERO,
            timer: HighResTimer::new(),
            f: Box::new(|| {
                std::thread::sleep(VSYNC_INTERVAL_THRESHOLD * 2);
                true
            }),
        };

        assert_eq!(
            provider.wait_for_vsync(),
            FrameRequestSource::NativeCallback
        );
    }

    #[test]
    fn failed_compositor_wait_reports_local_schedule_even_after_threshold() {
        let provider = VSyncProvider {
            interval: Duration::ZERO,
            timer: HighResTimer::new(),
            f: Box::new(|| {
                std::thread::sleep(VSYNC_INTERVAL_THRESHOLD * 2);
                false
            }),
        };

        assert_eq!(provider.wait_for_vsync(), FrameRequestSource::LocalSchedule);
    }

    #[test]
    fn early_active_wake_retries_once_and_reports_native_callback() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = calls.clone();
        let provider = VSyncProvider {
            interval: Duration::ZERO,
            timer: HighResTimer::new(),
            f: Box::new(move || {
                if calls_ref.fetch_add(1, Ordering::SeqCst) == 0 {
                    // Simulate waking < 1ms before the next vblank.
                    true
                } else {
                    std::thread::sleep(VSYNC_INTERVAL_THRESHOLD * 2);
                    true
                }
            }),
        };

        assert_eq!(
            provider.wait_for_vsync(),
            FrameRequestSource::NativeCallback
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn repeated_early_returns_fall_back_to_local_schedule() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = calls.clone();
        let provider = VSyncProvider {
            interval: Duration::ZERO,
            timer: HighResTimer::new(),
            f: Box::new(move || {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                true
            }),
        };

        assert_eq!(provider.wait_for_vsync(), FrameRequestSource::LocalSchedule);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn high_res_timer_sleeps_near_165hz_without_15ms_rounding() {
        let timer = HighResTimer::new();
        assert!(timer.0.is_some(), "high-resolution waitable timer should open on Windows 10+");
        let target = Duration::from_micros(6_061);
        let mut best = Duration::MAX;
        for _ in 0..3 {
            let start = Instant::now();
            timer.sleep(target);
            best = best.min(start.elapsed());
        }
        assert!(
            best < Duration::from_millis(12),
            "expected sub-12ms 165Hz fallback sleep, got {best:?}"
        );
    }

    #[test]
    fn refresh_interval_updates_on_display_change_and_keeps_valid_fallback_on_error() {
        let mut provider = VSyncProvider {
            interval: Duration::from_micros(16_666),
            timer: HighResTimer::new(),
            f: Box::new(|| true),
        };
        provider.refresh_interval_with(|| Ok(Duration::from_micros(6_061)));
        assert_eq!(provider.interval, Duration::from_micros(6_061));

        provider.refresh_interval_with(|| Err(anyhow::anyhow!("transient DWM error")));
        assert_eq!(provider.interval, Duration::from_micros(6_061));
    }
}
