//! Console-user detection via SystemConfiguration.
//!
//! The design deliberately POLLS `SCDynamicStoreCopyConsoleUser` from a
//! plain thread (every ~1.5 s) instead of registering a dynamic-store
//! notification: notifications need a live run loop / dispatch source
//! wired to `SCDynamicStoreSetDispatchQueue`, which is more moving parts
//! for a 1-2 s-resolution question ("who owns the screen right now?").
//! Fast user switching is observed within one poll interval — the cost of
//! a wrong guess during a switch is at most a couple of dropped reports.

use std::thread;
use std::time::Duration;

use super::xpc_ffi;
use crate::backend::macos::ffi as iokit_ffi;

/// Polling period (within the 1–2 s budget of the ratified design).
pub const POLL_INTERVAL: Duration = Duration::from_millis(1_500);

/// Sentinel stored when nobody is logged in at the console.
pub const NO_CONSOLE: u32 = u32::MAX;

/// Pure decision kernel of a console query: the API signals "login window /
/// nobody" with `uid == UINT32_MAX` (and a NULL name on error), so a name we
/// cannot read or the sentinel uid both mean "no console user".
pub fn parse_console_uid(name_returned: bool, uid: u32) -> Option<u32> {
    if !name_returned || uid == NO_CONSOLE {
        None
    } else {
        Some(uid)
    }
}

/// One-shot console-user lookup: uid of the current console user, or None
/// (login window, fast-user-switching in flight, or query failure).
pub fn query_console_user() -> Option<u32> {
    let store = unsafe {
        xpc_ffi::SCDynamicStoreCreate(
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    };
    if store.is_null() {
        return None;
    }
    let mut uid: u32 = NO_CONSOLE;
    let mut gid: u32 = 0;
    let name = unsafe { xpc_ffi::SCDynamicStoreCopyConsoleUser(store, &mut uid, &mut gid) };
    let result = parse_console_uid(!name.is_null(), uid);
    if !name.is_null() {
        unsafe { iokit_ffi::CFRelease(name) };
    }
    unsafe { iokit_ffi::CFRelease(store) };
    result
}

/// Spawn the console poller: publishes the live uid (or [`NO_CONSOLE`]) into
/// `out` every [`POLL_INTERVAL`]. The thread runs until the process exits
/// (the daemon never joins it; a process-lifetime poller has no stop path).
pub fn spawn_console_poller<F>(mut update: F) -> thread::JoinHandle<()>
where
    F: FnMut(u32) + Send + 'static,
{
    thread::spawn(move || {
        loop {
            let uid = query_console_user().unwrap_or(NO_CONSOLE);
            update(uid);
            thread::sleep(POLL_INTERVAL);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_window_sentinel_is_no_console() {
        assert_eq!(parse_console_uid(true, NO_CONSOLE), None);
    }

    #[test]
    fn missing_name_is_no_console() {
        assert_eq!(parse_console_uid(false, 501), None);
    }

    #[test]
    fn real_uid_passes_through() {
        assert_eq!(parse_console_uid(true, 501), Some(501));
        assert_eq!(parse_console_uid(true, 0), Some(0));
    }
}
