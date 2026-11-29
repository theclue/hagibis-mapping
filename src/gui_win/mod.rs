//! Windows tray GUI (`hagibis-gui.exe`) — the Windows counterpart of the
//! macOS menu-bar app. Pure socket client like the Swift GUI: no engine, no
//! capture, no elevation. Talks NDJSON 1.0 to the agent's named pipe.
//!
//! Surface: tray icon + popup menu (Start/Stop engine, Status, Trust
//! devices, Live monitor, Open config, Open logs, Quit). The live monitor
//! is a read-only multi-line window fed by `LogTail { follow: true }`.

pub mod ffi;

use std::sync::Mutex;

use crate::backend::windows::ffi as w;
use crate::paths;
use crate::protocol::{Frame, Method, PipeLineTransport, Request, Response, StreamTransport, encode};

const WM_TRAY: u32 = ffi::WM_APP + 1;
const WM_PUSH: u32 = ffi::WM_APP + 2;

const ID_START: usize = 1001;
const ID_STOP: usize = 1002;
const ID_STATUS: usize = 1003;
const ID_TRUST: usize = 1004;
const ID_MONITOR: usize = 1005;
const ID_CONFIG: usize = 1006;
const ID_LOGS: usize = 1007;
const ID_QUIT: usize = 1008;

const CLASS_NAME: &str = "HagibisMappingTrayWnd\0";
const MON_CLASS: &str = "HagibisMappingMonitorWnd\0";

/// Lines pushed by the LogTail reader thread, drained by the UI loop.
static PUSHED: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// HWND wrapper that is safe to keep in a static (window handles are
/// process-wide references, only touched from the UI thread + posted msgs).
#[derive(Clone, Copy)]
struct Hwnd(w::HWND);
unsafe impl Send for Hwnd {}
unsafe impl Sync for Hwnd {}

static MONITOR_HWND: Mutex<Hwnd> = Mutex::new(Hwnd(std::ptr::null_mut()));
static MAIN_HWND: Mutex<Hwnd> = Mutex::new(Hwnd(std::ptr::null_mut()));

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// One request/response round-trip on a fresh pipe connection.
fn rpc_call(method: Method) -> Result<serde_json::Value, String> {
    let mut t = PipeLineTransport::connect(paths::AGENT_PIPE_NAME)
        .map_err(|e| format!("agent pipe {}: {e}", paths::AGENT_PIPE_NAME))?;
    let hello = Request::new(1, Method::Hello { version: crate::protocol::NDJSON_PROTOCOL.into() });
    t.send_line(&encode(&hello).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let _ = read_response(&mut t, 1).ok_or("hello: no reply")?;
    let req = Request::new(2, method);
    t.send_line(&encode(&req).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let resp = read_response(&mut t, 2).ok_or("no reply")?;
    if let Some(err) = resp.error {
        return Err(err.msg);
    }
    Ok(resp.result.unwrap_or(serde_json::Value::Null))
}

fn read_response(t: &mut PipeLineTransport, want_id: u64) -> Option<Response> {
    for _ in 0..64 {
        match t.read_line() {
            Ok(Some(line)) => {
                if let Ok(Some(Frame::Response(r))) = crate::protocol::decode::<Frame>(&line) {
                    if r.id == want_id {
                        return Some(r);
                    }
                }
            }
            _ => return None,
        }
    }
    None
}

fn notify_user(title: &str, msg: &str) {
    let hwnd = (*MAIN_HWND.lock().unwrap_or_else(|e| e.into_inner())).0;
    let t = wide(title);
    let m = wide(msg);
    unsafe {
        ffi::MessageBoxW(
            hwnd,
            m.as_ptr(),
            t.as_ptr(),
            ffi::MB_OK | ffi::MB_ICONINFORMATION,
        );
    }
}

fn monitor_append(line: &str) {
    let hwnd = (*MONITOR_HWND.lock().unwrap_or_else(|e| e.into_inner())).0;
    if hwnd.is_null() {
        return;
    }
    // Find the EDIT child (only child window).
    let edit = unsafe { w::GetWindow(hwnd, w::GW_CHILD) };
    if edit.is_null() {
        return;
    }
    let mut text = wide(line);
    text.push(0);
    unsafe {
        ffi::SendMessageW(
            edit,
            ffi::EM_REPLACESEL,
            0,
            text.as_ptr() as isize,
        );
    }
}

/// Create (or show) the live-monitor window and start the LogTail reader.
fn toggle_monitor() {
    {
        let hwnd = (*MONITOR_HWND.lock().unwrap_or_else(|e| e.into_inner())).0;
        if !hwnd.is_null() {
            unsafe {
                let _ = ffi::ShowWindow(hwnd, 1); // SW_SHOWNORMAL
                ffi::SetForegroundWindow(hwnd);
            }
            return;
        }
    }
    let class = wide(MON_CLASS);
    let wc = w::WNDCLASSEXW {
        cbSize: std::mem::size_of::<w::WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: monitor_wndproc,
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: std::ptr::null_mut(),
        hIcon: std::ptr::null_mut(),
        hCursor: std::ptr::null_mut(),
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class.as_ptr(),
        hIconSm: std::ptr::null_mut(),
    };
    unsafe { w::RegisterClassExW(&wc) };
    let title = wide("Hagibis Mapping — Live monitor");
    let hwnd = unsafe {
        w::CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            ffi::WS_OVERLAPPEDWINDOW,
            80,
            80,
            640,
            420,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if hwnd.is_null() {
        return;
    }
    let edit_class = wide("EDIT");
    let _edit = unsafe {
        w::CreateWindowExW(
            0,
            edit_class.as_ptr(),
            std::ptr::null_mut(),
            ffi::WS_CHILD | ffi::WS_VISIBLE | ffi::ES_MULTILINE | ffi::ES_AUTOVSCROLL | ffi::ES_READONLY,
            0,
            0,
            640,
            420,
            hwnd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    unsafe {
        let _ = ffi::ShowWindow(hwnd, ffi::SW_SHOW);
    }
    (*MONITOR_HWND.lock().unwrap_or_else(|e| e.into_inner())).0 = hwnd;

    // LogTail follow reader thread.
    std::thread::Builder::new()
        .name("gui-logtail".into())
        .spawn(move || {
            let Ok(mut t) = PipeLineTransport::connect(paths::AGENT_PIPE_NAME) else {
                return;
            };
            let hello = Request::new(1, Method::Hello { version: crate::protocol::NDJSON_PROTOCOL.into() });
            if t.send_line(&encode(&hello).unwrap_or_default()).is_err() {
                return;
            }
            let tail = Request::new(2, Method::LogTail { follow: true });
            if t.send_line(&encode(&tail).unwrap_or_default()).is_err() {
                return;
            }
            let main = (*MAIN_HWND.lock().unwrap_or_else(|e| e.into_inner())).0;
            loop {
                match t.read_line() {
                    Ok(Some(line)) => {
                        if let Ok(Some(Frame::Notification(n))) =
                            crate::protocol::decode::<Frame>(&line)
                        {
                            if n.event == crate::protocol::Event::LogLine {
                                if let Some(p) = n.payload {
                                    let l = p["line"].as_str().unwrap_or("").to_string();
                                    PUSHED.lock().unwrap_or_else(|e| e.into_inner()).push(l);
                                    if !main.is_null() {
                                        unsafe {
                                            ffi::PostMessageW(main, WM_PUSH, 0, 0);
                                        }
                                    }
                                }
                            }
                        } else if let Ok(Some(Frame::Response(r))) = crate::protocol::decode::<Frame>(&line) {
                            if r.id == 2 {
                                if let Some(res) = r.result {
                                    if let Some(lines) = res["lines"].as_array() {
                                        let mut g = PUSHED.lock().unwrap_or_else(|e| e.into_inner());
                                        for l in lines {
                                            g.push(l.as_str().unwrap_or("").to_string());
                                        }
                                        if !main.is_null() {
                                            unsafe {
                                                ffi::PostMessageW(main, WM_PUSH, 0, 0);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ => break,
                }
            }
        })
        .ok();
}

fn handle_command(id: usize) {
    match id {
        ID_START => match rpc_call(Method::EngineStart) {
            Ok(v) => notify_user("Hagibis Mapping", &format!("EngineStart → {v}")),
            Err(e) => notify_user("Hagibis Mapping", &format!("start: {e}")),
        },
        ID_STOP => match rpc_call(Method::EngineStop) {
            Ok(v) => notify_user("Hagibis Mapping", &format!("EngineStop → {v}")),
            Err(e) => notify_user("Hagibis Mapping", &format!("stop: {e}")),
        },
        ID_STATUS => match rpc_call(Method::EngineStatus) {
            Ok(v) => {
                let state = v["state"].as_str().unwrap_or("?");
                notify_user("Hagibis Mapping", &format!("Engine state: {state}"));
            }
            Err(e) => notify_user("Hagibis Mapping", &format!("status: {e}")),
        },
        ID_TRUST => match rpc_call(Method::TrustList) {
            Ok(v) => {
                toggle_monitor();
                if let Some(devs) = v["devices"].as_array() {
                    for d in devs {
                        monitor_append(&format!(
                            "device {} trust={} pinned={}\n",
                            d["device_id"].as_str().unwrap_or("?"),
                            d["trust"].as_str().unwrap_or("?"),
                            d["pinned"].as_bool().unwrap_or(false)
                        ));
                    }
                }
            }
            Err(e) => notify_user("Hagibis Mapping", &format!("trust list: {e}")),
        },
        ID_MONITOR => toggle_monitor(),
        ID_CONFIG => {
            let p = wide(&paths::config_path().to_string_lossy());
            let op = wide("open");
            unsafe {
                ffi::ShellExecuteW(std::ptr::null_mut(), op.as_ptr(), p.as_ptr(), std::ptr::null(), std::ptr::null(), ffi::SW_SHOW);
            }
        }
        ID_LOGS => {
            let p = wide(&paths::log_dir().to_string_lossy());
            let op = wide("open");
            unsafe {
                ffi::ShellExecuteW(std::ptr::null_mut(), op.as_ptr(), p.as_ptr(), std::ptr::null(), std::ptr::null(), ffi::SW_SHOW);
            }
        }
        ID_QUIT => {
            let hwnd = (*MAIN_HWND.lock().unwrap_or_else(|e| e.into_inner())).0;
            if !hwnd.is_null() {
                unsafe { w::DestroyWindow(hwnd) };
            }
        }
        _ => {}
    }
}

fn show_menu(hwnd: w::HWND) {
    unsafe {
        let menu = ffi::CreatePopupMenu();
        let items: [(usize, &str); 8] = [
            (ID_START, "Start engine\0"),
            (ID_STOP, "Stop engine\0"),
            (ID_STATUS, "Status\0"),
            (ID_TRUST, "Trust devices…\0"),
            (ID_MONITOR, "Live monitor\0"),
            (ID_CONFIG, "Open config\0"),
            (ID_LOGS, "Open logs\0"),
            (ID_QUIT, "Quit\0"),
        ];
        for (id, label) in items {
            let l = wide(label);
            ffi::AppendMenuW(menu, ffi::MF_STRING, id, l.as_ptr());
        }
        let mut pt = ffi::POINT { x: 0, y: 0 };
        ffi::GetCursorPos(&mut pt);
        ffi::SetForegroundWindow(hwnd);
        let cmd = ffi::TrackPopupMenu(
            menu,
            ffi::TPM_RIGHTBUTTON | ffi::TPM_RETURNCMD,
            pt.x,
            pt.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        ffi::DestroyMenu(menu);
        if cmd > 0 {
            handle_command(cmd as usize);
        }
    }
}

unsafe extern "system" fn monitor_wndproc(
    hwnd: w::HWND,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    if msg == ffi::WM_DESTROY {
        (*MONITOR_HWND.lock().unwrap_or_else(|e| e.into_inner())).0 = std::ptr::null_mut();
        return 0;
    }
    unsafe { w::DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn tray_wndproc(
    hwnd: w::HWND,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    match msg {
        WM_TRAY => {
            let mouse = (lparam as u32) & 0xFFFF;
            if mouse == ffi::WM_RBUTTONUP || mouse == w::WM_RBUTTONUP {
                show_menu(hwnd);
            } else if mouse == ffi::WM_LBUTTONDBLCLK {
                handle_command(ID_STATUS);
            }
            0
        }
        WM_PUSH => {
            let lines: Vec<String> =
                std::mem::take(&mut *PUSHED.lock().unwrap_or_else(|e| e.into_inner()));
            for l in lines {
                monitor_append(&l);
                monitor_append("\n");
            }
            0
        }
        ffi::WM_COMMAND => {
            handle_command((wparam & 0xFFFF) as usize);
            0
        }
        ffi::WM_DESTROY => {
            let mut nid = notify_icon_zero();
            nid.hWnd = hwnd;
            ffi::Shell_NotifyIconW(ffi::NIM_DELETE, &mut nid);
            w::PostQuitMessage(0);
            0
        }
        _ => unsafe { w::DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn notify_icon_zero() -> ffi::NOTIFYICONDATAW {
    ffi::NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<ffi::NOTIFYICONDATAW>() as u32,
        hWnd: std::ptr::null_mut(),
        uID: 1,
        uFlags: 0,
        uCallbackMessage: 0,
        hIcon: std::ptr::null_mut(),
        szTip: [0; 128],
        dwState: 0,
        dwStateMask: 0,
        szInfo: [0; 256],
        uTimeout_or_uVersion: 0,
        szInfoTitle: [0; 64],
        dwInfoFlags: 0,
        guidItem: [0; 16],
        hBalloonIcon: std::ptr::null_mut(),
    }
}

/// Tray GUI entry point (`hagibis-gui.exe`).
pub fn run() -> Result<(), String> {
    let class = wide(CLASS_NAME);
    let wc = w::WNDCLASSEXW {
        cbSize: std::mem::size_of::<w::WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: tray_wndproc,
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: std::ptr::null_mut(),
        hIcon: unsafe { ffi::LoadIconW(std::ptr::null_mut(), ffi::IDI_APPLICATION) },
        hCursor: unsafe { ffi::LoadCursorW(std::ptr::null_mut(), 32512 as w::LPCWSTR) },
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class.as_ptr(),
        hIconSm: std::ptr::null_mut(),
    };
    let atom = unsafe { w::RegisterClassExW(&wc) };
    if atom == 0 {
        return Err(format!("RegisterClassExW failed ({})", unsafe { w::GetLastError() }));
    }
    let title = wide("Hagibis Mapping");
    let hwnd = unsafe {
        w::CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            w::HWND_MESSAGE as w::HWND,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if hwnd.is_null() {
        return Err(format!("CreateWindowExW failed ({})", unsafe { w::GetLastError() }));
    }
    (*MAIN_HWND.lock().unwrap_or_else(|e| e.into_inner())).0 = hwnd;

    let mut nid = notify_icon_zero();
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = ffi::NIF_MESSAGE | ffi::NIF_ICON | ffi::NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = unsafe { ffi::LoadIconW(std::ptr::null_mut(), ffi::IDI_APPLICATION) };
    let tip = wide("Hagibis Mapping — menu con il tasto destro");
    let tip_len = tip.len().min(127);
    nid.szTip[..tip_len].copy_from_slice(&tip[..tip_len]);
    if unsafe { ffi::Shell_NotifyIconW(ffi::NIM_ADD, &mut nid) } == 0 {
        return Err("Shell_NotifyIconW(NIM_ADD) failed".into());
    }

    let mut msg: w::MSG = unsafe { std::mem::zeroed() };
    while unsafe { w::GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
        unsafe {
            w::TranslateMessage(&msg);
            w::DispatchMessageW(&msg);
        }
    }
    Ok(())
}
