//! Minimal libxpc / SystemConfiguration FFI bindings for the privileged
//! daemon (C API only — no Objective-C shim).
//!
//! Every `xpc_*` symbol lives in libxpc, which macOS re-exports through
//! libSystem, so no `#[link]` attribute is needed (verified against the
//! SDK's `libSystem.tbd`). The only exception is `xpc_resume`: it is a C
//! macro, so we bind the real symbol `xpc_connection_resume` directly.
//!
//! libxpc event handlers are Objective-C blocks, except for `xpc_main`, whose
//! public ABI is a C function pointer.

#![allow(non_camel_case_types)]

use std::ffi::c_void;

pub type xpc_object_t = *mut c_void;
pub type xpc_connection_t = *mut c_void;
#[repr(C)]
pub struct xpc_type_s {
    _private: [u8; 0],
}
pub type xpc_type_t = *const xpc_type_s;
pub type audit_token_t = [u32; 8];

// Canonical libxpc type objects. Pointer comparison is the supported type
// check; type names are diagnostic only.

// ── libxpc (all re-exported by libSystem) ────────────────────────────────────

unsafe extern "C" {
    #[link_name = "_xpc_type_dictionary"]
    static xpc_type_dictionary_object: xpc_type_s;
    #[link_name = "_xpc_type_error"]
    static xpc_type_error_object: xpc_type_s;
    #[link_name = "_xpc_type_string"]
    static xpc_type_string_object: xpc_type_s;
    #[link_name = "_xpc_type_uint64"]
    static xpc_type_uint64_object: xpc_type_s;
    #[link_name = "_xpc_type_data"]
    static xpc_type_data_object: xpc_type_s;
    /// Entry point for a Mach-service daemon: registers with launchd, pumps
    /// the main dispatch queue forever. Never returns.
    pub fn xpc_main(event_handler: unsafe extern "C" fn(xpc_connection_t));

    pub fn xpc_connection_get_euid(connection: xpc_connection_t) -> u32;
    pub fn xpc_connection_get_pid(connection: xpc_connection_t) -> i32;
    pub fn xpc_connection_get_audit_token(connection: xpc_connection_t, token: *mut audit_token_t);
    pub fn xpc_connection_set_event_handler(
        connection: xpc_connection_t,
        event_handler: *const c_void,
    );
    /// Real symbol behind the `xpc_resume` macro.
    pub fn xpc_connection_resume(connection: xpc_object_t);
    pub fn xpc_connection_cancel(connection: xpc_object_t);
    pub fn xpc_connection_send_message(connection: xpc_connection_t, message: xpc_object_t);

    pub fn xpc_dictionary_create(
        keys: *const xpc_object_t,
        values: *const xpc_object_t,
        count: u32,
    ) -> xpc_object_t;
    pub fn xpc_dictionary_set_string(
        dict: xpc_object_t,
        key: *const std::ffi::c_char,
        val: *const std::ffi::c_char,
    );
    pub fn xpc_dictionary_set_uint64(dict: xpc_object_t, key: *const std::ffi::c_char, val: u64);
    pub fn xpc_dictionary_set_data(
        dict: xpc_object_t,
        key: *const std::ffi::c_char,
        val: *const c_void,
        len: usize,
    );
    pub fn xpc_dictionary_get_string(
        dict: xpc_object_t,
        key: *const std::ffi::c_char,
    ) -> *const std::ffi::c_char;
    pub fn xpc_dictionary_get_uint64(dict: xpc_object_t, key: *const std::ffi::c_char) -> u64;
    pub fn xpc_dictionary_get_value(
        dict: xpc_object_t,
        key: *const std::ffi::c_char,
    ) -> xpc_object_t;
    pub fn xpc_dictionary_apply(dict: xpc_object_t, applier: *const c_void) -> bool;
    pub fn xpc_array_create(objects: *const xpc_object_t, count: usize) -> xpc_object_t;
    pub fn xpc_array_append_value(array: xpc_object_t, value: xpc_object_t);
    pub fn xpc_dictionary_set_value(
        dict: xpc_object_t,
        key: *const std::ffi::c_char,
        value: xpc_object_t,
    );
    pub fn xpc_dictionary_get_count(dict: xpc_object_t) -> usize;
    pub fn xpc_string_create(string: *const std::ffi::c_char) -> xpc_object_t;
    /// Length in bytes, NOT counting the terminating NUL. Used to bound
    /// inbound strings before copying them into a Rust allocation.
    pub fn xpc_string_get_length(string: xpc_object_t) -> usize;

    pub fn xpc_get_type(object: xpc_object_t) -> xpc_type_t;
    pub fn xpc_type_get_name(the_type: xpc_type_t) -> *const std::ffi::c_char;

    /// Connection/message reference counting — the daemon's use-after-free
    /// guard for sends that may race a disconnect/cancel.
    pub fn xpc_release(object: xpc_object_t);
    pub fn xpc_retain(object: xpc_object_t);
}

pub const _xpc_type_dictionary: xpc_type_t = unsafe { &xpc_type_dictionary_object };
pub const _xpc_type_error: xpc_type_t = unsafe { &xpc_type_error_object };
pub const _xpc_type_string: xpc_type_t = unsafe { &xpc_type_string_object };
pub const _xpc_type_uint64: xpc_type_t = unsafe { &xpc_type_uint64_object };
pub const _xpc_type_data: xpc_type_t = unsafe { &xpc_type_data_object };

// ── SystemConfiguration (console-user detection) ─────────────────────────────
//
// SystemConfiguration is NOT re-exported by libSystem and build.rs (which
// emits the other framework link flags) is out of scope for this task, so
// the framework is attached to this block inline instead.

#[link(name = "SystemConfiguration", kind = "framework")]
unsafe extern "C" {
    pub fn SCDynamicStoreCreate(
        allocator: *const c_void,
        name: *const c_void,
        callback: *const c_void,
        context: *mut c_void,
    ) -> *const c_void;
    /// Returns a CFString name (caller releases) and writes the uid/gid;
    /// `uid` is set to `UINT32_MAX` at the login window.
    pub fn SCDynamicStoreCopyConsoleUser(
        store: *const c_void,
        uid: *mut u32,
        gid: *mut u32,
    ) -> *const c_void;
}
