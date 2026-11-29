//! Diagnostic probe (two-phase, mode auto-detected from euid): does a
//! successfully-seized IOHIDManager actually DELIVER the hub's keyboard
//! interface, or only the consumer (media/knob) one?
//!
//! Domain context that makes this probe necessary (from the maintainer):
//! running `IOHIDManagerOpen(kIOHIDOptionsTypeSeizeDevice)` unprivileged can
//! return SUCCESS while the hub's letter-key interface stays silently dead —
//! media keys and knob rotation are still captured. A return code alone is
//! therefore a POTENTIAL FALSE SUCCESS: the verdict comes from comparing the
//! per-usage-page delivery counts (0x07 keyboard vs 0x0C consumer) actually
//! delivered in the two runs, not from the rc.
//!
//! Protocol (identical code path, only the phase label differs):
//!   Fase A — run as regular user  → banner "MODE: NON-ROOT"
//!   Fase B — run with sudo        → banner "MODE: ROOT"
//! Each phase:
//!   1. Passive open (options=0) with the hub-restricted matching → list the
//!      devices that a seize would take, and warn about Built-In matches.
//!   2. open(kIOHIDOptionsTypeSeizeDevice) → print the exact IOReturn
//!      (hex + symbolic name).
//!   3. If the open succeeded: 15 s live window — the user presses LETTER
//!      KEYS, TURNS THE KNOB and presses MEDIA KEYS on the hub. An
//!      input-VALUE callback counts delivered events per usage page
//!      (0x07 keyboard / 0x0C consumer / other); a countdown prints every 5 s.
//!   4. IOHIDManagerClose + release via the Drop guard — on every path,
//!      including panic (profiles pin panic = "unwind"), so no zombie seize.
//!   5. Riepilogo: open rc, per-page counts, one-line
//!      "KEYBOARD DELIVERY: YES/NO" interpretation (preliminary only).
//!
//! Usage — run BOTH phases with the hub connected, then compare:
//!     cargo build --example seize_probe
//!     ./target/debug/examples/seize_probe            # Fase A (NON-ROOT)
//!     sudo ./target/debug/examples/seize_probe       # Fase B (ROOT)
//!
//! Smoke / non-interactive runs: set SEIZE_PROBE_WINDOW_SECS=N (<15) to
//! shorten the live window (e.g. SEIZE_PROBE_WINDOW_SECS=1 for CI checks).
//!
//! Headless spike mode (LaunchDaemon, no terminal):
//!     seize_probe --daemon-spike [--duration N] [--log-path P]
//! Skips the interactive two-phase flow: passive listing resolved to TOFU
//! properties, then a single SEIZE window writing per-usage-page counts to
//! the log file every 5 s and at the end (default /tmp/hagibis-seize-spike.log,
//! default duration 20 s). Guaranteed release via the same ManagerGuard.
//!
//! Safety contract (do not weaken):
//!   * The matching dictionaries are hardcoded to the hub device classes
//!     (Apple 0x05AC:0x029C usage 1:6 + consumer 12:1, and 0x0C76:0x1710
//!     consumer 12:1 with Product "UC-1102AG") — mirroring
//!     build_seize_array() in src/backend/macos/seize.rs. Generic
//!     keyboards/mice can never match. These are exactly the classes the
//!     production mapper seizes, so on a matched device that carries
//!     Built-In=true (e.g. a MacBook internal keyboard enumerating as
//!     0x05AC:0x029C) the probe LOUDLY WARNS but still proceeds — the window
//!     is time-boxed and the release is guaranteed on all paths.
//!   * Total runtime per phase ≈ open + ≤15 s window.
//!
//! This file is an intentionally self-contained probe (its own mini-FFI and
//! CF helpers) so that `src/**` needs zero changes.

#![allow(non_snake_case)]

#[cfg(target_os = "macos")]
mod macos_probe {
use std::ffi::CString;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hagibis_hub_mapper::backend::macos::ffi;

// ── Extra bindings ───────────────────────────────────────────────────────────
// Minimal set not exposed by src/backend/macos/ffi.rs. All are public symbols
// exported by IOKit / CoreGraphics / libSystem.

unsafe extern "C" {
    fn geteuid() -> u32;
    fn getuid() -> u32;
    // TCC preflights. PostEvent ⇔ Accessibility, ListenEvent ⇔ Input
    // Monitoring. Non-blocking queries (they never trigger a system prompt).
    fn CGPreflightPostEventAccess() -> bool;
    fn CGPreflightListenEventAccess() -> bool;
    fn CGPreflightScreenCaptureAccess() -> bool;
    // IOKit's own view of the same gate, 10.15+. IOHIDRequestType:
    // PostEvent = 0, ListenEvent = 1. IOHIDAccessType:
    // Granted = 0, Denied = 1, Unknown = 2.
    fn IOHIDCheckAccess(requestType: u32) -> u32;
    // Enumeration of matched devices. NOTE (empirical, macOS 26.6): the
    // obvious IOHIDManagerCopyDevices route was tried first — its returned
    // CFArray aborts with a foreign CF exception on CFArrayGetValueAtIndex,
    // which Rust cannot catch. The matching callback hands out the device
    // refs directly and is the path production (seize.rs) effectively uses.
    // Removal already exists in ffi:: (IOHIDManagerRegisterDeviceRemoval
    // Callback); matching must be declared here.
    fn IOHIDManagerRegisterDeviceMatchingCallback(
        manager: ffi::IOHIDManagerRef,
        callback: ffi::IOHIDDeviceCallback,
        context: *mut std::ffi::c_void,
    );
    fn IOHIDDeviceGetProperty(
        device: *mut std::ffi::c_void,
        key: ffi::CFStringRef,
    ) -> *const std::ffi::c_void;
    // Input VALUE callback: fires per decoded HID element occurrence, which
    // is what lets us attribute delivery to a usage page.
    fn IOHIDManagerRegisterInputValueCallback(
        manager: ffi::IOHIDManagerRef,
        callback: IOHIDValueCallback,
        context: *mut std::ffi::c_void,
    );
    fn IOHIDValueGetElement(value: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    fn IOHIDElementGetUsagePage(element: *mut std::ffi::c_void) -> u32;
    // Correct 2-arg signature (IOHIDManagerRef, IOOptionBits). The ffi.rs
    // production binding declares only one parameter; the probe locks the
    // release path to options = kIOHIDOptionsTypeNone explicitly.
    fn IOHIDManagerClose(manager: ffi::IOHIDManagerRef, options: u32) -> i32;
    fn CFGetTypeID(cf: *const std::ffi::c_void) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    // CFData: some devices expose SerialNumber / LocationID as CFData instead
    // of CFString / CFNumber — needed so the TOFU check never reads a wrong
    // type as "<none>".
    fn CFDataGetTypeID() -> usize;
    fn CFDataGetLength(d: *const std::ffi::c_void) -> isize;
    fn CFDataGetBytePtr(d: *const std::ffi::c_void) -> *const u8;
    fn CFStringGetCString(
        s: ffi::CFStringRef,
        buf: *mut std::ffi::c_char,
        maxLen: isize,
        encoding: u32,
    ) -> u8;
    fn CFBooleanGetValue(b: *const std::ffi::c_void) -> u8;
    fn CFNumberGetValue(
        num: *const std::ffi::c_void,
        numberType: i32,
        valuePtr: *mut std::ffi::c_void,
    ) -> u8;
}

type IOHIDValueCallback = unsafe extern "C" fn(
    context: *mut std::ffi::c_void,
    result: i32,
    sender: *mut std::ffi::c_void,
    value: *mut std::ffi::c_void,
);

const KRET_LABELS: &[(u32, &str)] = &[
    (0x00000000, "kIOReturnSuccess"),
    (0xE00002BC, "kIOReturnError"),
    (0xE00002C0, "kIOReturnNoDevice"),
    (0xE00002C1, "kIOReturnNotPrivileged"), // real UID/root gate (historical non-root result) → privileged helper needed
    (0xE00002C2, "kIOReturnBadArgument"),
    (0xE00002C5, "kIOReturnExclusiveAccess"), // another process already holds the hub
    (0xE00002CD, "kIOReturnNotOpen"),
    (0xE00002D6, "kIOReturnTimeout"),
    (0xE00002E2, "kIOReturnNotPermitted"), // TCC gate → grant Input Monitoring, re-run
];

fn kret(ret: i32) -> String {
    let u = ret as u32;
    let label = KRET_LABELS
        .iter()
        .find(|(v, _)| *v == u)
        .map(|(_, l)| (*l).to_string())
        .unwrap_or_else(|| "unknown".to_string());
    format!("0x{:08X} ({})", u, label)
}

fn access_label(v: u32) -> &'static str {
    match v {
        0 => "Granted",
        1 => "Denied",
        2 => "Unknown",
        _ => "Invalid",
    }
}

// ── CF helpers (mirror of the private ones in seize.rs) ─────────────────────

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

fn cf_dict(entries: &[(&str, i32)]) -> ffi::CFDictionaryRef {
    let keys: Vec<ffi::CFStringRef> = entries.iter().map(|(k, _)| cf_string(k)).collect();
    let vals: Vec<ffi::CFNumberRef> = entries.iter().map(|(_, v)| cf_number(*v)).collect();
    let key_ptrs: Vec<*const std::ffi::c_void> = keys.iter().map(|p| *p as *const _).collect();
    let val_ptrs: Vec<*const std::ffi::c_void> = vals.iter().map(|p| *p as *const _).collect();
    let d = unsafe {
        ffi::CFDictionaryCreate(
            std::ptr::null(),
            key_ptrs.as_ptr(),
            val_ptrs.as_ptr(),
            entries.len() as isize,
            ffi::cf_dictionary_key_callbacks(),
            ffi::cf_dictionary_value_callbacks(),
        )
    };
    for p in keys.iter().chain(vals.iter()) {
        unsafe { ffi::CFRelease(*p as *const std::ffi::c_void) };
    }
    d
}

// ── Hub matching dictionaries (same 3 dicts as production seize.rs) ─────────

fn hub_array() -> ffi::CFArrayRef {
    let dicts: Vec<ffi::CFDictionaryRef> = vec![
        cf_dict(&[
            ("VendorID", 0x05AC),
            ("ProductID", 0x029C),
            ("PrimaryUsagePage", 1),
            ("PrimaryUsage", 6),
        ]),
        cf_dict(&[
            ("VendorID", 0x05AC),
            ("ProductID", 0x029C),
            ("PrimaryUsagePage", 12),
            ("PrimaryUsage", 1),
        ]),
        {
            // Product key needs a CFString value → build by hand (cf_dict
            // above is numeric-only). Same pattern as cf_dict_5 in seize.rs.
            let keys: Vec<*const std::ffi::c_void> = [
                "VendorID",
                "ProductID",
                "PrimaryUsagePage",
                "PrimaryUsage",
                "Product",
            ]
            .iter()
            .map(|k| cf_string(k) as *const std::ffi::c_void)
            .collect();
            let vid = cf_number(0x0C76) as *const std::ffi::c_void;
            let pid = cf_number(0x1710) as *const std::ffi::c_void;
            let up = cf_number(12) as *const std::ffi::c_void;
            let u = cf_number(1) as *const std::ffi::c_void;
            let product = cf_string("UC-1102AG") as *const std::ffi::c_void;
            let vals: Vec<*const std::ffi::c_void> = vec![vid, pid, up, u, product];
            let d = unsafe {
                ffi::CFDictionaryCreate(
                    std::ptr::null(),
                    keys.as_ptr(),
                    vals.as_ptr(),
                    5,
                    ffi::cf_dictionary_key_callbacks(),
                    ffi::cf_dictionary_value_callbacks(),
                )
            };
            for p in keys.iter().chain(vals.iter()) {
                unsafe { ffi::CFRelease(*p) };
            }
            d
        },
    ];
    let arr = unsafe {
        ffi::CFArrayCreate(
            std::ptr::null(),
            dicts.as_ptr() as *const *const std::ffi::c_void,
            dicts.len() as isize,
            ffi::cf_array_callbacks(),
        )
    };
    for d in dicts {
        unsafe { ffi::CFRelease(d as *const std::ffi::c_void) };
    }
    arr
}

// ── Device listing ──────────────────────────────────────────────────────────

struct DevInfo {
    product: Option<String>,
    vid: Option<i64>,
    pid: Option<i64>,
    usage: Option<(i64, i64)>,
    builtin: bool,
    transport: Option<String>,
    serial: Option<String>,
    location_id: Option<u64>,
}

fn read_string_prop(dev: *mut std::ffi::c_void, key: &str) -> Option<String> {
    let k = cf_string(key);
    let v = unsafe { IOHIDDeviceGetProperty(dev, k) };
    unsafe { ffi::CFRelease(k as *const std::ffi::c_void) };
    if v.is_null() {
        return None;
    }
    if unsafe { CFGetTypeID(v) } == unsafe { CFStringGetTypeID() } {
        let mut buf = [0i8; 256];
        let ok = unsafe {
            CFStringGetCString(
                v as ffi::CFStringRef,
                buf.as_mut_ptr() as *mut std::ffi::c_char,
                256,
                ffi::CF_STRING_ENCODING_UTF8,
            )
        };
        if ok != 0 {
            let c = CString::from_vec_with_nul(
                buf.iter()
                    .position(|b| *b == 0)
                    .map(|i| buf[..=i].iter().map(|b| *b as u8).collect())?,
            )
            .ok()?;
            return c.into_string().ok();
        }
    }
    None
}

fn read_number_prop(dev: *mut std::ffi::c_void, key: &str) -> Option<i64> {
    let k = cf_string(key);
    let v = unsafe { IOHIDDeviceGetProperty(dev, k) };
    unsafe { ffi::CFRelease(k as *const std::ffi::c_void) };
    if v.is_null() || unsafe { CFGetTypeID(v) } != unsafe { CFNumberGetTypeID() } {
        return None;
    }
    let mut out: i32 = 0;
    let ok = unsafe {
        CFNumberGetValue(
            v,
            3, /* kCFNumberSInt32Type */
            &mut out as *mut i32 as *mut _,
        )
    };
    (ok != 0).then(|| out as i64)
}

fn read_bool_prop(dev: *mut std::ffi::c_void, key: &str) -> bool {
    let k = cf_string(key);
    let v = unsafe { IOHIDDeviceGetProperty(dev, k) };
    unsafe { ffi::CFRelease(k as *const std::ffi::c_void) };
    if v.is_null() || unsafe { CFGetTypeID(v) } != unsafe { CFBooleanGetTypeID() } {
        return false;
    }
    let b = unsafe { CFBooleanGetValue(v) };
    b != 0
}

// ── TOFU property typing helpers ────────────────────────────────────────────

fn copy_prop(dev: *mut std::ffi::c_void, key: &str) -> *const std::ffi::c_void {
    let k = cf_string(key);
    let v = unsafe { IOHIDDeviceGetProperty(dev, k) };
    unsafe { ffi::CFRelease(k as *const std::ffi::c_void) };
    v
}

fn data_bytes(v: *const std::ffi::c_void) -> Vec<u8> {
    let n = unsafe { CFDataGetLength(v) };
    if n <= 0 {
        return Vec::new();
    }
    let p = unsafe { CFDataGetBytePtr(v) };
    if p.is_null() {
        return Vec::new();
    }
    unsafe { std::slice::from_raw_parts(p, n as usize) }.to_vec()
}

/// kIOHIDSerialNumberKey: CFString normally, CFData on some devices/OSes.
fn read_serial_prop(dev: *mut std::ffi::c_void, key: &str) -> Option<String> {
    if let Some(s) = read_string_prop(dev, key) {
        return Some(s);
    }
    let v = copy_prop(dev, key);
    if v.is_null() || unsafe { CFGetTypeID(v) } != unsafe { CFDataGetTypeID() } {
        return None;
    }
    let bytes = data_bytes(v);
    if bytes.is_empty() {
        return None;
    }
    match String::from_utf8(bytes.clone()) {
        Ok(s) => Some(s),
        Err(_) => Some(format!(
            "<bytes:{}>",
            bytes
                .iter()
                .take(24)
                .map(|b| format!("{b:02X}"))
                .collect::<String>()
        )),
    }
}

/// kIOHIDLocationIDKey: CFNumber normally, CFData (LE int) on some devices.
fn read_location_prop(dev: *mut std::ffi::c_void, key: &str) -> Option<u64> {
    if let Some(n) = read_number_prop(dev, key) {
        return Some(n as u64);
    }
    let v = copy_prop(dev, key);
    if v.is_null() || unsafe { CFGetTypeID(v) } != unsafe { CFDataGetTypeID() } {
        return None;
    }
    let b = data_bytes(v);
    let mut acc: u64 = 0;
    for (i, byte) in b.iter().take(8).enumerate() {
        acc |= (*byte as u64) << (8 * i);
    }
    (!b.is_empty()).then_some(acc)
}

// Matched-device sink fed by the device-MATCHING callback (see binding note).
// Single-threaded (run-loop) use only; Mutex only because statics need it.
static MATCHED: std::sync::Mutex<Vec<DevInfo>> = std::sync::Mutex::new(Vec::new());

unsafe extern "C" fn record_matching_device(
    _ctx: *mut std::ffi::c_void,
    _result: i32,
    _sender: *mut std::ffi::c_void,
    device: *mut std::ffi::c_void,
) {
    if device.is_null() {
        return;
    }
    let vid = read_number_prop(device, "VendorID");
    let pid = read_number_prop(device, "ProductID");
    let up = read_number_prop(device, "PrimaryUsagePage");
    let u = read_number_prop(device, "PrimaryUsage");
    let info = DevInfo {
        product: read_string_prop(device, "Product"),
        vid,
        pid,
        usage: up.and_then(|p| u.map(|q| (p, q))),
        builtin: read_bool_prop(device, "Built-In"),
        transport: read_string_prop(device, "Transport"),
        serial: read_serial_prop(device, "SerialNumber"),
        location_id: read_location_prop(device, "LocationID"),
    };
    MATCHED.lock().unwrap_or_else(|e| e.into_inner()).push(info);
}

fn fmt_device(d: &DevInfo) -> String {
    format!(
        "  product={:24} vid=0x{:04X} pid=0x{:04X} usage={:?} built_in={} transport={:?}",
        format!("{:?}", d.product.clone().unwrap_or_default()),
        d.vid.unwrap_or(-1) as u32,
        d.pid.unwrap_or(-1) as u32,
        d.usage,
        d.builtin,
        d.transport.clone().unwrap_or_default(),
    )
}

fn print_device(d: &DevInfo, prefix: &str) {
    println!("{prefix}{}", fmt_device(d));
}

/// TOFU-relevant IOKit properties (kIOHIDSerialNumberKey, kIOHIDLocationIDKey,
/// kIOHIDProductKey, kIOHIDTransportKey); absent keys print as "<none>".
fn fmt_tofu(d: &DevInfo) -> Vec<String> {
    let serial = d.serial.clone().unwrap_or_else(|| "<none>".into());
    let location = match d.location_id {
        Some(v) => format!("0x{v:08X} ({v})"),
        None => "<none>".into(),
    };
    let product = d.product.clone().unwrap_or_else(|| "<none>".into());
    let transport = d.transport.clone().unwrap_or_else(|| "<none>".into());
    vec![
        format!("  TOFU: SerialNumber=\"{serial}\" · LocationID={location} · Product={product:?} · Transport={transport}"),
        "  TOFU nota: Product è una stringa fornita/modificabile dal device → da considerare INAFFIDABILE come chiave primaria del TOFU (usarla solo come fallback/display).".to_string(),
        "  TOFU nota: SerialNumber e LocationID arrivano dall'enumeration IOKit/HID (non dal nostro matching): il probe ne valida solo leggibilità e risoluzione rispetto al VID/PID del matching.".to_string(),
    ]
}

fn print_tofu(d: &DevInfo, prefix: &str) {
    for l in fmt_tofu(d) {
        println!("{prefix}{l}");
    }
}

// ── Manager lifetime guard: closes + releases even on panic ─────────────────

struct ManagerGuard {
    mgr: ffi::IOHIDManagerRef,
    scheduled: bool,
}

impl ManagerGuard {
    /// Create + schedule on the current run loop. `matching = Some(arr)` →
    /// SetDeviceMatchingMultiple before returning (order matches seize.rs:
    /// schedule, set matching, then the caller opens).
    fn new(matching: Option<ffi::CFArrayRef>) -> Self {
        let mgr = unsafe { ffi::IOHIDManagerCreate(std::ptr::null(), 0) };
        assert!(!mgr.is_null(), "IOHIDManagerCreate NULL");
        let rl = unsafe { ffi::CFRunLoopGetCurrent() };
        let mode = ffi::cf_run_loop_default_mode();
        unsafe { ffi::IOHIDManagerScheduleWithRunLoop(mgr, rl, mode) };
        if let Some(arr) = matching {
            unsafe { ffi::IOHIDManagerSetDeviceMatchingMultiple(mgr, arr) };
        }
        Self {
            mgr,
            scheduled: true,
        }
    }
    fn open(&self, options: u32) -> i32 {
        unsafe { ffi::IOHIDManagerOpen(self.mgr, options) }
    }
    /// Pump the current run loop for the given duration so that device
    /// attach / input-value callbacks fire.
    fn pump(&self, secs: f64) {
        let mode = ffi::cf_run_loop_default_mode();
        unsafe { ffi::CFRunLoopRunInMode(mode, secs, 1) };
    }
}

impl Drop for ManagerGuard {
    fn drop(&mut self) {
        if !self.mgr.is_null() {
            let rl = unsafe { ffi::CFRunLoopGetCurrent() };
            let mode = ffi::cf_run_loop_default_mode();
            unsafe {
                if self.scheduled {
                    ffi::IOHIDManagerUnscheduleFromRunLoop(self.mgr, rl, mode);
                }
                // options = kIOHIDOptionsTypeNone → releases the seize too.
                IOHIDManagerClose(self.mgr, 0);
                ffi::CFRelease(self.mgr as *const std::ffi::c_void);
            }
            self.mgr = std::ptr::null_mut();
        }
    }
}

// ── Per-usage-page delivery counters (input-value callback sink) ────────────

static PAGE_KBD: AtomicUsize = AtomicUsize::new(0); // usage page 0x07 keyboard
static PAGE_CONSUMER: AtomicUsize = AtomicUsize::new(0); // usage page 0x0C media/knob
static PAGE_OTHER: AtomicUsize = AtomicUsize::new(0);
static SAMPLES_SHOWN: AtomicUsize = AtomicUsize::new(0);

fn reset_counters() {
    PAGE_KBD.store(0, Ordering::SeqCst);
    PAGE_CONSUMER.store(0, Ordering::SeqCst);
    PAGE_OTHER.store(0, Ordering::SeqCst);
    SAMPLES_SHOWN.store(0, Ordering::SeqCst);
}

unsafe extern "C" fn count_value(
    _ctx: *mut std::ffi::c_void,
    _result: i32,
    _sender: *mut std::ffi::c_void,
    value: *mut std::ffi::c_void,
) {
    if value.is_null() {
        return;
    }
    let el = unsafe { IOHIDValueGetElement(value) };
    if el.is_null() {
        return;
    }
    let label = match unsafe { IOHIDElementGetUsagePage(el) } {
        0x07 => {
            PAGE_KBD.fetch_add(1, Ordering::Relaxed);
            "keyboard (page 0x07)"
        }
        0x0C => {
            PAGE_CONSUMER.fetch_add(1, Ordering::Relaxed);
            "consumer (page 0x0C)"
        }
        _ => {
            PAGE_OTHER.fetch_add(1, Ordering::Relaxed);
            "altro"
        }
    };
    // First handful of events are echoed live so the user sees the loop working.
    if SAMPLES_SHOWN.fetch_add(1, Ordering::Relaxed) < 5 {
        println!("   [evento] consegnato → {label}");
    }
}

// ── The time-boxed live window ──────────────────────────────────────────────

fn live_window(m: &ManagerGuard, secs: u64) {
    if secs == 0 {
        return;
    }
    println!();
    println!("   ┌─────────────────────────────────────────────────────────────┐");
    println!("   │  PREMI TASTI LETTERE, RUOTA IL KNOB E PREMI TASTI MEDIA    │");
    println!("   │  sull'hub per {secs:>2} secondi                            │");
    println!("   └─────────────────────────────────────────────────────────────┘");
    println!("   (hub trattenuto in seize: durante la finestra l'hub NON controlla il");
    println!("    sistema — normale. Il rilascio è garantito allo scadere dei {secs} s.)");
    let t0 = Instant::now();
    let window = Duration::from_secs(secs);
    let mut last_mark: u64 = 0;
    while t0.elapsed() < window {
        m.pump(0.25);
        let el = t0.elapsed().as_secs();
        let mark = el / 5;
        if mark > last_mark {
            last_mark = mark;
            let rem = window.as_secs().saturating_sub(el);
            println!("   ⏳ {el} s trascorsi · {rem} s rimanenti — continua a premere/ruotare");
        }
    }
    println!("   ⏳ finestra terminata.");
}

// ── One probe phase (used verbatim for NON-ROOT and ROOT) ───────────────────

struct PhaseResult {
    ret_passive: i32,
    matched: usize,
    ret_seize: i32,
    kbd: usize,
    consumer: usize,
    other: usize,
}

fn run_phase(mode: &str, window_secs: u64) -> PhaseResult {
    // ── 1) Passive listing (hub-restricted matching, NO seize) ─────────────
    println!("── [{mode}] 1) listing passivo (matching hub, kIOHIDOptionsTypeNone)");
    let ret_passive;
    let devs;
    {
        let arr = hub_array();
        let m = ManagerGuard::new(Some(arr));
        unsafe { ffi::CFRelease(arr as *const std::ffi::c_void) }; // IOKit copied the criteria
        unsafe {
            IOHIDManagerRegisterDeviceMatchingCallback(
                m.mgr,
                record_matching_device,
                std::ptr::null_mut(),
            )
        };
        ret_passive = m.open(0);
        println!("    IOHIDManagerOpen(options=0)   → {}", kret(ret_passive));
        m.pump(0.6);
        devs = std::mem::take(&mut *MATCHED.lock().unwrap_or_else(|e| e.into_inner()));
        if devs.is_empty() {
            println!(
                "    dispositivi corrispondenti: 0  → hub NON presente/spegnato (o open fallito)"
            );
        } else {
            for d in &devs {
                print_device(d, "    matched");
                print_tofu(d, "            ");
            }
            let builtin = devs.iter().filter(|d| d.builtin).count();
            if builtin > 0 {
                println!(
                    "    ⚠ ATTENZIONE: {builtin} dispositivo(i) nel matching set è Built-In (es. tastiera"
                );
                println!(
                    "      interna di un MacBook enumerata come 0x05AC:0x029C). Durante la finestra"
                );
                println!(
                    "      anche quel dispositivo restà muto; il rilascio è garantito a scadenza."
                );
            }
        }
    }
    // ── 2) Seize open ───────────────────────────────────────────────────────
    println!("── [{mode}] 2) open con kIOHIDOptionsTypeSeizeDevice (matching hub invariato)");
    let ret_seize;
    reset_counters();
    {
        let arr = hub_array();
        let m = ManagerGuard::new(Some(arr));
        unsafe { ffi::CFRelease(arr as *const std::ffi::c_void) };
        unsafe { IOHIDManagerRegisterInputValueCallback(m.mgr, count_value, std::ptr::null_mut()) };
        ret_seize = m.open(ffi::IOHID_OPTIONS_TYPE_SEIZE_DEVICE);
        println!("    IOHIDManagerOpen(SEIZE)       → {}", kret(ret_seize));
        if ret_seize == 0 {
            live_window(&m, window_secs);
        } else {
            println!("    open fallito → finestra di cattura saltata (nessun device trattenuto).");
        }
    } // guard drops → unschedule + IOHIDManagerClose(0) + CFRelease (seize released)
    println!("    [{mode}] manager chiuso e device rilasciato (IOHIDManagerClose).");

    let counts = (
        PAGE_KBD.load(Ordering::SeqCst),
        PAGE_CONSUMER.load(Ordering::SeqCst),
        PAGE_OTHER.load(Ordering::SeqCst),
    );
    PhaseResult {
        ret_passive,
        matched: devs.len(),
        ret_seize,
        kbd: counts.0,
        consumer: counts.1,
        other: counts.2,
    }
}

// ── SPIKE-DAEMON mode: headless seize + file-logged counts (LaunchDaemon) ───

/// Append-only line logger: every line goes to stdout AND to the log file
/// (flushed per line so `cat`/`tail -f` shows progress live). If the log file
/// cannot be opened, the fallback path is returned for a one-time notice.
struct SpikeLog {
    file: Option<std::fs::File>,
}

impl SpikeLog {
    fn open(path: &str) -> (Self, String) {
        match OpenOptions::new().create(true).append(true).open(path) {
            Ok(f) => (Self { file: Some(f) }, String::new()),
            Err(e) => {
                let msg = format!("[spike] log-path {path} non apribile ({e}) → uso solo stdout");
                (Self { file: None }, msg)
            }
        }
    }
    fn line(&mut self, s: &str) {
        println!("{s}");
        if let Some(f) = self.file.as_mut() {
            let _ = writeln!(f, "{s}");
            let _ = f.flush();
        }
    }
}

fn ts() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}s")
}

/// Headless spike: no interactive window. Passive listing (TOFU props), then
/// ONE open(SEIZE) on the hub-restricted matching; per-usage-page counts are
/// written to --log-path every 5 s and at the end; the run self-limits to
/// --duration seconds and the ManagerGuard guarantees the release.
fn run_daemon_spike(duration: u64, log: &mut SpikeLog) {
    let (uid, euid) = unsafe { (getuid(), geteuid()) };
    let mode = if euid == 0 { "ROOT" } else { "NON-ROOT" };
    log.line(&format!("════ dev.hagibis.seize-spike ── epoch={} mode={mode} uid={uid} euid={euid} pid={} duration={duration}s", ts(), std::process::id()));
    if let Ok(out) = std::process::Command::new("sw_vers").output() {
        let v = String::from_utf8_lossy(&out.stdout).replace('\n', " | ");
        log.line(&format!("[spike] sw_vers: {v}"));
    }
    // TCC evidence: a root system-domain LaunchDaemon should NOT need grants.
    let post = unsafe { CGPreflightPostEventAccess() };
    let listen = unsafe { CGPreflightListenEventAccess() };
    let screen = unsafe { CGPreflightScreenCaptureAccess() };
    let hid_listen = unsafe { IOHIDCheckAccess(1) };
    log.line(&format!("[spike] TCC preflight: Accessibility={post} · InputMonitoring={listen} · IOHIDCheckAccess(ListenEvent)={} · ScreenCapture={screen}", access_label(hid_listen)));

    // ── 1) Passive listing + TOFU resolution ────────────────────────────────
    log.line("[spike] 1) listing passivo (matching hub, options=0)");
    let devs;
    let ret_passive;
    {
        let arr = hub_array();
        let m = ManagerGuard::new(Some(arr));
        unsafe { ffi::CFRelease(arr as *const std::ffi::c_void) };
        unsafe {
            IOHIDManagerRegisterDeviceMatchingCallback(
                m.mgr,
                record_matching_device,
                std::ptr::null_mut(),
            )
        };
        ret_passive = m.open(0);
        log.line(&format!(
            "[spike] IOHIDManagerOpen(options=0) → {}",
            kret(ret_passive)
        ));
        m.pump(0.6);
        devs = std::mem::take(&mut *MATCHED.lock().unwrap_or_else(|e| e.into_inner()));
    }
    if devs.is_empty() {
        log.line("[spike] dispositivi corrispondenti: 0 → hub NON presente/spegnato (verifica connessione)");
    }
    let mut builtin_count = 0usize;
    for d in &devs {
        log.line(&format!("[spike] matched {}", fmt_device(d)).trim_end());
        for l in fmt_tofu(d) {
            log.line(&format!("[spike]{l}"));
        }
        if d.builtin {
            builtin_count += 1;
        }
    }
    if builtin_count > 0 {
        log.line(&format!("[spike] ⚠ {builtin_count} device Built-In nel matching set (finestra time-boxed, rilascio garantito)"));
    }
    let serial_resolved = devs.iter().any(|d| d.serial.is_some());
    let location_resolved = devs.iter().any(|d| d.location_id.is_some());
    log.line(&format!(
        "[spike] TOFU: serial risolto={} · location risolto={}",
        serial_resolved, location_resolved
    ));

    // ── 2) Seize + counted window (file-logged, headless) ───────────────────
    log.line("[spike] 2) IOHIDManagerOpen(SEIZE) + finestra conteggi");
    reset_counters();
    {
        let arr = hub_array();
        let m = ManagerGuard::new(Some(arr));
        unsafe { ffi::CFRelease(arr as *const std::ffi::c_void) };
        unsafe { IOHIDManagerRegisterInputValueCallback(m.mgr, count_value, std::ptr::null_mut()) };
        let ret_seize = m.open(ffi::IOHID_OPTIONS_TYPE_SEIZE_DEVICE);
        log.line(&format!("[spike] open(SEIZE) → {}", kret(ret_seize)));
        if ret_seize != 0 {
            log.line("[spike] open fallito → nessuna consegna (vedi codici in KRET_LABELS).");
        } else {
            log.line("[spike] PREMI I TASTI DELL'HUB ORA (lettere, knob, media)");
            let t0 = Instant::now();
            let window = Duration::from_secs(duration);
            let mut last_mark: u64 = 0;
            while t0.elapsed() < window {
                m.pump(0.25);
                let el = t0.elapsed().as_secs();
                let mark = el / 5;
                if mark > last_mark {
                    last_mark = mark;
                    let (k, c, o) = (
                        PAGE_KBD.load(Ordering::SeqCst),
                        PAGE_CONSUMER.load(Ordering::SeqCst),
                        PAGE_OTHER.load(Ordering::SeqCst),
                    );
                    log.line(&format!(
                        "[spike] t={}/{}s · kbd={k} consumer={c} other={o}",
                        el, duration
                    ));
                }
            }
        }
    } // guard Drop → unschedule + Close(0) + release: seize garantito anche qui
    let (k, c, o) = (
        PAGE_KBD.load(Ordering::SeqCst),
        PAGE_CONSUMER.load(Ordering::SeqCst),
        PAGE_OTHER.load(Ordering::SeqCst),
    );
    log.line(&format!(
        "[spike] CHIUSO: manager rilasciato (IOHIDManagerClose) · t={} finale",
        ts()
    ));
    log.line(&format!("[spike] CONTEGGI FINALI: kbd(0x07)={k} · consumer(0x0C)={c} · other={o} · passive_rc={} · TOFU serial={} location={}", kret(ret_passive), serial_resolved, location_resolved));
    log.line(&format!(
        "[spike] VERDETTO-parziale: consegna-chiave={}, hub-presente={}",
        if k > 0 { "SÌ" } else { "NO" },
        if !devs.is_empty() { "SÌ" } else { "NO" }
    ));
}

// ── Main ────────────────────────────────────────────────────────────────────

const DEFAULT_WINDOW_SECS: u64 = 15;

fn window_secs_from_env() -> u64 {
    let raw = std::env::var("SEIZE_PROBE_WINDOW_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(DEFAULT_WINDOW_SECS);
    if raw > 60 {
        println!("[window] SEIZE_PROBE_WINDOW_SECS={raw} limitato a 60 s");
        return 60;
    }
    if raw != DEFAULT_WINDOW_SECS {
        println!(
            "[window] finestra live {raw} s (override SEIZE_PROBE_WINDOW_SECS, default {DEFAULT_WINDOW_SECS})"
        );
    }
    raw
}

pub fn main() {
    let started = Instant::now();

    // ── SPIKE-DAEMON mode (headless, launched by LaunchDaemon) ─────────────
    let argv: Vec<String> = std::env::args().collect();
    if argv.iter().any(|a| a == "--daemon-spike") {
        let mut duration: u64 = 20; // default per plan (20 s)
        let mut log_path = "/tmp/hagibis-seize-spike.log".to_string();
        let mut i = 0;
        while i + 1 < argv.len() {
            match argv[i].as_str() {
                "--duration" => duration = argv[i + 1].parse().unwrap_or(20).clamp(1, 600),
                "--log-path" => log_path = argv[i + 1].clone(),
                _ => {}
            }
            i += 1;
        }
        let (mut log, warn) = SpikeLog::open(&log_path);
        if !warn.is_empty() {
            log.line(&warn);
        }
        run_daemon_spike(duration, &mut log);
        return;
    }

    let (uid, euid) = unsafe { (getuid(), geteuid()) };
    let mode = if euid == 0 { "ROOT" } else { "NON-ROOT" };
    println!("════════ seize_probe — consegna HID per usage page sotto seize ════════");
    println!("MODE: {mode}");
    let window_secs = window_secs_from_env();

    // ── [0] Environment / TCC context ─────────────────────────────────────
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    println!(
        "── [0] contesto: uid={uid} euid={euid} arch={} bin={exe}",
        std::env::consts::ARCH
    );
    if let Ok(out) = std::process::Command::new("sw_vers").output() {
        let v = String::from_utf8_lossy(&out.stdout).replace('\n', " | ");
        println!("    sw_vers: {v}");
    }
    let post = unsafe { CGPreflightPostEventAccess() };
    let listen = unsafe { CGPreflightListenEventAccess() };
    let screen = unsafe { CGPreflightScreenCaptureAccess() };
    let hid_listen = unsafe { IOHIDCheckAccess(1) };
    println!(
        "    TCC: Accessibility={post} · InputMonitoring={listen} (IOHIDCheckAccess(ListenEvent)={}) · ScreenCapture={screen}",
        access_label(hid_listen)
    );
    println!("    (il grant TCC è attribuito al processo responsabile, es. l'app terminale)");

    // ── probe ───────────────────────────────────────────────────────────────
    let r = run_phase(mode, window_secs);
    let total = r.kbd + r.consumer + r.other;

    // ── riepilogo + interpretazione preliminare ────────────────────────────
    println!("══════════════════ RIEPILOGO FASE {mode} ══════════════════");
    println!("    open(SEIZE) rc          : {}", kret(r.ret_seize));
    println!(
        "    hub presente (passive)  : {} / {} device nel matching set (open rc {})",
        if r.matched > 0 { "SÌ" } else { "NO" },
        r.matched,
        kret(r.ret_passive),
    );
    println!("    eventi HID consegnati:");
    println!("        keyboard  (page 0x07) : {}", r.kbd);
    println!("        consumer  (page 0x0C) : {}", r.consumer);
    println!("        other                 : {}", r.other);
    println!("        TOTALE                : {total}");
    let kbd_delivered = r.kbd > 0;
    println!(
        ">>> KEYBOARD DELIVERY: {}",
        if kbd_delivered { "YES" } else { "NO" }
    );
    if mode == "NON-ROOT" {
        if r.ret_seize == 0 && !kbd_delivered {
            println!(
                "    ⚠ rc=0 ma tastiera NON consegnata: possibile FALSO SUCCESSO del solo open"
            );
            println!(
                "      (firma nota: media/knob consegnati = {} eventi consumer, tastiera = 0).",
                r.consumer
            );
        }
        println!("→ Prossimo passo: riesegui con `sudo ./target/debug/examples/seize_probe`");
        println!(
            "  e CONFRONTA le due fasi: il verdetto è nel confronto dei conteggi, non nel rc."
        );
    } else {
        println!("→ Confronta con la fase NON-ROOT: `./target/debug/examples/seize_probe` run #1.");
    }
    println!("── durata {:.1} s", started.elapsed().as_secs_f64());
}
}

#[cfg(target_os = "macos")]
fn main() { macos_probe::main() }

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("seize_probe: macOS-only IOKit diagnostic; nothing to do on this platform");
    std::process::exit(2);
}
