//! Windows control plane: NDJSON 1.0 over a named pipe.
//!
//! Replaces the macOS Unix socket (`agent.sock`) with
//! `\\.\pipe\com.gabrielebaldassarre.override-hub.agent`. The pipe is
//! created with a restrictive security descriptor (SYSTEM, Administrators
//! and the interactive user only — see [`crate::paths::AGENT_PIPE_SDDL_BASE`]),
//! so only the console user's own processes can reach the agent; the same
//! NDJSON protocol and the same per-connection driver (`rpc::serve_conn_with_permit`)
//! are reused unchanged.
//!
//! Accept model: one blocking `ConnectNamedPipe` per pipe instance in a
//! dedicated accept thread; each connected instance is handed to a
//! per-connection thread, then the loop creates the next instance
//! (`PIPE_UNLIMITED_INSTANCES`). Connection count is bounded by
//! `MAX_RPC_CONNECTIONS` via the shared permit.

use std::sync::Arc;
use std::thread;

use crate::backend::windows::ffi;
use crate::logging::LogLevel;
use crate::paths;
use crate::protocol::PipeLineTransport;

use super::Shared;
use super::rpc;

/// Spawn the pipe accept loop. Returns the accept thread handle.
pub fn spawn_listener(shared: Arc<Shared>) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("agent-rpc-pipe".into())
        .spawn(move || accept_loop(shared))
        .expect("spawn agent-rpc-pipe")
}

/// Process-lifetime security descriptor built once from the SDDL string.
/// Never freed (the agent owns it until exit).
/// Raw pointer wrapper so the process-lifetime security descriptor can live
/// in a `static` (it is only ever read by `CreateNamedPipeW`).
struct SdPtr(*mut std::ffi::c_void);
unsafe impl Send for SdPtr {}
unsafe impl Sync for SdPtr {}

fn pipe_security_descriptor() -> Option<*mut std::ffi::c_void> {
    use std::sync::OnceLock;
    static SD: OnceLock<Option<SdPtr>> = OnceLock::new();
    SD.get_or_init(|| {
        let sddl: Vec<u16> = paths::AGENT_PIPE_SDDL_BASE
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut sd: *mut std::ffi::c_void = std::ptr::null_mut();
        let mut size: ffi::DWORD = 0;
        let ok = unsafe {
            ffi::ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                ffi::SECURITY_DESCRIPTOR_REVISION,
                &mut sd,
                &mut size,
            )
        };
        if ok == 0 || sd.is_null() {
            crate::logging::warn_log(
                "agent-rpc",
                &format!(
                    "ConvertStringSecurityDescriptorToSecurityDescriptorW failed (err={}) — \
                     refusing to create a pipe without a restrictive ACL",
                    unsafe { ffi::GetLastError() }
                ),
            );
            return None;
        }
        Some(SdPtr(sd))
    }).as_ref().map(|w| w.0)
}

fn accept_loop(shared: Arc<Shared>) {
    let name: Vec<u16> = paths::AGENT_PIPE_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let Some(sd) = pipe_security_descriptor() else {
        shared.alog(
            LogLevel::Error,
            "agent-rpc",
            "no pipe security descriptor — control plane disabled",
        );
        return;
    };
    let mut first_instance = true;
    loop {
        if shared.stopping() {
            return;
        }
        let mut sa = ffi::SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<ffi::SECURITY_ATTRIBUTES>() as ffi::DWORD,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let open_mode = ffi::PIPE_ACCESS_DUPLEX
            | if first_instance {
                ffi::FILE_FLAG_FIRST_PIPE_INSTANCE
            } else {
                0
            };
        let handle = unsafe {
            ffi::CreateNamedPipeW(
                name.as_ptr(),
                open_mode,
                ffi::PIPE_TYPE_BYTE | ffi::PIPE_READMODE_BYTE | ffi::PIPE_WAIT,
                ffi::PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                &mut sa,
            )
        };
        if handle.is_null() || handle == ffi::INVALID_HANDLE_VALUE {
            let err = unsafe { ffi::GetLastError() };
            shared.alog(
                LogLevel::Error,
                "agent-rpc",
                &format!("CreateNamedPipeW failed (err={err}) — retrying in 1s"),
            );
            thread::sleep(std::time::Duration::from_secs(1));
            continue;
        }
        first_instance = false;

        // Block until a client connects (or the call fails).
        let connected = unsafe { ffi::ConnectNamedPipe(handle, std::ptr::null_mut()) };
        if connected == 0 {
            let err = unsafe { ffi::GetLastError() };
            if err != ffi::ERROR_PIPE_CONNECTED {
                shared.alog(
                    LogLevel::Warn,
                    "agent-rpc",
                    &format!("ConnectNamedPipe failed (err={err})"),
                );
                unsafe { ffi::CloseHandle(handle) };
                thread::sleep(std::time::Duration::from_millis(100));
                continue;
            }
        }

        let Some(permit) = rpc::ConnectionPermit::acquire() else {
            // At capacity: disconnect politely and keep accepting.
            unsafe {
                ffi::DisconnectNamedPipe(handle);
                ffi::CloseHandle(handle);
            }
            continue;
        };
        let reader = PipeLineTransport::from_handle(handle);
        let writer = match reader.duplicate() {
            Ok(w) => w,
            Err(e) => {
                shared.alog(
                    LogLevel::Error,
                    "agent-rpc",
                    &format!("DuplicateHandle failed: {e}"),
                );
                drop(reader);
                continue;
            }
        };
        let s = shared.clone();
        if let Err(e) = thread::Builder::new()
            .name("agent-rpc-conn".into())
            .spawn(move || rpc::serve_conn_with_permit(s, reader, writer, permit))
        {
            shared.alog(LogLevel::Error, "agent-rpc", &format!("spawn conn: {e}"));
        }
    }
}
