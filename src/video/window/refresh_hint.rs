// SPDX-License-Identifier: GPL-3.0-or-later

//! Which display refresh suits the machine's frame rate. PAL (50 Hz) is at
//! its best on a 100 Hz display, NTSC (59.94 Hz) on 120 or 240 Hz: every
//! emulated frame then stays up a whole number of refreshes, so the frame
//! lock can hand each picture over as late as possible. A display at the
//! machine's own rate works, but only at normal speed and without the
//! low-latency timing. The window says so once, a few seconds into a run,
//! and on Windows offers to switch the display's refresh itself
//! (Alt+H); elsewhere it points to the system's display settings.

/// How the display's refresh sits on the machine's frame rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Verdict {
    /// A whole multiple of the frame rate, at least twice it.
    Optimal,
    /// The frame rate itself: smooth, but no room for low-latency timing.
    Native,
    /// Neither: uneven motion (PAL on 60 or 120 Hz, say).
    Mismatch,
}

/// The advice for a display at `display_hz`, with the refresh to switch to
/// when one of `rates` (what the display offers at its current resolution)
/// would do better.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Advice {
    pub verdict: Verdict,
    pub display_hz: u32,
    pub better: Option<u32>,
}

/// Machine frame rate the hint compares against.
fn base_hz(pal: bool) -> f64 {
    if pal {
        50.0
    } else {
        59.94
    }
}

/// The whole multiple of the frame rate `hz` stands for, if it is one.
fn multiple_of(hz: f64, base: f64) -> Option<u32> {
    let k = (hz / base).round();
    (k >= 1.0 && (hz - k * base).abs() <= 0.015 * k * base).then_some(k as u32)
}

pub(super) fn advise(pal: bool, display_hz: f64, rates: &[u32]) -> Advice {
    let base = base_hz(pal);
    let verdict = match multiple_of(display_hz, base) {
        Some(1) => Verdict::Native,
        Some(_) => Verdict::Optimal,
        None => Verdict::Mismatch,
    };
    // The lowest refresh that is twice the frame rate or more, up to 4x.
    let better = (verdict != Verdict::Optimal)
        .then(|| {
            rates
                .iter()
                .copied()
                .filter_map(|hz| multiple_of(f64::from(hz), base).map(|k| (k, hz)))
                .filter(|&(k, _)| (2..=4).contains(&k))
                .min()
                .map(|(_, hz)| hz)
        })
        .flatten();
    Advice {
        verdict,
        display_hz: display_hz.round() as u32,
        better,
    }
}

impl Advice {
    /// The overlay message: (full text, short form).
    pub fn message(&self, pal: bool, can_switch: bool) -> (String, String) {
        let (standard, ideal) = if pal {
            ("PAL", "100 Hz")
        } else {
            ("NTSC", "120 or 240 Hz")
        };
        let hz = self.display_hz;
        match self.verdict {
            Verdict::Optimal => (
                format!("Display at {hz} Hz: right for {standard}, full low-latency timing. Alt+N: black frames"),
                format!("{hz} Hz: ideal for {standard}"),
            ),
            verdict => {
                let what = if verdict == Verdict::Native {
                    format!("Display at {hz} Hz runs {standard} at normal speed only, not tuned for low latency")
                } else {
                    format!("Display at {hz} Hz does not fit {standard}: uneven motion")
                };
                let how = match (self.better, can_switch) {
                    (Some(to), true) => format!("Alt+H switches the display to {to} Hz"),
                    (Some(to), false) => {
                        format!("Set the display to {to} Hz in the system settings")
                    }
                    (None, _) => {
                        format!("{ideal} is ideal; set it in the system settings if offered")
                    }
                };
                (
                    format!("{what}. {how}"),
                    format!("{hz} Hz is not ideal for {standard}"),
                )
            }
        }
    }
}

#[cfg(windows)]
pub(super) mod host {
    //! The display's mode through the Win32 display-settings calls.
    use windows_sys::Win32::Graphics::Gdi::{
        ChangeDisplaySettingsExW, EnumDisplaySettingsW, GetMonitorInfoW, MonitorFromWindow,
        CDS_FULLSCREEN, DEVMODEW, DISP_CHANGE_SUCCESSFUL, ENUM_CURRENT_SETTINGS, MONITORINFOEXW,
        MONITOR_DEFAULTTONEAREST,
    };

    const DM_DISPLAYFREQUENCY: u32 = 0x0040_0000;

    /// A monitor's name in the display-settings calls and its mode now.
    pub struct Display {
        device: [u16; 32],
        width: u32,
        height: u32,
        bits: u32,
    }

    fn devmode() -> DEVMODEW {
        // SAFETY: DEVMODEW is plain data; all zero is a valid blank one.
        let mut mode: DEVMODEW = unsafe { std::mem::zeroed() };
        mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        mode
    }

    /// The monitor the window (`hwnd`) is mostly on.
    pub fn display_of(hwnd: isize) -> Option<Display> {
        // SAFETY: plain Win32 queries on a window handle and structs we own.
        unsafe {
            let monitor = MonitorFromWindow(hwnd as _, MONITOR_DEFAULTTONEAREST);
            let mut info: MONITORINFOEXW = std::mem::zeroed();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(monitor, &mut info as *mut _ as *mut _) == 0 {
                return None;
            }
            let mut mode = devmode();
            if EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) == 0 {
                return None;
            }
            Some(Display {
                device: info.szDevice,
                width: mode.dmPelsWidth,
                height: mode.dmPelsHeight,
                bits: mode.dmBitsPerPel,
            })
        }
    }

    /// The refresh rates the display offers at its current resolution.
    pub fn rates(display: &Display) -> Vec<u32> {
        let mut rates = Vec::new();
        let mut index = 0;
        loop {
            let mut mode = devmode();
            // SAFETY: as above; the device name is NUL-terminated.
            if unsafe { EnumDisplaySettingsW(display.device.as_ptr(), index, &mut mode) } == 0 {
                break;
            }
            if mode.dmPelsWidth == display.width
                && mode.dmPelsHeight == display.height
                && mode.dmBitsPerPel == display.bits
                && mode.dmDisplayFrequency > 1
                && !rates.contains(&mode.dmDisplayFrequency)
            {
                rates.push(mode.dmDisplayFrequency);
            }
            index += 1;
        }
        rates.sort_unstable();
        rates
    }

    /// Change only the refresh rate. `CDS_FULLSCREEN` makes it temporary:
    /// the desktop's own mode returns when Copperline exits.
    pub fn set_rate(display: &Display, hz: u32) -> bool {
        let mut mode = devmode();
        mode.dmFields = DM_DISPLAYFREQUENCY;
        mode.dmDisplayFrequency = hz;
        // SAFETY: as above.
        unsafe {
            ChangeDisplaySettingsExW(
                display.device.as_ptr(),
                &mode,
                std::ptr::null_mut(),
                CDS_FULLSCREEN,
                std::ptr::null(),
            ) == DISP_CHANGE_SUCCESSFUL
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pal_wants_100_hz() {
        assert_eq!(advise(true, 100.0, &[60, 100]).verdict, Verdict::Optimal);
        let native = advise(true, 50.0, &[50, 100, 120]);
        assert_eq!(
            (native.verdict, native.better),
            (Verdict::Native, Some(100))
        );
        let off = advise(true, 120.0, &[60, 120, 240]);
        assert_eq!((off.verdict, off.better), (Verdict::Mismatch, None));
    }

    #[test]
    fn ntsc_wants_120_or_240_hz() {
        assert_eq!(advise(false, 119.88, &[]).verdict, Verdict::Optimal);
        assert_eq!(advise(false, 240.0, &[]).verdict, Verdict::Optimal);
        let native = advise(false, 60.0, &[60, 100, 120, 240]);
        assert_eq!(
            (native.verdict, native.better),
            (Verdict::Native, Some(120))
        );
        assert_eq!(advise(false, 144.0, &[144, 240]).better, Some(240));
    }
}
