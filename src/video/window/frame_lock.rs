// SPDX-License-Identifier: GPL-3.0-or-later

//! Frame lock (`[display] frame_lock`): compute each emulated frame as late
//! as the display allows. With display sync on, a picture handed over after a
//! refresh's deadline waits for the next one, and one handed over long before
//! it just sits in the queue while the input it was computed from grows old.
//! So while the lock holds, the display's refresh is the frame clock: the
//! emulator runs a whole number of refreshes per frame (NTSC at exactly 60 on
//! a 120 Hz display, 0.3 % fast, with the audio resampled to match), and each
//! frame starts only as long before its refresh as handing it over takes plus
//! the host work to compute it.
//!
//! The deadline was measured with `tools/deadline-test` on macOS in
//! fullscreen at 120 Hz: a picture needs a little over one refresh, about
//! 10 to 11 ms, between hand-over and the screen. The lock only engages where
//! that holds: macOS, fullscreen, display sync on, a refresh of 100 Hz or
//! more. Beam racing also runs at 60 Hz (one refresh per frame, 0.1 % fast),
//! where the plain lock's deadline is untested.

use crate::timebase::{Duration, Instant};
use std::collections::VecDeque;

/// Hand a frame over this long before its refresh, on top of one period.
const HAND_OVER_SLACK: Duration = Duration::from_micros(2500);
/// A hand-over later than this on top of one period has probably missed.
const MISS_SLACK: Duration = Duration::from_micros(1500);
/// Longest refresh period the measured deadline is trusted for.
const MAX_PERIOD: Duration = Duration::from_micros(17_000);
/// How far the emulated rate may be bent to fit the display.
const SPEED_TOLERANCE: f64 = 0.02;
/// Room kept between the expected end of the work and the hand-over.
const WORK_MARGIN: Duration = Duration::from_micros(1000);
/// Work assumed before anything has been measured.
const INITIAL_WORK: Duration = Duration::from_millis(8);
const MIN_BUDGET: Duration = Duration::from_millis(2);
/// Frames of measured work the budget is taken from (two seconds at 60).
const WORK_WINDOW: usize = 120;
const LOG_INTERVAL: Duration = Duration::from_secs(5);
/// Frames in a row a new frame length must hold before it is believed.
const ODD_LENGTH_FRAMES: u32 = 8;

/// The display's refresh grid.
#[derive(Clone, Copy, Debug)]
pub(super) struct DisplayTiming {
    /// Any one refresh, past or upcoming.
    pub vsync: Instant,
    pub period: Duration,
}

/// How an emulated frame rate sits on a display.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Cadence {
    /// Refreshes each emulated frame stays up.
    pub refreshes: u32,
    /// Speed the emulator has to run at, relative to real time.
    pub speed: f64,
}

/// The cadence for frames lasting `frame_seconds` of emulated time, or `None`
/// when the display cannot show them evenly (PAL on 120 Hz) or its refresh is
/// too slow for the measured deadline.
pub(super) fn cadence(period: Duration, frame_seconds: f64) -> Option<Cadence> {
    let period_seconds = period.as_secs_f64();
    if period_seconds <= 0.0 || period > MAX_PERIOD || !frame_seconds.is_finite() {
        return None;
    }
    let refreshes = (frame_seconds / period_seconds).round();
    if !(1.0..=8.0).contains(&refreshes) {
        return None;
    }
    let speed = frame_seconds / (refreshes * period_seconds);
    ((speed - 1.0).abs() <= SPEED_TOLERANCE).then_some(Cadence {
        refreshes: refreshes as u32,
        speed,
    })
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Plan {
    /// When to sample input and start computing.
    pub start: Instant,
    /// The refresh the frame is meant for.
    pub aim: Instant,
    period: Duration,
}

#[derive(Default)]
pub(super) struct FrameScheduler {
    planned: Option<Plan>,
    in_flight: Option<(Plan, Instant)>,
    last_aim: Option<Instant>,
    work: VecDeque<Duration>,
    frames: u64,
    late: u64,
    /// Input sample to the aimed-at refresh, for the latest frame.
    latest_lead: Duration,
    logged: Option<(Instant, u64, u64)>,
    /// When the present call of the frame in flight began.
    present_began: Option<Instant>,
    /// When the emulation of the frame in flight finished.
    step_done_at: Option<Instant>,
    split_step: Duration,
    /// Sums since the last log line of the work before the present call and
    /// of the call itself (which can block on the display), and their count.
    split_before: Duration,
    split_call: Duration,
    split_frames: u32,
    /// Timestamps of the marks the frame in flight passed, in `MARKS` slots.
    marks: [Option<Instant>; MARKS],
    /// Sums since the last log line of the stretches between the marks.
    split_marks: [Duration; MARKS + 1],
    /// Beam-race probe: per strip of the frame in flight, its scan fraction
    /// (0 = first picture row, 1 = last) and the host time since the frame's
    /// start at which the strip had been emulated.
    strips: Vec<(f64, Duration)>,
    probe_need_sum: Duration,
    probe_need_worst: Duration,
    probe_frames: u32,
    probe_strips: u32,
    /// Beam racing: when set, the lead before the display's scan of a frame
    /// that emulation starts (instead of a whole frame's worth).
    race_lead: Option<Duration>,
}

/// What painting and uploading one strip is assumed to cost the host in the
/// beam-race probe (measured 0.1 to 1.2 ms in the strip render test).
const PROBE_STRIP_COST: Duration = Duration::from_micros(600);
/// The least time before its scan a raced frame needs to start: emulating and
/// rendering the first strip.
const RACE_START_FLOOR: Duration = Duration::from_millis(7);

/// Safety margin a raced strip would keep ahead of the scan in the probe.
const PROBE_MARGIN: Duration = Duration::from_micros(1500);

/// Number of marks between the end of emulation and the present call.
pub const MARKS: usize = 3;

impl FrameScheduler {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Time to set aside for computing a frame: nearly the worst of the
    /// recent ones, so one hitch does not push every frame earlier.
    fn budget(&self, limit: Duration) -> Duration {
        let expected = if self.work.is_empty() {
            INITIAL_WORK
        } else {
            let mut sorted: Vec<Duration> = self.work.iter().copied().collect();
            sorted.sort_unstable();
            sorted[(sorted.len() * 98 / 100).min(sorted.len() - 1)] + WORK_MARGIN
        };
        expected.clamp(MIN_BUDGET, limit.max(MIN_BUDGET))
    }

    /// The next frame's plan; the same one until [`Self::begin`] takes it.
    pub fn plan(&mut self, now: Instant, timing: DisplayTiming, cadence: Cadence) -> Plan {
        if let Some(plan) = self.planned {
            return plan;
        }
        let period = timing.period;
        let frame = period * cadence.refreshes;
        let budget = self.budget(frame);
        let lead = match self.race_lead {
            Some(lead) => lead,
            None => period + HAND_OVER_SLACK + budget,
        };
        // A raced frame cannot start before the previous one finished, which
        // is well into the previous refresh pair. Asking for the whole lead
        // from `now` would push every frame one refresh pair back (40 fps);
        // what the first strip needs is a few milliseconds, and the frame
        // simply starts as early as it can.
        let wanted = if self.race_lead.is_some() {
            lead.min(RACE_START_FLOOR)
        } else {
            lead
        };
        let mut earliest = now + wanted;
        if let Some(last) = self.last_aim {
            earliest = earliest.max(last + frame - period / 2);
        }
        // The first refresh of the grid at or after `earliest`.
        let step = period.as_nanos().max(1);
        let aim = if earliest >= timing.vsync {
            let n = (earliest - timing.vsync).as_nanos().div_ceil(step);
            timing.vsync + Duration::from_nanos((n * step) as u64)
        } else {
            let n = (timing.vsync - earliest).as_nanos() / step;
            timing.vsync - Duration::from_nanos((n * step) as u64)
        };
        let plan = Plan {
            start: aim - lead,
            aim,
            period,
        };
        self.planned = Some(plan);
        plan
    }

    /// Beam racing wants (or no longer wants) the next frames planned to
    /// start `lead` before the scan that shows them.
    pub fn set_race_lead(&mut self, lead: Option<Duration>) {
        if self.race_lead != lead {
            self.race_lead = lead;
            // A plan made under the other lead is stale.
            self.planned = None;
        }
    }

    /// Whether the plan in force is a beam-race plan.
    pub fn race_active(&self) -> bool {
        self.race_lead.is_some()
    }

    /// The frame in flight: the refresh it is aimed at, the refresh period
    /// and when its emulation started.
    pub fn race_anchor(&self) -> Option<(Instant, Duration, Instant)> {
        self.in_flight
            .map(|(plan, started)| (plan.aim, plan.period, started))
    }

    /// The frame in flight was raced strip by strip and its last strip is
    /// on its way to the display at `now`.
    pub fn race_done(&mut self, now: Instant) {
        let Some((plan, started)) = self.in_flight.take() else {
            return;
        };
        self.step_done_at = None;
        self.present_began = None;
        self.marks = [None; MARKS];
        self.strips.clear();
        if self.work.len() == WORK_WINDOW {
            self.work.pop_front();
        }
        self.work.push_back(now.saturating_duration_since(started));
        self.frames += 1;
        self.latest_lead = plan.aim.saturating_duration_since(started);
    }

    /// The planned frame starts now.
    pub fn begin(&mut self, now: Instant) {
        if let Some(plan) = self.planned.take() {
            self.last_aim = Some(plan.aim);
            self.in_flight = Some((plan, now));
        }
    }

    /// The emulation of the frame started last finished at `now`.
    pub fn step_done(&mut self, now: Instant) {
        if self.in_flight.is_some() {
            self.step_done_at = Some(now);
        }
    }

    /// A new frame's strips begin: drop any left from a frame that was never
    /// handed to the display (a burst of several steps per present).
    pub fn strips_begin(&mut self) {
        self.strips.clear();
    }

    /// The beam-race probe: a strip covering the fraction
    /// `top` of the picture downwards, has been emulated at `now`.
    pub fn strip_ready(&mut self, top: f64, now: Instant) {
        if let Some((_, started)) = self.in_flight {
            self.strips
                .push((top, now.saturating_duration_since(started)));
        }
    }

    /// The frame started last passed mark `slot` (0..MARKS) at `now`.
    pub fn mark(&mut self, slot: usize, now: Instant) {
        if self.in_flight.is_some() && slot < MARKS {
            self.marks[slot] = Some(now);
        }
    }

    /// The present call of the frame started last begins at `now`.
    pub fn present_starting(&mut self, now: Instant) {
        if self.in_flight.is_some() {
            self.present_began = Some(now);
        }
    }

    /// The frame started last was handed to the display at `now`.
    pub fn presented(&mut self, now: Instant) {
        let Some((plan, started)) = self.in_flight.take() else {
            return;
        };
        let step_done = self.step_done_at.take();
        if let Some(done) = step_done {
            self.split_step += done.saturating_duration_since(started);
        }
        if let (Some(began), Some(done)) = (self.present_began, step_done) {
            let mut at = done;
            for slot in 0..MARKS {
                if let Some(t) = self.marks[slot] {
                    self.split_marks[slot] += t.saturating_duration_since(at);
                    at = t;
                }
            }
            self.split_marks[MARKS] += began.saturating_duration_since(at);
        }
        self.marks = [None; MARKS];
        if !self.strips.is_empty() {
            // Had emulation started `need` before the scan reached the first
            // row, every strip would have been painted and uploaded just in
            // time for the scan that follows it.
            let mut need = Duration::ZERO;
            for (i, &(top, ready)) in self.strips.iter().enumerate() {
                let deadline = plan.period.mul_f64(top);
                let done = ready + PROBE_STRIP_COST * (i as u32 + 1) + PROBE_MARGIN;
                need = need.max(done.saturating_sub(deadline));
            }
            self.probe_need_sum += need;
            self.probe_need_worst = self.probe_need_worst.max(need);
            self.probe_frames += 1;
            self.probe_strips = self.strips.len() as u32;
            self.strips.clear();
        }
        if let Some(began) = self.present_began.take() {
            self.split_before += began.saturating_duration_since(started);
            self.split_call += now.saturating_duration_since(began);
            self.split_frames += 1;
        }
        if self.work.len() == WORK_WINDOW {
            self.work.pop_front();
        }
        self.work.push_back(now.saturating_duration_since(started));
        self.frames += 1;
        if now + plan.period + MISS_SLACK > plan.aim {
            self.late += 1;
        }
        self.latest_lead = plan.aim.saturating_duration_since(started);
    }

    /// The performance overlay's line: input sample to refresh, and the
    /// frames handed over too late since the lock engaged.
    pub fn overlay_line(&self) -> Option<String> {
        (self.frames > 0).then(|| {
            format!(
                "lock {:.0} ms late {}",
                self.latest_lead.as_secs_f64() * 1000.0,
                self.late
            )
        })
    }

    /// The beam-race probe's line, printed with the frame lock's own.
    pub fn probe_line(&mut self) -> Option<String> {
        if self.probe_frames == 0 {
            return None;
        }
        let n = f64::from(self.probe_frames);
        let line = format!(
            "beam race probe: {} frames in {} strips; emulation would have to start {:.1} ms before the scan on average, {:.1} ms at worst (whole frames now: {:.1} ms)",
            self.probe_frames,
            self.probe_strips,
            self.probe_need_sum.as_secs_f64() * 1000.0 / n,
            self.probe_need_worst.as_secs_f64() * 1000.0,
            self.latest_lead.as_secs_f64() * 1000.0,
        );
        self.probe_need_sum = Duration::ZERO;
        self.probe_need_worst = Duration::ZERO;
        self.probe_frames = 0;
        Some(line)
    }

    /// A summary every few seconds, for the log.
    pub fn log_line(&mut self, now: Instant) -> Option<String> {
        let Some((at, frames, late)) = self.logged else {
            self.logged = Some((now, self.frames, self.late));
            return None;
        };
        if now.saturating_duration_since(at) < LOG_INTERVAL {
            return None;
        }
        self.logged = Some((now, self.frames, self.late));
        let n = self.split_frames.max(1);
        let before = self.split_before.as_secs_f64() * 1000.0 / f64::from(n);
        let call = self.split_call.as_secs_f64() * 1000.0 / f64::from(n);
        let step = self.split_step.as_secs_f64() * 1000.0 / f64::from(n);
        self.split_step = Duration::ZERO;
        self.split_before = Duration::ZERO;
        self.split_call = Duration::ZERO;
        self.split_frames = 0;
        let parts = self
            .split_marks
            .map(|d| d.as_secs_f64() * 1000.0 / f64::from(n));
        self.split_marks = [Duration::ZERO; MARKS + 1];
        Some(format!(
            "frame lock: {} frames, {} late; input to refresh {:.1} ms, work budget {:.1} ms (average: {:.1} ms emulating, {:.1} ms from there to the present call, {:.1} ms in it; the stretch in between: {:.1} ms after the step, {:.1} to the redraw, {:.1} in its set-up, {:.1} copying the picture)",
            self.frames - frames,
            self.late - late,
            self.latest_lead.as_secs_f64() * 1000.0,
            self.budget(Duration::from_secs(1)).as_secs_f64() * 1000.0,
            step,
            (before - step).max(0.0),
            call,
            parts[0],
            parts[1],
            parts[2],
            parts[3],
        ))
    }
}

/// Sleep until shortly before `target`, then spin: the host's sleep is not
/// exact enough for a deadline.
pub(super) fn wait_until(target: Instant) {
    const SPIN: Duration = Duration::from_micros(700);
    if let Some(wait) = target.checked_duration_since(Instant::now()) {
        if wait > SPIN {
            std::thread::sleep(wait - SPIN);
        }
    }
    while Instant::now() < target {
        std::hint::spin_loop();
    }
}

#[cfg(target_os = "macos")]
mod clock {
    //! The refresh grid from a `CVDisplayLink`.

    use super::DisplayTiming;
    use crate::timebase::{Duration, Instant};
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// The leading fields of `CVTimeStamp`; only ever read through the
    /// pointer CoreVideo passes in.
    #[repr(C)]
    struct TimeStamp {
        version: u32,
        video_time_scale: i32,
        video_time: i64,
        host_time: u64,
        rate_scalar: f64,
        video_refresh_period: i64,
    }

    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }

    type Callback = unsafe extern "C" fn(
        *mut c_void,
        *const TimeStamp,
        *const TimeStamp,
        u64,
        *mut u64,
        *mut c_void,
    ) -> i32;

    #[link(name = "CoreVideo", kind = "framework")]
    extern "C" {
        fn CVDisplayLinkCreateWithCGDisplay(display: u32, link: *mut *mut c_void) -> i32;
        fn CVDisplayLinkSetOutputCallback(
            link: *mut c_void,
            callback: Callback,
            context: *mut c_void,
        ) -> i32;
        fn CVDisplayLinkStart(link: *mut c_void) -> i32;
        fn CVDisplayLinkStop(link: *mut c_void) -> i32;
        fn CVDisplayLinkRelease(link: *mut c_void);
    }

    extern "C" {
        fn mach_absolute_time() -> u64;
        fn mach_timebase_info(info: *mut Timebase) -> i32;
    }

    #[derive(Default)]
    struct Shared {
        host_time: AtomicU64,
        period_ns: AtomicU64,
    }

    unsafe extern "C" fn output(
        _link: *mut c_void,
        _now: *const TimeStamp,
        output: *const TimeStamp,
        _flags_in: u64,
        _flags_out: *mut u64,
        context: *mut c_void,
    ) -> i32 {
        // SAFETY: CoreVideo passes a valid stamp, and `context` is the
        // `Shared` that `DisplayClock` keeps alive until the link has stopped.
        let (stamp, shared) = unsafe { (&*output, &*(context as *const Shared)) };
        if stamp.video_time_scale > 0 && stamp.video_refresh_period > 0 {
            let period =
                stamp.video_refresh_period as u128 * 1_000_000_000 / stamp.video_time_scale as u128;
            shared.period_ns.store(period as u64, Ordering::Relaxed);
            shared.host_time.store(stamp.host_time, Ordering::Release);
        }
        0
    }

    pub(in super::super) struct DisplayClock {
        display: u32,
        link: *mut c_void,
        shared: Box<Shared>,
        timebase: (u32, u32),
    }

    impl DisplayClock {
        pub fn new(display: u32) -> Option<Self> {
            let mut timebase = Timebase { numer: 0, denom: 0 };
            // SAFETY: plain out-parameter call.
            if unsafe { mach_timebase_info(&mut timebase) } != 0 || timebase.denom == 0 {
                return None;
            }
            let mut link = std::ptr::null_mut();
            // SAFETY: plain out-parameter call.
            if unsafe { CVDisplayLinkCreateWithCGDisplay(display, &mut link) } != 0
                || link.is_null()
            {
                return None;
            }
            let shared = Box::new(Shared::default());
            let clock = Self {
                display,
                link,
                shared,
                timebase: (timebase.numer, timebase.denom),
            };
            let context = &*clock.shared as *const Shared as *mut c_void;
            // SAFETY: `link` is live and `context` outlives it: `drop` stops
            // the link before the box is freed.
            let started = unsafe {
                CVDisplayLinkSetOutputCallback(clock.link, output, context) == 0
                    && CVDisplayLinkStart(clock.link) == 0
            };
            started.then_some(clock)
        }

        pub fn display(&self) -> u32 {
            self.display
        }

        pub fn timing(&self) -> Option<DisplayTiming> {
            let host = self.shared.host_time.load(Ordering::Acquire);
            let period = self.shared.period_ns.load(Ordering::Relaxed);
            if host == 0 || period == 0 {
                return None;
            }
            // SAFETY: no arguments.
            let ticks_now = unsafe { mach_absolute_time() };
            let now = Instant::now();
            let (numer, denom) = self.timebase;
            let apart = Duration::from_nanos(
                (u128::from(host.abs_diff(ticks_now)) * u128::from(numer) / u128::from(denom))
                    as u64,
            );
            let vsync = if host >= ticks_now {
                now.checked_add(apart)?
            } else {
                now.checked_sub(apart)?
            };
            Some(DisplayTiming {
                vsync,
                period: Duration::from_nanos(period),
            })
        }
    }

    impl Drop for DisplayClock {
        fn drop(&mut self) {
            // SAFETY: `link` came from the create call and is released once.
            unsafe {
                CVDisplayLinkStop(self.link);
                CVDisplayLinkRelease(self.link);
            }
        }
    }
}

#[cfg(windows)]
mod clock {
    //! The refresh grid from the desktop compositor's timing info
    //! (`DwmGetCompositionTimingInfo`): the last vertical blank and the
    //! refresh period, both in performance-counter ticks.

    use super::DisplayTiming;
    use crate::timebase::{Duration, Instant};
    use windows_sys::Win32::Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
    use windows_sys::Win32::System::Performance::{
        QueryPerformanceCounter, QueryPerformanceFrequency,
    };

    pub(in super::super) struct DisplayClock {
        display: u32,
        frequency: u64,
    }

    impl DisplayClock {
        pub fn new(display: u32) -> Option<Self> {
            let mut frequency = 0i64;
            // SAFETY: plain out-parameter call.
            if unsafe { QueryPerformanceFrequency(&mut frequency) } == 0 || frequency <= 0 {
                return None;
            }
            let clock = Self {
                display,
                frequency: frequency as u64,
            };
            clock.timing()?;
            Some(clock)
        }

        pub fn display(&self) -> u32 {
            self.display
        }

        pub fn timing(&self) -> Option<DisplayTiming> {
            // SAFETY: an all-zero DWM_TIMING_INFO is a valid value to fill in.
            let mut info: DWM_TIMING_INFO = unsafe { std::mem::zeroed() };
            info.cbSize = std::mem::size_of::<DWM_TIMING_INFO>() as u32;
            // The window's own monitor; the desktop composition's timing
            // (a null window) if the handle is refused.
            let hwnd = self.display as usize as *mut std::ffi::c_void;
            // SAFETY: `info` is live and sized as `cbSize` says; a stale
            // handle only makes the call fail.
            let mut result = unsafe { DwmGetCompositionTimingInfo(hwnd, &mut info) };
            if result != 0 {
                result = unsafe { DwmGetCompositionTimingInfo(std::ptr::null_mut(), &mut info) };
            }
            if result != 0 {
                return None;
            }
            if info.qpcVBlank == 0 || info.qpcRefreshPeriod == 0 {
                return None;
            }
            let mut ticks_now = 0i64;
            // SAFETY: plain out-parameter call.
            if unsafe { QueryPerformanceCounter(&mut ticks_now) } == 0 {
                return None;
            }
            let now = Instant::now();
            let to_duration = |ticks: u64| {
                Duration::from_nanos(
                    (u128::from(ticks) * 1_000_000_000 / u128::from(self.frequency)) as u64,
                )
            };
            let ticks_now = ticks_now as u64;
            let apart = to_duration(info.qpcVBlank.abs_diff(ticks_now));
            let vsync = if info.qpcVBlank >= ticks_now {
                now.checked_add(apart)?
            } else {
                now.checked_sub(apart)?
            };
            Some(DisplayTiming {
                vsync,
                period: to_duration(info.qpcRefreshPeriod),
            })
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod clock {
    //! No refresh grid on this host yet, so the lock never engages.

    use super::DisplayTiming;

    pub(in super::super) struct DisplayClock;

    impl DisplayClock {
        pub fn new(_display: u32) -> Option<Self> {
            None
        }

        pub fn display(&self) -> u32 {
            0
        }

        pub fn timing(&self) -> Option<DisplayTiming> {
            None
        }
    }
}

/// Samples of the refresh period kept for [`PeriodFilter`].
const PERIOD_SAMPLES: usize = 64;
/// Fewest samples before the filter trusts a consensus.
const PERIOD_MIN_SAMPLES: usize = 8;
/// Readings this close (about) count as the same period.
const PERIOD_BUCKET_NANOS: u64 = 20_000;
/// Gap between two samples taken for the filter.
const PERIOD_SAMPLE_GAP: Duration = Duration::from_millis(15);

/// Steadies the display's refresh period. Some displays report a period that
/// jumps around (variable refresh rate follows what is presented), and a lock
/// that believed every reading would drop out and re-engage several times a
/// second. The filter keeps the period most recent readings agree on, and
/// holds it while they do not agree on any.
#[derive(Default)]
pub(super) struct PeriodFilter {
    samples: VecDeque<u64>,
    last_sample: Option<Instant>,
    stable: Option<Duration>,
}

impl PeriodFilter {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// The period to use for a reading taken at `now`.
    pub fn apply(&mut self, now: Instant, reading: Duration) -> Duration {
        let due = self
            .last_sample
            .is_none_or(|at| now.saturating_duration_since(at) >= PERIOD_SAMPLE_GAP);
        if due {
            self.last_sample = Some(now);
            if self.samples.len() == PERIOD_SAMPLES {
                self.samples.pop_front();
            }
            self.samples.push_back(reading.as_nanos() as u64);
            if let Some(consensus) = self.consensus() {
                self.stable = Some(consensus);
            }
        }
        self.stable.unwrap_or(reading)
    }

    /// The mean of the largest group of agreeing samples, when that group is
    /// at least half of them.
    fn consensus(&self) -> Option<Duration> {
        if self.samples.len() < PERIOD_MIN_SAMPLES {
            return None;
        }
        let mut best: Option<(usize, u64)> = None;
        for &candidate in &self.samples {
            let near = |x: &&u64| x.abs_diff(candidate) <= PERIOD_BUCKET_NANOS;
            let count = self.samples.iter().filter(near).count();
            if best.is_none_or(|(most, _)| count > most) {
                best = Some((count, candidate));
            }
        }
        let (count, centre) = best?;
        if count * 2 < self.samples.len() {
            return None;
        }
        let group: Vec<u64> = self
            .samples
            .iter()
            .copied()
            .filter(|x| x.abs_diff(centre) <= PERIOD_BUCKET_NANOS)
            .collect();
        let mean = group.iter().sum::<u64>() / group.len() as u64;
        Some(Duration::from_nanos(mean))
    }
}

/// The window's frame lock: the setting, the display clock and the schedule.
#[derive(Default)]
pub(super) struct FrameLock {
    pub enabled: bool,
    clock: Option<clock::DisplayClock>,
    /// The display the window was last found on, and when.
    display: Option<(u32, Instant)>,
    /// Emulated frame number and time at the previous pass.
    seen: Option<(u64, f64)>,
    frame_seconds: Option<f64>,
    /// A frame length that differs from the average, and how many frames in
    /// a row have shown it: one odd reading must not move the cadence.
    odd_length: Option<(f64, u32)>,
    period: PeriodFilter,
    pub schedule: FrameScheduler,
    pub engaged: bool,
    /// Why the lock stands aside, for the overlay and the log.
    pub aside: Option<&'static str>,
    logged_aside: Option<&'static str>,
    /// What the last failed attempt measured, for the log.
    pub diag: String,
}

impl FrameLock {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    /// Track how long the machine's frames are, which a mode change alters.
    pub fn note_machine(&mut self, frames: u64, seconds: f64) {
        if let Some((last_frames, last_seconds)) = self.seen {
            if frames == last_frames {
                return;
            }
            if frames == last_frames + 1 {
                let length = seconds - last_seconds;
                if (0.005..0.05).contains(&length) {
                    // Averaged: interlace alternates long and short fields.
                    // A length far from the average only replaces it once it
                    // has held for a while (a mode change); a stray reading,
                    // as when a pass ends inside a frame, is ignored.
                    self.frame_seconds = Some(match self.frame_seconds {
                        Some(average) if (average - length).abs() < 0.001 => {
                            self.odd_length = None;
                            average + (length - average) / 16.0
                        }
                        Some(average) => {
                            let count = match self.odd_length {
                                Some((odd, count)) if (odd - length).abs() < 0.001 => count + 1,
                                _ => 1,
                            };
                            if count >= ODD_LENGTH_FRAMES {
                                self.odd_length = None;
                                length
                            } else {
                                self.odd_length = Some((length, count));
                                average
                            }
                        }
                        None => length,
                    });
                }
            }
        }
        self.seen = Some((frames, seconds));
    }

    /// The machine's frame length as last measured; 60 Hz until known.
    pub fn frame_length(&self) -> Duration {
        Duration::from_secs_f64(self.frame_seconds.unwrap_or(1.0 / 60.0))
    }

    /// Where the window's display refreshes, looked up at most twice a second.
    pub fn display_stale(&self, now: Instant) -> bool {
        self.display
            .is_none_or(|(_, at)| now.saturating_duration_since(at) > Duration::from_millis(500))
    }

    pub fn note_display(&mut self, display: u32, now: Instant) {
        self.display = Some((display, now));
        if self
            .clock
            .as_ref()
            .is_none_or(|clock| clock.display() != display)
        {
            self.clock = clock::DisplayClock::new(display);
            self.period.reset();
        }
    }

    /// The display's timing with its period steadied.
    fn steady_timing(&mut self) -> Option<DisplayTiming> {
        let mut timing = self.clock.as_ref()?.timing()?;
        timing.period = self.period.apply(Instant::now(), timing.period);
        Some(timing)
    }

    /// Log a change of reason once. `locked` clears it.
    pub fn note_reason(&mut self, locked: bool) {
        if locked {
            self.aside = None;
        }
        if self.aside != self.logged_aside {
            if let Some(reason) = self.aside {
                log::info!("frame lock: standing aside ({reason})");
            }
            self.logged_aside = self.aside;
        }
    }

    /// The first thing missing when the display gave no usable timing.
    pub fn why_no_timing(&mut self) -> &'static str {
        if self.clock.is_none() {
            return "no display clock";
        }
        let Some(timing) = self.steady_timing() else {
            return "no display timing";
        };
        self.diag = format!(
            "period {:.3} ms frame {}",
            timing.period.as_secs_f64() * 1000.0,
            self.frame_seconds
                .map_or("?".to_string(), |s| format!("{:.3} ms", s * 1000.0)),
        );
        match self.frame_seconds {
            None => "frame length unknown",
            Some(seconds) if cadence(timing.period, seconds).is_none() => "refresh does not fit",
            Some(_) => "no timing",
        }
    }

    pub fn timing(&mut self) -> Option<(DisplayTiming, Cadence)> {
        let timing = self.steady_timing()?;
        Some((timing, cadence(timing.period, self.frame_seconds?)?))
    }

    pub fn disengage(&mut self) {
        if self.engaged {
            log::info!("frame lock: released");
        }
        self.engaged = false;
        self.schedule.reset();
    }

    /// Stop the display clock too, while the setting is off.
    pub fn switch_off(&mut self) {
        self.disengage();
        self.clock = None;
        self.display = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HZ120: Duration = Duration::from_nanos(8_333_333);
    const NTSC_FRAME: f64 = 1.0 / 59.826;

    #[test]
    fn ntsc_locks_to_two_refreshes_at_120_and_pal_does_not() {
        let ntsc = cadence(HZ120, NTSC_FRAME).unwrap();
        assert_eq!(ntsc.refreshes, 2);
        assert!((ntsc.speed - 1.0029).abs() < 0.0002, "{}", ntsc.speed);
        assert!(cadence(HZ120, 1.0 / 49.92).is_none());
        let pal = cadence(Duration::from_millis(10), 1.0 / 49.92).unwrap();
        assert_eq!(pal.refreshes, 2);
        // 60 Hz is allowed (one refresh per frame) for beam racing; the plain
        // frame lock's deadline has not been measured there.
        let hz60 = cadence(Duration::from_nanos(16_666_667), NTSC_FRAME).unwrap();
        assert_eq!(hz60.refreshes, 1);
        assert!((hz60.speed - 1.0).abs() < 0.005);
    }

    #[test]
    fn frames_are_planned_two_refreshes_apart_and_start_late() {
        let origin = Instant::now();
        let timing = DisplayTiming {
            vsync: origin,
            period: HZ120,
        };
        let cadence = cadence(HZ120, NTSC_FRAME).unwrap();
        let mut schedule = FrameScheduler::default();
        let mut now = origin + Duration::from_millis(100);
        let mut aims = Vec::new();
        for _ in 0..10 {
            let plan = schedule.plan(now, timing, cadence);
            assert!(plan.start >= now);
            assert!(plan.aim - plan.start >= HZ120 + HAND_OVER_SLACK + MIN_BUDGET);
            schedule.begin(plan.start);
            now = plan.start + Duration::from_millis(3);
            schedule.presented(now);
            aims.push(plan.aim);
        }
        for pair in aims.windows(2) {
            let apart = (pair[1] - pair[0]).as_secs_f64();
            assert!((apart - 2.0 * HZ120.as_secs_f64()).abs() < 1e-5, "{apart}");
        }
        // 3 ms of work plus the margin, so input is sampled that much before
        // the hand-over.
        assert_eq!(schedule.budget(HZ120 * 2), Duration::from_millis(4));
        assert_eq!(schedule.late, 0);
    }

    #[test]
    fn a_hand_over_past_the_deadline_is_counted() {
        let origin = Instant::now();
        let timing = DisplayTiming {
            vsync: origin,
            period: HZ120,
        };
        let cadence = cadence(HZ120, NTSC_FRAME).unwrap();
        let mut schedule = FrameScheduler::default();
        let plan = schedule.plan(origin, timing, cadence);
        schedule.begin(plan.start);
        schedule.presented(plan.aim - Duration::from_millis(9));
        assert_eq!(schedule.late, 1);
        assert!(schedule.overlay_line().unwrap().ends_with("late 1"));
    }

    #[test]
    fn a_stall_skips_refreshes_instead_of_chasing_them() {
        let origin = Instant::now();
        let timing = DisplayTiming {
            vsync: origin,
            period: HZ120,
        };
        let cadence = cadence(HZ120, NTSC_FRAME).unwrap();
        let mut schedule = FrameScheduler::default();
        let first = schedule.plan(origin, timing, cadence);
        schedule.begin(first.start);
        let later = origin + Duration::from_millis(500);
        let next = schedule.plan(later, timing, cadence);
        assert!(next.start >= later);
        assert!(next.start - later < HZ120);
    }

    #[test]
    fn frame_length_is_averaged_from_successive_frames() {
        let mut lock = FrameLock::new(true);
        let mut seconds = 0.0;
        for frame in 0..40 {
            lock.note_machine(frame, seconds);
            seconds += NTSC_FRAME;
        }
        assert!((lock.frame_seconds.unwrap() - NTSC_FRAME).abs() < 1e-9);
    }
    #[test]
    fn a_stray_frame_length_does_not_move_the_cadence() {
        let mut lock = FrameLock::new(true);
        let mut seconds = 0.0;
        let mut frame = 0;
        for _ in 0..40 {
            lock.note_machine(frame, seconds);
            frame += 1;
            seconds += NTSC_FRAME;
        }
        // One short pass, then normal frames again.
        lock.note_machine(frame, seconds + 0.009);
        frame += 1;
        seconds += NTSC_FRAME;
        lock.note_machine(frame, seconds);
        assert!((lock.frame_seconds.unwrap() - NTSC_FRAME).abs() < 1e-4);
        // A real change (PAL frames) is believed once it holds.
        let pal = 0.019_97;
        for _ in 0..12 {
            frame += 1;
            seconds += pal;
            lock.note_machine(frame, seconds);
        }
        assert!((lock.frame_seconds.unwrap() - pal).abs() < 1e-4);
    }
    #[test]
    fn a_jumping_refresh_reading_is_steadied() {
        let mut filter = PeriodFilter::default();
        let origin = Instant::now();
        let good = Duration::from_nanos(8_341_700);
        let mut last = good;
        for i in 0..200u64 {
            let now = origin + Duration::from_millis(16 * i);
            // Four readings in ten are far off, as under variable refresh.
            let reading = if i % 10 < 4 {
                Duration::from_nanos(9_000_000 + (i % 7) * 400_000)
            } else {
                good
            };
            last = filter.apply(now, reading);
        }
        assert!(
            last.as_nanos().abs_diff(good.as_nanos()) < 30_000,
            "{last:?}"
        );
    }

    #[test]
    fn the_filter_holds_the_period_while_readings_disagree() {
        let mut filter = PeriodFilter::default();
        let origin = Instant::now();
        let good = Duration::from_nanos(8_333_333);
        for i in 0..80u64 {
            filter.apply(origin + Duration::from_millis(16 * i), good);
        }
        // Then nothing but scattered readings: the period stays put.
        let mut last = good;
        for i in 80..200u64 {
            let scatter = Duration::from_nanos(8_000_000 + (i * 7919 % 40) * 100_000);
            last = filter.apply(origin + Duration::from_millis(16 * i), scatter);
        }
        assert!(
            last.as_nanos().abs_diff(good.as_nanos()) < 100_000,
            "{last:?}"
        );
    }
}
