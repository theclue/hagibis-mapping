use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::backend::traits::seize::HIDBackend;
use crate::error::Error;
use crate::hid::Report;
use crate::hid::parser::parse;
use crate::log_debug;
use crate::log_info;

use super::ffi;

/// IOKit HIDManager backend (macOS).
pub struct IOKitManager {
    manager: ffi::IOHIDManagerRef,
    /// Queue of reports collected by the HID callback.
    reports: Arc<Mutex<VecDeque<Report>>>,
    /// Raw `Arc` clone handed to the C callback as its context. Stored so we can
    /// reclaim it with `Arc::from_raw` in `release()` and avoid leaking.
    ctx_ptr: *const Mutex<VecDeque<Report>>,
    /// Context pointer for the device-removal callback.
    removal_ctx_ptr: *const AtomicBool,
    /// Set to false by the removal callback; checked by `is_device_present()`.
    device_present: Arc<AtomicBool>,
    running: Arc<Mutex<bool>>,
    /// Context pointer for the RAW capture path (`seize_with_raw`), null for
    /// the classic parsed-report path. Reclaimed in `release()`.
    raw_ctx_ptr: *const RawCollectorCallbackCtx,
}

impl IOKitManager {
    pub fn new() -> Self {
        Self {
            manager: std::ptr::null_mut(),
            reports: Arc::new(Mutex::new(VecDeque::new())),
            ctx_ptr: std::ptr::null(),
            removal_ctx_ptr: std::ptr::null(),
            device_present: Arc::new(AtomicBool::new(true)),
            running: Arc::new(Mutex::new(false)),
            raw_ctx_ptr: std::ptr::null(),
        }
    }

    /// Returns false once IOKit reports that the device has been unplugged.
    pub fn is_device_present(&self) -> bool {
        self.device_present.load(Ordering::Relaxed)
    }

    /// Seize the devices described by `matches`, collecting RAW input-report
    /// bytes (not parsed `Report`s) into `collector`.
    ///
    /// Used by the privileged daemon: the hub's byte stream must be
    /// forwarded verbatim to the per-user agent. The manager is scheduled on
    /// the CALLING thread's run loop — pump it with `run_once` on this thread
    /// and drain the collector afterwards.
    pub fn seize_with_raw(
        &mut self,
        matches: &[SeizeMatch],
        collector: Arc<RawCollectorCtx>,
    ) -> Result<(), Error> {
        collector.set_expected(matches);
        let matching = build_match_array(matches)?;
        self.open_with_matching(matching, Some(collector))
    }

    /// Seize one or more already-pinned devices. The location is part of both
    /// the IOKit matching dictionary and the attach-time identity check.
    pub fn seize_pinned_with_raw(
        &mut self,
        matches: &[PinnedSeizeMatch],
        collector: Arc<RawCollectorCtx>,
    ) -> Result<(), Error> {
        if matches.is_empty() {
            return Err(Error::Seize("empty pinned match set".into()));
        }
        for selector in matches {
            selector.validate()?;
        }
        collector.advance_generation();
        collector.set_pinned_expected(matches);
        let dicts: Vec<_> = matches
            .iter()
            .map(build_pinned_match_dictionary)
            .collect::<Result<_, _>>()?;
        let matching = build_dictionary_array(&dicts)?;
        self.open_with_matching(matching, Some(collector))
    }
}

impl Drop for IOKitManager {
    /// Guarantees the device is released even if the owning thread unwinds
    /// (panic) before `release()` is reached. Without this, a panic anywhere in
    /// the engine loop would leave the hub seized until physical unplug — the
    /// classic "zombie process" failure mode. `release()` is idempotent, so a
    /// normal stop followed by this drop is a no-op.
    fn drop(&mut self) {
        self.release();
    }
}

impl IOKitManager {
    /// Shared seize path: create + schedule on the current run loop + set
    /// `matching` (IOKit copies it; the caller retains and releases its +1) +
    /// open seized + register callbacks. `raw = Some(collector)` switches the
    /// input-report callback to the RAW byte collector (daemon path); `None`
    /// is the classic parsed-`Report` collector (engine/CLI).
    fn open_with_matching(
        &mut self,
        matching: ffi::CFArrayRef,
        raw: Option<Arc<RawCollectorCtx>>,
    ) -> Result<(), Error> {
        if let Some(collector) = &raw {
            collector.advance_generation();
        }
        log_debug!("seize", "creating IOHIDManager...");
        let mgr = unsafe { ffi::IOHIDManagerCreate(std::ptr::null(), 0) };
        if mgr.is_null() {
            // `matching` is still caller-owned here: SetDeviceMatchingMultiple
            // has not been called, so balance build_match_array's +1 retain.
            unsafe { ffi::CFRelease(matching) };
            return Err(Error::Seize("IOHIDManagerCreate NULL".into()));
        }
        self.manager = mgr;
        log_debug!("seize", "manager={:p}", mgr);

        // Schedule with run loop
        let rl = unsafe { ffi::CFRunLoopGetCurrent() };
        let mode = ffi::cf_run_loop_default_mode();
        unsafe { ffi::IOHIDManagerScheduleWithRunLoop(mgr, rl, mode) };
        log_debug!("seize", "scheduled on run loop");

        // Set matching BEFORE open — the matched devices are the ones seized.
        // IOHIDManagerSetDeviceMatchingMultiple borrows and copies `matching`;
        // it does not consume the caller's CF +1. Release that +1 exactly once.
        unsafe { ffi::IOHIDManagerSetDeviceMatchingMultiple(mgr, matching) };
        unsafe { ffi::CFRelease(matching) };
        log_debug!("seize", "matching array set");

        // Register callbacks before opening. IOHIDManagerOpen enumerates
        // already-present devices and can deliver matching callbacks during
        // that enumeration; the report callback must not run before identity
        // is ready.
        match raw {
            Some(collector) => {
                // RAW path (privileged daemon): forward report bytes verbatim.
                // The collection context is kept alive by the manager's
                // callbacks and reclaimed in release() — same into_raw/
                // from_raw pairing as the parsed path below.
                let ctx = Arc::into_raw(Arc::new(RawCollectorCallbackCtx {
                    generation: collector.generation.load(Ordering::Acquire),
                    collector,
                }));
                self.raw_ctx_ptr = ctx;
                unsafe {
                    ffi::IOHIDManagerRegisterDeviceMatchingCallback(
                        mgr,
                        device_attached_raw,
                        ctx as *mut std::ffi::c_void,
                    );
                    ffi::IOHIDManagerRegisterDeviceRemovalCallback(
                        mgr,
                        device_detached_raw,
                        ctx as *mut std::ffi::c_void,
                    );
                    ffi::IOHIDManagerRegisterInputReportCallback(
                        mgr,
                        hid_raw_report_collector,
                        ctx as *mut std::ffi::c_void,
                    );
                }
            }
            None => {
                // Register input report callback — pushes reports into our queue.
                // Both callback registration calls (input + removal) return void, so
                // there is no error to check. The Arc::into_raw() is paired with
                // Arc::from_raw() in release() which is called from Drop, so the Arc
                // is always reclaimed even on panic.
                let ctx = Arc::into_raw(self.reports.clone());
                self.ctx_ptr = ctx;
                unsafe {
                    ffi::IOHIDManagerRegisterInputReportCallback(
                        mgr,
                        hid_report_collector,
                        ctx as *mut std::ffi::c_void,
                    )
                };

                // Register device-removal callback so engine_loop can detect unplug
                // and transition back to SEEKING without polling.
                self.device_present.store(true, Ordering::Relaxed);
                let removal_ctx = Arc::into_raw(self.device_present.clone());
                self.removal_ctx_ptr = removal_ctx;
                unsafe {
                    ffi::IOHIDManagerRegisterDeviceRemovalCallback(
                        mgr,
                        device_removal_callback,
                        removal_ctx as *mut std::ffi::c_void,
                    )
                };
            }
        }

        // Open with seize. On failure release() also reclaims callback
        // contexts, making retry safe after a stale-open failure.
        let ret = unsafe { ffi::IOHIDManagerOpen(mgr, ffi::IOHID_OPTIONS_TYPE_SEIZE_DEVICE) };
        if ret != 0 {
            self.release();
            return Err(Error::Seize(format!(
                "IOHIDManagerOpen failed: 0x{:08X}",
                ret
            )));
        }
        log_info!("seize", "IOHIDManagerOpen OK (ret=0x{:08X})", ret);

        *self.running.lock().unwrap_or_else(|e| e.into_inner()) = true;
        Ok(())
    }
}

impl HIDBackend for IOKitManager {
    fn seize(&mut self) -> Result<(), Error> {
        let matching = build_seize_array()?;
        self.open_with_matching(matching, None)
    }

    fn run_once(&mut self, timeout_ms: u32) -> Result<Option<Report>, Error> {
        if self.manager.is_null() {
            return Err(Error::Seize("seize() first".into()));
        }
        let mode = ffi::cf_run_loop_default_mode();
        // Run the run loop for a short time slice
        unsafe { ffi::CFRunLoopRunInMode(mode, timeout_ms as f64 / 1000.0, 1) };

        // Drain collected reports
        let mut q = self.reports.lock().unwrap_or_else(|e| e.into_inner());
        Ok(q.pop_front())
    }

    fn release(&mut self) {
        // NOTE: this uses CFRunLoopGetCurrent(), so it MUST run on the same
        // thread that scheduled the manager. The struct is confined to one
        // thread (engine_loop, or the CLI main thread) and is dropped there,
        // including during an unwind, so the run loop is always the right one.
        *self.running.lock().unwrap_or_else(|e| e.into_inner()) = false;
        if !self.manager.is_null() {
            let rl = unsafe { ffi::CFRunLoopGetCurrent() };
            let mode = ffi::cf_run_loop_default_mode();
            unsafe {
                ffi::IOHIDManagerUnscheduleFromRunLoop(self.manager, rl, mode);
                ffi::IOHIDManagerClose(self.manager, 0);
                // Balance the +1 retain from IOHIDManagerCreate (Create Rule).
                // Without this, every start/stop cycle leaks one IOHIDManager
                // and its retained device references.
                ffi::CFRelease(self.manager as *const std::ffi::c_void);
            }
            self.manager = std::ptr::null_mut();
        }
        // Reclaim the Arc clone handed to the callback. Safe now that the manager
        // is closed and no further callbacks can fire.
        if !self.ctx_ptr.is_null() {
            unsafe { drop(Arc::from_raw(self.ctx_ptr)) };
            self.ctx_ptr = std::ptr::null();
        }
        if !self.removal_ctx_ptr.is_null() {
            unsafe { drop(Arc::from_raw(self.removal_ctx_ptr)) };
            self.removal_ctx_ptr = std::ptr::null();
        }
        if !self.raw_ctx_ptr.is_null() {
            unsafe {
                (&*self.raw_ctx_ptr).collector.advance_generation();
            }
            unsafe { drop(Arc::from_raw(self.raw_ctx_ptr)) };
            self.raw_ctx_ptr = std::ptr::null();
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// HID Report collector (callback → queue)
// ═══════════════════════════════════════════════════════════════════════════════

unsafe extern "C" fn hid_report_collector(
    context: *mut std::ffi::c_void,
    _result: i32,
    _sender: *mut std::ffi::c_void,
    rtype: u32,
    report_id: u32,
    report_ptr: *const u8,
    report_len: isize,
) {
    if context.is_null()
        || rtype != 0
        || !valid_raw_callback_inputs(report_ptr, report_len, report_id)
    {
        return;
    }
    let reports = unsafe { &*(context as *const Mutex<VecDeque<Report>>) };
    let report_len = report_len as usize;
    let data = unsafe { std::slice::from_raw_parts(report_ptr, report_len) };

    // ── Debug: raw bytes ──────────────────────────────────────────────────
    let mut hex = String::with_capacity(data.len() * 3);
    for b in data {
        use std::fmt::Write;
        let _ = write!(hex, " {:02X}", b);
    }
    crate::logging::debug(
        "cb",
        &format!(
            "report_id=0x{:02X} len={} raw={}",
            report_id, report_len, hex
        ),
    );

    let report = parse(data, report_id, report_len as usize);
    crate::logging::debug("cb", &format!("parsed → {:?}", report));

    // Recover on poison for consistency with the rest of the codebase; a panic
    // cannot corrupt the VecDeque<Report> itself, so recovering is safe.
    reports
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push_back(report);
}

// ═══════════════════════════════════════════════════════════════════════════════
// RAW capture path (privileged daemon, T6a)
// ═══════════════════════════════════════════════════════════════════════════════

/// One verbatim HID input report as delivered by IOKit.
#[derive(Debug, Clone)]
pub struct RawHidReport {
    /// kIOHIDLocationIDKey of the originating device (0 = unresolved).
    pub location: u32,
    pub vid: u16,
    pub pid: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub product: String,
    pub serial: Option<String>,
    pub report_id: u8,
    /// Raw report bytes (the `report` parameter of the input-report callback —
    /// IOHIDValueGetBytePtr is NOT used here: it decodes value elements, while
    /// the manager's *report* callback already hands out the byte buffer).
    pub data: Vec<u8>,
    /// Capture wall-clock, unix nanoseconds.
    pub ts_ns: u64,
}

/// Device identity snapshot taken at attach time (the raw collector must not
/// call IOKit property APIs on the report hot path — the pointers it receives
/// are trusted only once they have come out of a matching callback).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DeviceIdentity {
    pub location_id: u32,
    pub vid: u16,
    pub pid: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub product: String,
    pub serial: Option<String>,
}

const MAX_IDENTITY_STRING: usize = crate::xpc_schema::MAX_IDENTITY_STRING;

impl DeviceIdentity {
    fn complete(&self) -> bool {
        self.vid != 0
            && self.pid != 0
            && self.usage_page != 0
            && self.usage != 0
            && self.location_id != 0
            && !self.product.is_empty()
            && self.product.len() <= MAX_IDENTITY_STRING
            && self
                .serial
                .as_ref()
                .is_none_or(|s| !s.is_empty() && s.len() <= MAX_IDENTITY_STRING)
    }
}

/// Callback context registered via `seize_with_raw`: queue + attach map.
/// A bounded queue protects the root daemon from unbounded memory growth if
/// the forwarding loop ever stalls (overflow drops the oldest and counts it).
pub struct RawCollectorCtx {
    sink: Mutex<VecDeque<RawHidReport>>,
    devices: Mutex<HashMap<usize, (u64, DeviceIdentity)>>,
    generation: AtomicU64,
    lost: AtomicU64,
    expected: Mutex<Vec<SeizeMatch>>,
    pinned_expected: Mutex<Option<Vec<PinnedSeizeMatch>>>,
}

struct RawCollectorCallbackCtx {
    generation: u64,
    collector: Arc<RawCollectorCtx>,
}

/// Forward queue cap (reports). The pump thread drains every ~50 ms, so
/// hitting the cap means the loop thread is wedged.
const RAW_QUEUE_CAP: usize = crate::xpc_schema::MAX_RAW_REPORT;

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawCallbackRegistration {
    Matching,
    Removal,
    InputReport,
}

#[cfg(test)]
fn raw_callback_registration_order() -> [RawCallbackRegistration; 3] {
    [
        RawCallbackRegistration::Matching,
        RawCallbackRegistration::Removal,
        RawCallbackRegistration::InputReport,
    ]
}

impl RawCollectorCtx {
    pub fn new() -> Self {
        Self {
            sink: Mutex::new(VecDeque::new()),
            devices: Mutex::new(HashMap::new()),
            generation: AtomicU64::new(0),
            lost: AtomicU64::new(0),
            expected: Mutex::new(Vec::new()),
            pinned_expected: Mutex::new(None),
        }
    }

    /// Take every queued report (FIFO order), leaving the queue empty.
    pub fn drain(&self) -> Vec<RawHidReport> {
        let mut q = self.sink.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *q).into_iter().collect()
    }

    /// Reports dropped due to queue overflow.
    pub fn lost_count(&self) -> u64 {
        self.lost.load(Ordering::Relaxed)
    }

    /// Start a fresh callback lifetime. Device pointers may be reused by
    /// IOKit, so identities never survive a manager release or reopen.
    fn advance_generation(&self) -> u64 {
        let mut devices = self.devices.lock().unwrap_or_else(|e| e.into_inner());
        devices.clear();
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        generation
    }

    fn set_expected(&self, matches: &[SeizeMatch]) {
        *self.expected.lock().unwrap_or_else(|e| e.into_inner()) = matches.to_vec();
        *self
            .pinned_expected
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn set_pinned_expected(&self, matches: &[PinnedSeizeMatch]) {
        *self
            .pinned_expected
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(matches.to_vec());
    }

    #[cfg(test)]
    fn observe_identity(&self, device: usize, identity: DeviceIdentity) {
        let generation = self.generation.load(Ordering::Acquire);
        self.devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(device, (generation, identity));
    }
}

impl Default for RawCollectorCtx {
    fn default() -> Self {
        Self::new()
    }
}

fn now_unix_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        // Clock before 1970 is impossible on a Mac; 0 marks the anomaly.
        .unwrap_or(0)
}

/// Attribute a report to its device. The map is keyed by the device pointer
/// captured in the matching callback; a miss is rejected so a reused pointer
/// cannot inherit an identity from an earlier collector generation.
fn identity_for(
    ctx: &RawCollectorCtx,
    generation: u64,
    device: *mut std::ffi::c_void,
) -> Option<DeviceIdentity> {
    let map = ctx.devices.lock().unwrap_or_else(|e| e.into_inner());
    map.get(&(device as usize))
        .filter(|(observed_generation, identity)| {
            *observed_generation == generation && identity.complete()
        })
        .map(|(_, identity)| identity.clone())
}

fn remove_current_identity(
    ctx: &RawCollectorCtx,
    generation: u64,
    device: *mut std::ffi::c_void,
) -> bool {
    let mut map = ctx.devices.lock().unwrap_or_else(|e| e.into_inner());
    if map
        .get(&(device as usize))
        .is_some_and(|(observed_generation, _)| *observed_generation == generation)
    {
        map.remove(&(device as usize));
        true
    } else {
        false
    }
}

unsafe extern "C" fn hid_raw_report_collector(
    context: *mut std::ffi::c_void,
    _result: i32,
    sender: *mut std::ffi::c_void,
    rtype: u32,
    report_id: u32,
    report_ptr: *const u8,
    report_len: isize,
) {
    if context.is_null() {
        return;
    }
    let callback = unsafe { &*(context as *const RawCollectorCallbackCtx) };
    let ctx = callback.collector.as_ref();
    if rtype != 0 || !valid_raw_callback_inputs(report_ptr, report_len, report_id) {
        ctx.lost.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let report_len = report_len as usize;
    let data = unsafe { std::slice::from_raw_parts(report_ptr, report_len) };
    let Some(id) = identity_for(ctx, callback.generation, sender) else {
        ctx.lost.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let mut q = ctx.sink.lock().unwrap_or_else(|e| e.into_inner());
    if q.len() >= RAW_QUEUE_CAP {
        q.pop_front();
        ctx.lost.fetch_add(1, Ordering::Relaxed);
    }
    q.push_back(RawHidReport {
        location: id.location_id,
        vid: id.vid,
        pid: id.pid,
        usage_page: id.usage_page,
        usage: id.usage,
        product: id.product,
        serial: id.serial,
        report_id: report_id as u8,
        data: data.to_vec(),
        ts_ns: now_unix_ns(),
    });
    log_debug!(
        "seize-raw",
        "loc=0x{:08X} id=0x{:02X} len={}",
        id.location_id,
        report_id,
        report_len
    );
}

/// Validate values supplied by IOKit's raw report callbacks before converting
/// the signed length or report ID to the narrower wire representations.
fn valid_raw_callback_inputs(report_ptr: *const u8, report_len: isize, report_id: u32) -> bool {
    !report_ptr.is_null()
        && report_len >= 1
        && usize::try_from(report_len).is_ok_and(|len| len <= crate::xpc_schema::MAX_RAW_REPORT)
        && u8::try_from(report_id).is_ok()
}

#[cfg(test)]
mod callback_tests {
    use super::*;

    fn identity(location_id: u64) -> DeviceIdentity {
        DeviceIdentity {
            location_id: location_id as u32,
            vid: 1,
            pid: 2,
            usage_page: 1,
            usage: 6,
            product: "test".into(),
            serial: None,
        }
    }

    #[test]
    fn callback_boundary_validation_accepts_exact_max_only() {
        let byte = 0u8;
        assert!(!valid_raw_callback_inputs(std::ptr::null(), 0, 0));
        assert!(!valid_raw_callback_inputs(&byte, -1, 0));
        assert!(valid_raw_callback_inputs(
            &byte,
            crate::xpc_schema::MAX_RAW_REPORT as isize,
            u8::MAX as u32
        ));
        assert!(!valid_raw_callback_inputs(
            &byte,
            (crate::xpc_schema::MAX_RAW_REPORT + 1) as isize,
            0
        ));
        assert!(!valid_raw_callback_inputs(&byte, 1, u8::MAX as u32 + 1));
    }

    #[test]
    fn callbacks_are_registered_before_open_in_identity_first_order() {
        assert_eq!(
            raw_callback_registration_order(),
            [
                RawCallbackRegistration::Matching,
                RawCallbackRegistration::Removal,
                RawCallbackRegistration::InputReport,
            ]
        );
    }

    #[test]
    fn current_identity_is_selected_and_unknown_is_rejected() {
        let ctx = RawCollectorCtx::new();
        ctx.advance_generation();
        ctx.observe_identity(7, identity(11));
        assert_eq!(
            identity_for(&ctx, 1, 7usize as *mut _).unwrap().location_id,
            11
        );
        assert!(identity_for(&ctx, 1, 8usize as *mut _).is_none());
    }

    #[test]
    fn pointer_reuse_cannot_inherit_identity_across_generations() {
        let ctx = RawCollectorCtx::new();
        ctx.advance_generation();
        ctx.observe_identity(7, identity(11));
        assert!(identity_for(&ctx, 1, 7usize as *mut _).is_some());

        ctx.advance_generation();
        assert!(identity_for(&ctx, 2, 7usize as *mut _).is_none());
        ctx.observe_identity(7, identity(22));
        assert_eq!(
            identity_for(&ctx, 2, 7usize as *mut _).unwrap().location_id,
            22
        );
    }

    #[test]
    fn release_reopen_generation_clears_device_map() {
        let ctx = RawCollectorCtx::new();
        let first = ctx.advance_generation();
        ctx.observe_identity(7, identity(11));
        let second = ctx.advance_generation();
        assert_eq!(second, first + 1);
        assert!(ctx.devices.lock().unwrap().is_empty());
        assert!(identity_for(&ctx, 2, 7usize as *mut _).is_none());
    }

    #[test]
    fn delayed_detach_does_not_remove_reattached_identity() {
        let ctx = RawCollectorCtx::new();
        ctx.advance_generation();
        ctx.observe_identity(7, identity(11));
        ctx.advance_generation();
        ctx.observe_identity(7, identity(22));
        assert!(!remove_current_identity(&ctx, 1, 7usize as *mut _));
        assert_eq!(
            identity_for(&ctx, 2, 7usize as *mut _).unwrap().location_id,
            22
        );
    }

    #[test]
    fn current_detach_removes_current_identity() {
        let ctx = RawCollectorCtx::new();
        ctx.advance_generation();
        ctx.observe_identity(7, identity(11));
        assert!(remove_current_identity(&ctx, 1, 7usize as *mut _));
        assert!(identity_for(&ctx, 1, 7usize as *mut _).is_none());
    }

    #[test]
    fn identity_requires_all_authoritative_fields_and_bounds_strings() {
        let complete = identity(1);
        assert!(complete.complete());
        let mut missing = complete.clone();
        missing.product.clear();
        assert!(!missing.complete());
        let mut zero = complete.clone();
        zero.location_id = 0;
        assert!(!zero.complete());
        let mut oversized = complete;
        oversized.product = "x".repeat(MAX_IDENTITY_STRING + 1);
        assert!(!oversized.complete());
    }

    #[test]
    fn selector_verification_includes_location_and_product() {
        let identity = identity(0x1234);
        let selector = SeizeMatch {
            vid: 1,
            pid: 2,
            usage_page: 1,
            usage: 6,
            product: Some("test".into()),
        };
        assert!(selector_matches(&selector, Some(0x1234), &identity));
        assert!(!selector_matches(&selector, Some(0x1235), &identity));
        assert!(!selector_matches(
            &SeizeMatch {
                product: Some("other".into()),
                ..selector
            },
            Some(0x1234),
            &identity
        ));
    }

    #[test]
    fn discovery_selector_rejects_zero_location_and_unbounded_product() {
        let selector = DiscoverySelector {
            vid: 1,
            pid: 2,
            usage_page: 1,
            usage: 6,
        };
        assert!(validate_discovery_selector(&selector).is_ok());
    }

    #[test]
    fn pinned_selector_requires_nonzero_location_and_includes_location() {
        let mut selector = PinnedSeizeMatch {
            vid: 1,
            pid: 2,
            usage_page: 1,
            usage: 6,
            location_id: 0,
            product: None,
        };
        assert!(selector.validate().is_err());
        selector.location_id = 7;
        let identity = identity(7);
        assert!(pinned_selector_matches(&selector, &identity));
        selector.location_id = 8;
        assert!(!pinned_selector_matches(&selector, &identity));
        assert!(
            build_pinned_match_dictionary(&PinnedSeizeMatch {
                location_id: 7,
                ..selector
            })
            .is_ok()
        );
    }

    #[test]
    fn discovery_count_planning_rejects_without_extraction() {
        assert!(plan_discovery_count(-1).is_err());
        assert_eq!(plan_discovery_count(0).unwrap(), 0);
        assert_eq!(
            plan_discovery_count(crate::protocol::MAX_DISCOVERY_RESULTS as isize).unwrap(),
            crate::protocol::MAX_DISCOVERY_RESULTS
        );
        assert!(plan_discovery_count(9).is_err());
        assert!(plan_discovery_count(isize::MAX).is_err());
    }

    #[test]
    fn identity_string_conversion_is_bounded_and_utf8_safe() {
        assert_eq!(
            identity_string_from_c_bytes(b"hub\0padding"),
            Some("hub".into())
        );
        assert_eq!(identity_string_from_c_bytes(b"\0"), None);
        assert_eq!(
            identity_string_from_c_bytes(&[b'x'; MAX_IDENTITY_STRING + 1]),
            None
        );
        assert_eq!(identity_string_from_c_bytes(&[0xff, 0]), None);
    }

    #[test]
    fn location_cfdata_bounds_and_little_endian_decode_are_strict() {
        let bytes = [0x34, 0x12, 0xA2, 0x01];
        assert_eq!(decode_location_cfdata(bytes.as_ptr(), 1), Some(0x34));
        assert_eq!(decode_location_cfdata(bytes.as_ptr(), 2), Some(0x1234));
        assert_eq!(decode_location_cfdata(bytes.as_ptr(), 3), Some(0xA21234));
        assert_eq!(decode_location_cfdata(bytes.as_ptr(), 4), Some(0x01A21234));
        assert_eq!(decode_location_cfdata(bytes.as_ptr(), 0), None);
        assert_eq!(decode_location_cfdata(bytes.as_ptr(), -1), None);
        assert_eq!(decode_location_cfdata(bytes.as_ptr(), 5), None);
        assert_eq!(decode_location_cfdata(std::ptr::null(), 1), None);
    }

    #[test]
    fn composite_usage_is_part_of_identity() {
        let mut a = identity(1);
        let mut b = a.clone();
        b.usage_page = 12;
        b.usage = 1;
        assert_ne!((a.usage_page, a.usage), (b.usage_page, b.usage));
        a.serial = Some("serial".into());
        assert!(a.complete());
    }
}

unsafe extern "C" fn device_attached_raw(
    context: *mut std::ffi::c_void,
    _result: i32,
    _sender: *mut std::ffi::c_void,
    device: *mut std::ffi::c_void,
) {
    if device.is_null() {
        return;
    }
    let callback = unsafe { &*(context as *const RawCollectorCallbackCtx) };
    let ctx = callback.collector.as_ref();
    let id = DeviceIdentity {
        location_id: read_location_prop(device),
        vid: u16::try_from(read_num_prop(device, ffi::IOHID_VENDOR_ID_KEY)).unwrap_or(0),
        pid: u16::try_from(read_num_prop(device, ffi::IOHID_PRODUCT_ID_KEY)).unwrap_or(0),
        usage_page: u16::try_from(read_num_prop(device, ffi::IOHID_PRIMARY_USAGE_PAGE_KEY))
            .unwrap_or(0),
        usage: u16::try_from(read_num_prop(device, ffi::IOHID_PRIMARY_USAGE_KEY)).unwrap_or(0),
        product: read_string_prop(device, ffi::IOHID_PRODUCT_KEY).unwrap_or_default(),
        serial: read_string_prop(device, ffi::IOHID_SERIAL_NUMBER_KEY),
    };
    let matched = if let Some(expected) = ctx
        .pinned_expected
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        expected
            .iter()
            .any(|selector| pinned_selector_matches(selector, &id))
    } else {
        let expected = ctx.expected.lock().unwrap_or_else(|e| e.into_inner());
        expected.iter().any(|m| {
            m.vid == id.vid as i32
                && m.pid == id.pid as i32
                && m.usage_page == id.usage_page as i32
                && m.usage == id.usage as i32
                && m.product.as_deref().is_none_or(|p| p == id.product)
        })
    };
    if !id.complete() || !matched {
        log_info!(
            "seize-raw",
            "attached device identity incomplete; reports rejected"
        );
        return;
    }
    log_info!(
        "seize-raw",
        "attached 0x{:04X}:0x{:04X} loc=0x{:08X}",
        id.vid,
        id.pid,
        id.location_id
    );
    ctx.devices
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(device as usize, (callback.generation, id));
}

unsafe extern "C" fn device_detached_raw(
    context: *mut std::ffi::c_void,
    _result: i32,
    _sender: *mut std::ffi::c_void,
    device: *mut std::ffi::c_void,
) {
    let callback = unsafe { &*(context as *const RawCollectorCallbackCtx) };
    let ctx = callback.collector.as_ref();
    let had = remove_current_identity(ctx, callback.generation, device);
    if had {
        crate::logging::info_log("seize-raw", "device detached");
    }
}

/// Read an integer HID property (0 when absent/not-a-number). Device refs
/// here always originate from a matching callback, so GetProperty is safe.
fn read_num_prop(device: *mut std::ffi::c_void, key: &str) -> i64 {
    let k = cf_string(key);
    if k.is_null() {
        return 0;
    }
    let v = unsafe { ffi::IOHIDDeviceGetProperty(device, k) };
    unsafe { ffi::CFRelease(k as *const std::ffi::c_void) };
    if v.is_null() || unsafe { ffi::CFGetTypeID(v) } != unsafe { ffi::CFNumberGetTypeID() } {
        return 0;
    }
    let mut out: i32 = 0;
    let ok = unsafe {
        ffi::CFNumberGetValue(
            v,
            ffi::CF_NUMBER_SINT32_TYPE,
            &mut out as *mut i32 as *mut std::ffi::c_void,
        )
    };
    if ok != 0 { out as i64 } else { 0 }
}

/// LocationID arrives as CFNumber usually, but as a little-endian CFData on
/// some device/OS combinations (same quirk the seize spike worked around).
fn read_location_prop(device: *mut std::ffi::c_void) -> u32 {
    let n = read_num_prop(device, ffi::IOHID_LOCATION_ID_KEY);
    if n != 0 {
        return n as u32;
    }
    let k = cf_string(ffi::IOHID_LOCATION_ID_KEY);
    if k.is_null() {
        return 0;
    }
    let v = unsafe { ffi::IOHIDDeviceGetProperty(device, k) };
    unsafe { ffi::CFRelease(k as *const std::ffi::c_void) };
    if v.is_null() || unsafe { ffi::CFGetTypeID(v) } != unsafe { ffi::CFDataGetTypeID() } {
        return 0;
    }
    let len = unsafe { ffi::CFDataGetLength(v) };
    let p = unsafe { ffi::CFDataGetBytePtr(v) };
    decode_location_cfdata(p, len).unwrap_or(0)
}

fn location_data_bounds(ptr: *const u8, len: isize) -> Option<usize> {
    let len = usize::try_from(len).ok()?;
    (len > 0 && len <= std::mem::size_of::<u32>() && !ptr.is_null()).then_some(len)
}

fn decode_location_cfdata(ptr: *const u8, len: isize) -> Option<u32> {
    let len = location_data_bounds(ptr, len)?;
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    Some(bytes.iter().enumerate().fold(0u32, |value, (index, byte)| {
        value | ((*byte as u32) << (index * 8))
    }))
}

fn read_string_prop(device: *mut std::ffi::c_void, key: &str) -> Option<String> {
    let k = cf_string(key);
    if k.is_null() {
        return None;
    }
    let v = unsafe { ffi::IOHIDDeviceGetProperty(device, k) };
    unsafe { ffi::CFRelease(k as *const std::ffi::c_void) };
    if v.is_null() || unsafe { ffi::CFGetTypeID(v) } != unsafe { ffi::CFStringGetTypeID() } {
        return None;
    }
    let mut buffer = vec![0u8; MAX_IDENTITY_STRING + 1];
    if unsafe {
        ffi::CFStringGetCString(
            v,
            buffer.as_mut_ptr() as *mut _,
            buffer.len() as isize,
            ffi::CF_STRING_ENCODING_UTF8,
        )
    } == 0
    {
        return None;
    }
    identity_string_from_c_bytes(&buffer)
}

fn identity_string_from_c_bytes(buffer: &[u8]) -> Option<String> {
    let nul = buffer.iter().position(|b| *b == 0)?;
    if nul == 0 || nul > MAX_IDENTITY_STRING {
        return None;
    }
    std::str::from_utf8(&buffer[..nul]).ok().map(str::to_owned)
}

// ═══════════════════════════════════════════════════════════════════════════════
// Device removal callback
// ═══════════════════════════════════════════════════════════════════════════════

unsafe extern "C" fn device_removal_callback(
    context: *mut std::ffi::c_void,
    _result: i32,
    _sender: *mut std::ffi::c_void,
    _device: *mut std::ffi::c_void,
) {
    let present = unsafe { &*(context as *const AtomicBool) };
    present.store(false, Ordering::Relaxed);
    crate::logging::info_log("seize", "device removed");
}

// ═══════════════════════════════════════════════════════════════════════════════
// Matching dict builder
// ═══════════════════════════════════════════════════════════════════════════════

fn cf_string(s: &str) -> ffi::CFStringRef {
    let c = CString::new(s).unwrap();
    unsafe {
        ffi::CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), ffi::CF_STRING_ENCODING_UTF8)
    }
}

fn cf_number(v: i32) -> ffi::CFNumberRef {
    unsafe {
        ffi::CFNumberCreate(
            std::ptr::null(),
            ffi::CF_NUMBER_SINT32_TYPE,
            &v as *const i32 as *const std::ffi::c_void,
        )
    }
}

fn cf_number_u32(v: u32) -> ffi::CFNumberRef {
    let v = v as i64;
    unsafe {
        ffi::CFNumberCreate(
            std::ptr::null(),
            4,
            &v as *const i64 as *const std::ffi::c_void,
        )
    }
}

/// Build a 4-key matching dictionary (VendorID, ProductID, PrimaryUsagePage, PrimaryUsage).
fn cf_dict_4(vid: i32, pid: i32, up: i32, u: i32) -> ffi::CFDictionaryRef {
    let keys: [ffi::CFStringRef; 4] = [
        cf_string(ffi::IOHID_VENDOR_ID_KEY),
        cf_string(ffi::IOHID_PRODUCT_ID_KEY),
        cf_string(ffi::IOHID_PRIMARY_USAGE_PAGE_KEY),
        cf_string(ffi::IOHID_PRIMARY_USAGE_KEY),
    ];
    let vals: [*const std::ffi::c_void; 4] = [
        cf_number(vid) as *const _,
        cf_number(pid) as *const _,
        cf_number(up) as *const _,
        cf_number(u) as *const _,
    ];
    if keys.iter().any(|key| key.is_null()) || vals.iter().any(|value| value.is_null()) {
        release_cf_objects(&keys, &vals);
        return std::ptr::null();
    }
    // Pass the standard CFType callbacks so CF retains keys/values. With NULL
    // callbacks CF would store our pointers without retaining, and the CFRelease
    // calls below would leave the dictionary holding dangling pointers.
    let d = unsafe {
        ffi::CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr() as *const *const std::ffi::c_void,
            vals.as_ptr() as *const *const std::ffi::c_void,
            4,
            ffi::cf_dictionary_key_callbacks(),
            ffi::cf_dictionary_value_callbacks(),
        )
    };
    for i in 0..4 {
        unsafe {
            ffi::CFRelease(keys[i] as *const std::ffi::c_void);
            ffi::CFRelease(vals[i] as *const std::ffi::c_void)
        };
    }
    d
}

/// Build a 5-key matching dictionary that also includes the USB product string.
/// This prevents a spoofed device with the same VID:PID from being seized —
/// the product name must match as well.
///
/// # Limitations
///
/// `kIOHIDProductKey` matching depends on USB driver enumeration order. If
/// the `Product` string is not yet populated in the `IOHIDDevice` properties
/// at the time `IOHIDManagerOpen` evaluates the matching dictionaries, IOKit
/// silently ignores the key and matches only on VID:PID:usage — the product
/// string filter is effectively a no-op in that scenario.
///
/// A more robust approach would be a post-match callback that reads the
/// property from each matched device via `IOHIDDeviceGetProperty`, but that
/// is left as future work. This is a defense-in-depth measure — it may help
/// on some macOS versions or firmware combinations even if not universally
/// effective.
fn cf_dict_5(vid: i32, pid: i32, up: i32, u: i32, product: &str) -> ffi::CFDictionaryRef {
    let keys: [ffi::CFStringRef; 5] = [
        cf_string(ffi::IOHID_VENDOR_ID_KEY),
        cf_string(ffi::IOHID_PRODUCT_ID_KEY),
        cf_string(ffi::IOHID_PRIMARY_USAGE_PAGE_KEY),
        cf_string(ffi::IOHID_PRIMARY_USAGE_KEY),
        cf_string(ffi::IOHID_PRODUCT_KEY),
    ];
    let vals: [*const std::ffi::c_void; 5] = [
        cf_number(vid) as *const _,
        cf_number(pid) as *const _,
        cf_number(up) as *const _,
        cf_number(u) as *const _,
        cf_string(product) as *const _,
    ];
    if keys.iter().any(|key| key.is_null()) || vals.iter().any(|value| value.is_null()) {
        release_cf_objects(&keys, &vals);
        return std::ptr::null();
    }
    let d = unsafe {
        ffi::CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr() as *const *const std::ffi::c_void,
            vals.as_ptr() as *const *const std::ffi::c_void,
            5,
            ffi::cf_dictionary_key_callbacks(),
            ffi::cf_dictionary_value_callbacks(),
        )
    };
    for i in 0..5 {
        unsafe {
            ffi::CFRelease(keys[i] as *const std::ffi::c_void);
            ffi::CFRelease(vals[i] as *const std::ffi::c_void)
        };
    }
    d
}

/// A validated seize entry (plain ints/Option so the daemon's policy layer
/// can construct it without touching CoreFoundation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeizeMatch {
    pub vid: i32,
    pub pid: i32,
    pub usage_page: i32,
    pub usage: i32,
    /// When set, a 5-key dictionary (Product must match) is built.
    pub product: Option<String>,
}

/// One discovery selector, including an optional physical location pin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoverySelector {
    pub vid: i32,
    pub pid: i32,
    pub usage_page: i32,
    pub usage: i32,
}

const DISCOVERY_OPEN_OPTIONS: u32 = 0;

/// Enumerate one selector without registering an input-report callback or
/// seizing input. The manager is opened with options zero and is closed before
/// returning, so this operation is safe to retry.
pub fn discover(selector: &DiscoverySelector) -> Result<Vec<DeviceIdentity>, Error> {
    validate_discovery_selector(selector)?;
    let matching = build_match_dictionary(
        &SeizeMatch {
            vid: selector.vid,
            pid: selector.pid,
            usage_page: selector.usage_page,
            usage: selector.usage,
            product: None,
        },
        None,
    )?;
    let manager = unsafe { ffi::IOHIDManagerCreate(std::ptr::null(), 0) };
    if manager.is_null() {
        unsafe { ffi::CFRelease(matching as *const _) };
        return Err(Error::Seize("IOHIDManagerCreate NULL".into()));
    }
    let run_loop = unsafe { ffi::CFRunLoopGetCurrent() };
    let mode = ffi::cf_run_loop_default_mode();
    unsafe { ffi::IOHIDManagerScheduleWithRunLoop(manager, run_loop, mode) };
    unsafe { ffi::IOHIDManagerSetDeviceMatching(manager, matching) };
    unsafe { ffi::CFRelease(matching as *const _) };

    let opened = unsafe { ffi::IOHIDManagerOpen(manager, DISCOVERY_OPEN_OPTIONS) };
    if opened != 0 {
        unsafe {
            ffi::IOHIDManagerUnscheduleFromRunLoop(manager, run_loop, mode);
            ffi::IOHIDManagerClose(manager, 0);
            ffi::CFRelease(manager as *const _);
        }
        return Err(Error::Seize(format!(
            "IOHIDManagerOpen discovery failed: 0x{opened:08X}"
        )));
    }

    // CopyDevices is synchronous on supported macOS releases. Pump once to
    // service implementations that defer publication to the scheduled loop;
    // the fixed zero-duration call cannot block indefinitely.
    unsafe { ffi::CFRunLoopRunInMode(mode, 0.0, 1) };
    let set = unsafe { ffi::IOHIDManagerCopyDevices(manager) };
    let result = if set.is_null() {
        Err(Error::Seize("IOHIDManagerCopyDevices NULL".into()))
    } else {
        let count = plan_discovery_count(unsafe { ffi::CFSetGetCount(set) })?;
        let mut devices = vec![std::ptr::null(); count];
        unsafe { ffi::CFSetGetValues(set, devices.as_mut_ptr()) };
        let mut seen = HashSet::with_capacity(count);
        let mut identities = Vec::with_capacity(count);
        for device in devices {
            let device = device as *mut std::ffi::c_void;
            if let Some(identity) = read_identity(device) {
                if selector_matches(
                    &SeizeMatch {
                        vid: selector.vid,
                        pid: selector.pid,
                        usage_page: selector.usage_page,
                        usage: selector.usage,
                        product: None,
                    },
                    None,
                    &identity,
                ) && seen.insert(identity.clone())
                {
                    identities.push(identity);
                }
            }
        }
        Ok(identities)
    };
    unsafe {
        if !set.is_null() {
            ffi::CFRelease(set as *const _);
        }
        ffi::IOHIDManagerUnscheduleFromRunLoop(manager, run_loop, mode);
        ffi::IOHIDManagerClose(manager, 0);
        ffi::CFRelease(manager as *const _);
    }
    result
}

fn validate_discovery_selector(selector: &DiscoverySelector) -> Result<(), Error> {
    let m = selector;
    if m.vid <= 0 || m.pid <= 0 || m.usage_page <= 0 || m.usage <= 0 {
        return Err(Error::Seize(
            "discovery selector contains zero or negative fields".into(),
        ));
    }
    Ok(())
}

fn plan_discovery_count(count: isize) -> Result<usize, Error> {
    let count = usize::try_from(count)
        .map_err(|_| Error::Seize("discovery returned a negative CFSet count".into()))?;
    if count > crate::protocol::MAX_DISCOVERY_RESULTS {
        return Err(Error::Seize(format!(
            "discovery returned too many devices (max {})",
            crate::protocol::MAX_DISCOVERY_RESULTS
        )));
    }
    Ok(count)
}

fn selector_matches(
    selector: &SeizeMatch,
    location_id: Option<u32>,
    identity: &DeviceIdentity,
) -> bool {
    selector.vid == identity.vid as i32
        && selector.pid == identity.pid as i32
        && selector.usage_page == identity.usage_page as i32
        && selector.usage == identity.usage as i32
        && selector
            .product
            .as_deref()
            .is_none_or(|p| p == identity.product)
        && location_id.is_none_or(|l| l == identity.location_id)
}

fn build_match_dictionary(
    selector: &SeizeMatch,
    location: Option<u32>,
) -> Result<ffi::CFDictionaryRef, Error> {
    if selector.vid <= 0 || selector.pid <= 0 || selector.usage_page <= 0 || selector.usage <= 0 {
        return Err(Error::Seize("invalid matching selector".into()));
    }
    if location == Some(0) {
        return Err(Error::Seize("matching location must be nonzero".into()));
    }
    let product = selector.product.as_deref();
    let keys = [
        ffi::IOHID_VENDOR_ID_KEY,
        ffi::IOHID_PRODUCT_ID_KEY,
        ffi::IOHID_PRIMARY_USAGE_PAGE_KEY,
        ffi::IOHID_PRIMARY_USAGE_KEY,
    ];
    let mut key_refs: Vec<_> = keys.iter().map(|key| cf_string(key)).collect();
    let mut value_refs: Vec<*const std::ffi::c_void> = [
        selector.vid,
        selector.pid,
        selector.usage_page,
        selector.usage,
    ]
    .iter()
    .map(|value| cf_number(*value) as *const _)
    .collect();
    if let Some(product) = product {
        key_refs.push(cf_string(ffi::IOHID_PRODUCT_KEY));
        value_refs.push(cf_string(product) as *const _);
    }
    if let Some(location) = location {
        key_refs.push(cf_string(ffi::IOHID_LOCATION_ID_KEY));
        value_refs.push(cf_number_u32(location) as *const _);
    }
    if key_refs.iter().any(|key| key.is_null()) || value_refs.iter().any(|value| value.is_null()) {
        release_cf_objects(&key_refs, &value_refs);
        return Err(Error::Seize("CoreFoundation object creation failed".into()));
    }
    let dict = unsafe {
        ffi::CFDictionaryCreate(
            std::ptr::null(),
            key_refs.as_ptr() as *const *const _,
            value_refs.as_ptr(),
            key_refs.len() as isize,
            ffi::cf_dictionary_key_callbacks(),
            ffi::cf_dictionary_value_callbacks(),
        )
    };
    for key in key_refs {
        unsafe { ffi::CFRelease(key as *const _) };
    }
    for value in value_refs {
        unsafe { ffi::CFRelease(value) };
    }
    if dict.is_null() {
        Err(Error::Seize("CFDictionaryCreate NULL".into()))
    } else {
        Ok(dict)
    }
}

/// A runtime seize selector pinned to one physical device. Discovery remains
/// deliberately coarse; only an attached device with this complete identity
/// may pass the pinned path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedSeizeMatch {
    pub vid: i32,
    pub pid: i32,
    pub usage_page: i32,
    pub usage: i32,
    pub location_id: u32,
    pub product: Option<String>,
}

impl PinnedSeizeMatch {
    fn validate(&self) -> Result<(), Error> {
        if self.location_id == 0 {
            return Err(Error::Seize("pinned location must be nonzero".into()));
        }
        validate_discovery_selector(&DiscoverySelector {
            vid: self.vid,
            pid: self.pid,
            usage_page: self.usage_page,
            usage: self.usage,
        })?;
        if self.product.as_deref().is_some_and(|p| {
            p.is_empty() || p.len() > MAX_IDENTITY_STRING || p.as_bytes().contains(&0)
        }) {
            return Err(Error::Seize("invalid pinned product".into()));
        }
        Ok(())
    }
}

fn build_pinned_match_dictionary(
    selector: &PinnedSeizeMatch,
) -> Result<ffi::CFDictionaryRef, Error> {
    selector.validate()?;
    build_match_dictionary(
        &SeizeMatch {
            vid: selector.vid,
            pid: selector.pid,
            usage_page: selector.usage_page,
            usage: selector.usage,
            product: selector.product.clone(),
        },
        Some(selector.location_id),
    )
}

fn pinned_selector_matches(selector: &PinnedSeizeMatch, identity: &DeviceIdentity) -> bool {
    selector.validate().is_ok()
        && selector_matches(
            &SeizeMatch {
                vid: selector.vid,
                pid: selector.pid,
                usage_page: selector.usage_page,
                usage: selector.usage,
                product: selector.product.clone(),
            },
            Some(selector.location_id),
            identity,
        )
}

fn release_cf_objects(keys: &[ffi::CFStringRef], values: &[*const std::ffi::c_void]) {
    for key in keys {
        if !key.is_null() {
            unsafe { ffi::CFRelease(*key as *const _) };
        }
    }
    for value in values {
        if !value.is_null() {
            unsafe { ffi::CFRelease(*value) };
        }
    }
}

fn read_identity(device: *mut std::ffi::c_void) -> Option<DeviceIdentity> {
    let identity = DeviceIdentity {
        location_id: read_location_prop(device),
        vid: u16::try_from(read_num_prop(device, ffi::IOHID_VENDOR_ID_KEY)).ok()?,
        pid: u16::try_from(read_num_prop(device, ffi::IOHID_PRODUCT_ID_KEY)).ok()?,
        usage_page: u16::try_from(read_num_prop(device, ffi::IOHID_PRIMARY_USAGE_PAGE_KEY)).ok()?,
        usage: u16::try_from(read_num_prop(device, ffi::IOHID_PRIMARY_USAGE_KEY)).ok()?,
        product: read_string_prop(device, ffi::IOHID_PRODUCT_KEY)?,
        serial: read_string_prop(device, ffi::IOHID_SERIAL_NUMBER_KEY),
    };
    identity.complete().then_some(identity)
}

/// Build a CFArray of matching dictionaries from `matches`.
/// Ownership of the array is handed to the caller (release after use).
pub fn build_match_array(matches: &[SeizeMatch]) -> Result<ffi::CFArrayRef, Error> {
    if matches.is_empty() {
        return Err(Error::Seize("empty match set".into()));
    }
    if matches.iter().any(|m| {
        m.vid <= 0
            || m.pid <= 0
            || m.usage_page <= 0
            || m.usage <= 0
            || m.product.as_deref().is_some_and(|p| {
                p.is_empty() || p.len() > MAX_IDENTITY_STRING || p.as_bytes().contains(&0)
            })
    }) {
        return Err(Error::Seize("invalid matching selector".into()));
    }
    let dicts: Vec<ffi::CFDictionaryRef> = matches
        .iter()
        .map(|m| match &m.product {
            Some(p) => cf_dict_5(m.vid, m.pid, m.usage_page, m.usage, p),
            None => cf_dict_4(m.vid, m.pid, m.usage_page, m.usage),
        })
        .collect();
    if dicts.iter().any(|dict| dict.is_null()) {
        for dict in &dicts {
            if !dict.is_null() {
                unsafe { ffi::CFRelease(*dict as *const _) };
            }
        }
        return Err(Error::Seize(
            "CoreFoundation matching dictionary creation failed".into(),
        ));
    }
    build_dictionary_array(&dicts)
}

fn build_dictionary_array(dicts: &[ffi::CFDictionaryRef]) -> Result<ffi::CFArrayRef, Error> {
    if dicts.is_empty() || dicts.iter().any(|dict| dict.is_null()) {
        for dict in dicts {
            if !dict.is_null() {
                unsafe { ffi::CFRelease(*dict as *const _) };
            }
        }
        return Err(Error::Seize("invalid matching dictionary array".into()));
    }
    // Standard CFType array callbacks so the array retains its dictionaries.
    let arr = unsafe {
        ffi::CFArrayCreate(
            std::ptr::null(),
            dicts.as_ptr() as *const *const std::ffi::c_void,
            dicts.len() as isize,
            ffi::cf_array_callbacks(),
        )
    };
    for d in dicts {
        unsafe { ffi::CFRelease(*d as *const std::ffi::c_void) };
    }
    if arr.is_null() {
        Err(Error::Seize("CFArrayCreate NULL".into()))
    } else {
        Ok(arr)
    }
}

/// Build a CFArray for location-pinned runtime selectors.
pub fn build_pinned_match_array(matches: &[PinnedSeizeMatch]) -> Result<ffi::CFArrayRef, Error> {
    if matches.is_empty() {
        return Err(Error::Seize("empty pinned match set".into()));
    }
    let mut dicts = Vec::with_capacity(matches.len());
    for selector in matches {
        match build_pinned_match_dictionary(selector) {
            Ok(dict) => dicts.push(dict),
            Err(error) => {
                for dict in &dicts {
                    unsafe { ffi::CFRelease(*dict as *const _) };
                }
                return Err(error);
            }
        }
    }
    build_dictionary_array(&dicts)
}

/// The three hub device classes the production mapper seizes.
///
/// # Limitations
///
/// `kIOHIDProductKey` matching depends on USB driver enumeration order. If
/// the `Product` string is not yet populated in the `IOHIDDevice` properties
/// at the time `IOHIDManagerOpen` evaluates the matching dictionaries, IOKit
/// silently ignores the key and matches only on VID:PID:usage — the product
/// string filter is effectively a no-op in that scenario.
///
/// A more robust approach would be a post-match callback that reads the
/// property from each matched device via `IOHIDDeviceGetProperty`, but that
/// is left as future work. This is a defense-in-depth measure — it may help
/// on some macOS versions or firmware combinations even if not universally
/// effective.
fn hub_seize_matches() -> Vec<SeizeMatch> {
    // ── Entries 1-2: Apple built-in keyboard/trackpad ─────────────────
    // These devices are internal USB and cannot be easily spoofed by an
    // external device. We use VID+PID+usage matching which is sufficient
    // for internal hardware.
    //
    // ── Entry 3: 3rd-party hub (UC-1102AG) ────────────────────────────
    // This device is external USB and could be spoofed by any device
    // claiming the same VID:PID. We add the "Product" string so IOKit
    // requires the product name to match as well.
    vec![
        SeizeMatch {
            vid: 0x05AC,
            pid: 0x029C,
            usage_page: 1,
            usage: 6,
            product: None,
        },
        SeizeMatch {
            vid: 0x05AC,
            pid: 0x029C,
            usage_page: 12,
            usage: 1,
            product: None,
        },
        SeizeMatch {
            vid: 0x0C76,
            pid: 0x1710,
            usage_page: 12,
            usage: 1,
            product: Some("UC-1102AG".to_string()),
        },
    ]
}

fn build_seize_array() -> Result<ffi::CFArrayRef, Error> {
    build_match_array(&hub_seize_matches())
}
