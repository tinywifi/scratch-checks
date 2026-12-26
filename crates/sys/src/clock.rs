use std::time::Duration;

/// How far local time was ahead of UTC at that moment, given in Unix milliseconds. 0 when the
/// system does not say.
#[cfg(unix)]
pub fn utc_offset_minutes(at: i64) -> i32 {
    let seconds = at.div_euclid(1000) as libc::time_t;
    // SAFETY: all fields may be zero, and both pointers outlive the call.
    unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&seconds, &mut local).is_null() {
            return 0;
        }
        (local.tm_gmtoff / 60) as i32
    }
}

#[cfg(windows)]
pub fn utc_offset_minutes(at: i64) -> i32 {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{
        FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    };

    // File times count 100 ns from 1601.
    const UNIX_EPOCH: i64 = 11_644_473_600_000;
    const PER_MS: i64 = 10_000;
    const PER_MINUTE: i64 = 60_000 * PER_MS;

    let Some(ticks) = at
        .checked_add(UNIX_EPOCH)
        .and_then(|ms| ms.checked_mul(PER_MS))
    else {
        return 0;
    };
    // The local time has no fractions of a millisecond, so the difference is exact.
    let whole = |t: FILETIME| (i64::from(t.dwHighDateTime) << 32) | i64::from(t.dwLowDateTime);
    let file_time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut utc, mut local, mut result) = (
        SYSTEMTIME::default(),
        SYSTEMTIME::default(),
        FILETIME::default(),
    );
    // SAFETY: every pointer is to a value on this stack.
    let converted = unsafe {
        FileTimeToSystemTime(&file_time, &mut utc)
            .and_then(|()| SystemTimeToTzSpecificLocalTime(None, &utc, &mut local))
            .and_then(|()| SystemTimeToFileTime(&local, &mut result))
    };
    match converted {
        Ok(()) => ((whole(result) - ticks) / PER_MINUTE) as i32,
        Err(_) => 0,
    }
}

/// How long after a click a second one still makes it a double-click, as the person has set
/// it. Development builds have no system to ask, and take what Windows starts with.
pub fn double_click_time() -> Duration {
    #[cfg(windows)]
    {
        // SAFETY: plain query.
        let ms = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() };
        Duration::from_millis(ms.into())
    }
    #[cfg(target_os = "macos")]
    {
        let seconds = objc2_app_kit::NSEvent::doubleClickInterval();
        Duration::try_from_secs_f64(seconds).unwrap_or_default()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    Duration::from_millis(500)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_for_a_double_click_is_one_that_a_person_can_use() {
        // Far outside of this it would be in another unit.
        let time = double_click_time();
        let likely = Duration::from_millis(100)..=Duration::from_secs(5);
        assert!(likely.contains(&time), "{time:?}");
    }

    #[test]
    fn offset_is_a_real_time_zone() {
        for at in [0, 1_750_000_000_000, 1_766_620_800_123, i64::MAX] {
            let minutes = utc_offset_minutes(at);
            assert!((-12 * 60..=14 * 60).contains(&minutes), "{minutes}");
            assert_eq!(minutes % 15, 0);
        }
    }
}
