//! Monitor brightness on Windows via the DXVA2 / DDC-CI physical-monitor
//! configuration API (`dxva2.dll`).
//!
//! Coverage: external monitors that implement VESA MCCS brightness control.
//! TODO "WMI cascade: follow-up" — built-in laptop panels do not expose
//! DDC/CI and need the WMI path (`WmiMonitorBrightnessMethods.WmiSetBrightness`),
//! which requires a full COM `IWbemServices` client; deliberately deferred.
//!
//! SystemEvent 53 `data` semantics: +1 → one step brighter, -1 → one step
//! dimmer. A step is ~10% of the monitor's reported brightness range (which
//! is normally 0–100).

use crate::error::Error;

use super::ffi;

/// Maximum number of physical monitors accepted from the display driver.
///
/// A primary `HMONITOR` normally exposes one physical monitor; a small fixed
/// bound keeps a corrupted or malicious driver count from causing an
/// unreasonable allocation while leaving ample room for tiled displays.
pub(crate) const MAX_PHYSICAL_MONITORS: usize = 32;

fn physical_monitor_count(count: u64) -> Result<usize, &'static str> {
    let count = usize::try_from(count).map_err(|_| "physical monitor count does not fit usize")?;
    if count == 0 {
        return Err("no physical monitors behind the primary HMONITOR");
    }
    if count > MAX_PHYSICAL_MONITORS {
        return Err("physical monitor count exceeds the supported maximum");
    }
    if count
        .checked_mul(std::mem::size_of::<ffi::PHYSICAL_MONITOR>())
        .is_none()
    {
        return Err("physical monitor allocation size overflow");
    }
    Ok(count)
}

/// Compute the next brightness after one step in `up`'s direction.
/// Returns `None` when the value already sits at the min/max bound.
pub(crate) fn next_brightness(min: u32, cur: u32, max: u32, up: bool) -> Option<u32> {
    // ~10 units on a 0–100 range; always at least 1.
    let step = (max.saturating_sub(min) / 10).max(1) as i64;
    let (min, cur, max) = (min as i64, cur as i64, max as i64);
    let target = if up {
        (cur + step).min(max)
    } else {
        (cur - step).max(min)
    };
    (target != cur).then_some(target as u32)
}

/// Adjust the primary monitor's brightness by one step (data sign).
pub fn adjust(data: i32) -> Result<(), Error> {
    let up = match data {
        d if d > 0 => true,
        d if d < 0 => false,
        _ => {
            return Err(Error::Inject(
                "brightness: subtype-53 data must be +1 (up) or -1 (down)".into(),
            ));
        }
    };

    // The seize window is message-only and zero-sized, so MonitorFromWindow
    // would be unreliable — anchor on the primary desktop instead.
    let hmon =
        unsafe { ffi::MonitorFromPoint(ffi::POINT { x: 0, y: 0 }, ffi::MONITOR_DEFAULTTOPRIMARY) };
    if hmon.is_null() {
        return Err(Error::Inject(format!(
            "brightness: MonitorFromPoint failed (GetLastError={})",
            unsafe { ffi::GetLastError() }
        )));
    }

    let mut count: ffi::DWORD = 0;
    if unsafe { ffi::GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &mut count) } == 0 {
        return Err(Error::Inject(format!(
            "brightness: GetNumberOfPhysicalMonitorsFromHMONITOR failed (GetLastError={}) \
             — display driver does not support DDC/CI",
            unsafe { ffi::GetLastError() }
        )));
    }
    let driver_count = count;
    let count = physical_monitor_count(driver_count as u64).map_err(|reason| {
        Error::Inject(format!(
            "brightness: {reason} (headless/virtual display or unsupported driver response)"
        ))
    })?;
    let mut monitors: Vec<ffi::PHYSICAL_MONITOR> = Vec::new();
    monitors.try_reserve_exact(count).map_err(|_| {
        Error::Inject("brightness: unable to allocate physical-monitor list".into())
    })?;
    monitors.resize(
        count,
        ffi::PHYSICAL_MONITOR {
            hPhysicalMonitor: std::ptr::null_mut(),
            szPhysicalMonitorDescription: [0u16; ffi::PHYSICAL_MONITOR_DESCRIPTION_SIZE],
        },
    );
    if unsafe { ffi::GetPhysicalMonitorsFromHMONITOR(hmon, driver_count, monitors.as_mut_ptr()) }
        == 0
    {
        return Err(Error::Inject(format!(
            "brightness: GetPhysicalMonitorsFromHMONITOR failed (GetLastError={})",
            unsafe { ffi::GetLastError() }
        )));
    }

    let result = adjust_first_supported(&monitors, up);

    unsafe { ffi::DestroyPhysicalMonitors(driver_count, monitors.as_mut_ptr()) };
    result
}

#[cfg(test)]
mod tests {
    use super::{MAX_PHYSICAL_MONITORS, physical_monitor_count};

    #[test]
    fn physical_monitor_count_rejects_zero() {
        assert_eq!(
            physical_monitor_count(0),
            Err("no physical monitors behind the primary HMONITOR")
        );
    }

    #[test]
    fn physical_monitor_count_accepts_maximum() {
        assert_eq!(
            physical_monitor_count(MAX_PHYSICAL_MONITORS as u64),
            Ok(MAX_PHYSICAL_MONITORS)
        );
    }

    #[test]
    fn physical_monitor_count_rejects_over_maximum() {
        assert_eq!(
            physical_monitor_count(MAX_PHYSICAL_MONITORS as u64 + 1),
            Err("physical monitor count exceeds the supported maximum")
        );
    }

    #[test]
    #[cfg(target_pointer_width = "32")]
    fn physical_monitor_count_rejects_conversion_overflow() {
        assert_eq!(
            physical_monitor_count(u64::MAX),
            Err("physical monitor count does not fit usize")
        );
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn physical_monitor_count_rejects_large_converted_value() {
        assert_eq!(
            physical_monitor_count(u64::MAX),
            Err("physical monitor count exceeds the supported maximum")
        );
    }
}

/// Apply the step to the first physical monitor reporting MC_CAPS_BRIGHTNESS.
fn adjust_first_supported(monitors: &[ffi::PHYSICAL_MONITOR], up: bool) -> Result<(), Error> {
    let mut unsupported = 0usize;
    for pm in monitors {
        let mut caps: ffi::DWORD = 0;
        let mut color_temps: ffi::DWORD = 0;
        if unsafe { ffi::GetMonitorCapabilities(pm.hPhysicalMonitor, &mut caps, &mut color_temps) }
            == 0
        {
            unsupported += 1;
            continue;
        }
        if caps & ffi::MC_CAPS_BRIGHTNESS == 0 {
            unsupported += 1;
            continue;
        }
        let (mut min, mut cur, mut max): (ffi::DWORD, ffi::DWORD, ffi::DWORD) = (0, 0, 0);
        if unsafe { ffi::GetMonitorBrightness(pm.hPhysicalMonitor, &mut min, &mut cur, &mut max) }
            == 0
        {
            return Err(Error::Inject(format!(
                "brightness: GetMonitorBrightness failed (GetLastError={})",
                unsafe { ffi::GetLastError() }
            )));
        }
        let Some(target) = next_brightness(min, cur, max, up) else {
            return Err(Error::Inject(format!(
                "brightness: already at {} limit ({}/{})",
                if up { "maximum" } else { "minimum" },
                cur,
                max
            )));
        };
        if unsafe { ffi::SetMonitorBrightness(pm.hPhysicalMonitor, target) } == 0 {
            return Err(Error::Inject(format!(
                "brightness: SetMonitorBrightness({target}) failed (GetLastError={})",
                unsafe { ffi::GetLastError() }
            )));
        }
        return Ok(());
    }
    Err(Error::Inject(format!(
        "brightness: none of {unsupported} monitor(s) support DDC/CI brightness \
         (MC_CAPS_BRIGHTNESS) — internal laptop panels need the WMI cascade, unimplemented"
    )))
}
