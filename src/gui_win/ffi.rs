//! Extra Win32 FFI for the tray GUI (shell32, and the menu/tray/controls
//! surface of user32). Windowing primitives (RegisterClassExW, messages,
//! CreateWindowExW…) are reused from `crate::backend::windows::ffi`.

#![allow(non_camel_case_types, non_snake_case, dead_code)]

use crate::backend::windows::ffi::{BOOL, DWORD, HANDLE, HWND, LPCWSTR};

pub const WM_APP: u32 = 0x8000;
pub const WM_COMMAND: u32 = 0x0111;
pub const WM_DESTROY: u32 = 0x0002;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_LBUTTONDBLCLK: u32 = 0x0203;
pub const WM_CREATE: u32 = 0x0001;

pub const NIM_ADD: DWORD = 0x00000000;
pub const NIM_DELETE: DWORD = 0x00000002;
pub const NIF_MESSAGE: DWORD = 0x00000001;
pub const NIF_ICON: DWORD = 0x00000002;
pub const NIF_TIP: DWORD = 0x00000004;

pub const MF_STRING: u32 = 0x00000000;
pub const TPM_RIGHTBUTTON: u32 = 0x0002;
pub const TPM_RETURNCMD: u32 = 0x0100;

pub const SW_SHOW: i32 = 5;

pub const WS_CHILD: u32 = 0x40000000;
pub const WS_VISIBLE: u32 = 0x10000000;
pub const WS_OVERLAPPEDWINDOW: u32 = 0x00CF0000;
pub const ES_MULTILINE: u32 = 0x0004;
pub const ES_AUTOVSCROLL: u32 = 0x0040;
pub const ES_READONLY: u32 = 0x0800;
pub const EM_REPLACESEL: u32 = 0x00C2;

pub const IDI_APPLICATION: LPCWSTR = 32512 as LPCWSTR;

pub type HMENU = HANDLE;
pub type HICON = HANDLE;

#[repr(C)]
pub struct NOTIFYICONDATAW {
    pub cbSize: DWORD,
    pub hWnd: HWND,
    pub uID: u32,
    pub uFlags: u32,
    pub uCallbackMessage: u32,
    pub hIcon: HICON,
    pub szTip: [u16; 128],
    pub dwState: DWORD,
    pub dwStateMask: DWORD,
    pub szInfo: [u16; 256],
    pub uTimeout_or_uVersion: u32,
    pub szInfoTitle: [u16; 64],
    pub dwInfoFlags: DWORD,
    // GUID + balloon icon handle follow in newer struct versions; the
    // cbSize we pass pins the layout we initialise.
    pub guidItem: [u8; 16],
    pub hBalloonIcon: HICON,
}

#[cfg_attr(windows, link(name = "shell32"))]
unsafe extern "system" {
    pub fn Shell_NotifyIconW(dwMessage: DWORD, lpData: *mut NOTIFYICONDATAW) -> BOOL;
    pub fn ShellExecuteW(
        hwnd: HWND,
        lpOperation: LPCWSTR,
        lpFile: LPCWSTR,
        lpParameters: LPCWSTR,
        lpDirectory: LPCWSTR,
        nShowCmd: i32,
    ) -> HANDLE;
}

#[cfg_attr(windows, link(name = "user32"))]
unsafe extern "system" {
    pub fn LoadIconW(hInstance: HANDLE, lpIconName: LPCWSTR) -> HICON;
    pub fn LoadCursorW(hInstance: HANDLE, lpCursorName: LPCWSTR) -> HANDLE;
    pub fn CreatePopupMenu() -> HMENU;
    pub fn AppendMenuW(hMenu: HMENU, uFlags: u32, uIDNewItem: usize, lpNewItem: LPCWSTR) -> BOOL;
    pub fn TrackPopupMenu(
        hMenu: HMENU,
        uFlags: u32,
        x: i32,
        y: i32,
        nReserved: i32,
        hWnd: HWND,
        prcRect: *const std::ffi::c_void,
    ) -> i32;
    pub fn DestroyMenu(hMenu: HMENU) -> BOOL;
    pub fn SetForegroundWindow(hWnd: HWND) -> BOOL;
    pub fn GetCursorPos(lpPoint: *mut POINT) -> BOOL;
    pub fn SendMessageW(hWnd: HWND, Msg: u32, wParam: usize, lParam: isize) -> isize;
    pub fn ShowWindow(hWnd: HWND, nCmdShow: i32) -> BOOL;
    pub fn SetWindowTextW(hWnd: HWND, lpString: LPCWSTR) -> BOOL;
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct POINT {
    pub x: i32,
    pub y: i32,
}

pub const MB_OK: u32 = 0x00000000;
pub const MB_ICONINFORMATION: u32 = 0x00000040;

#[cfg_attr(windows, link(name = "user32"))]
unsafe extern "system" {
    pub fn PostMessageW(hWnd: HWND, Msg: u32, wParam: usize, lParam: isize) -> BOOL;
    pub fn MessageBoxW(hWnd: HWND, lpText: LPCWSTR, lpCaption: LPCWSTR, uType: u32) -> i32;
}
