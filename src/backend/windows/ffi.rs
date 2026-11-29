//! Raw FFI bindings to Windows APIs (kernel32, user32).

#![allow(
    non_camel_case_types,
    non_upper_case_globals,
    non_snake_case,
    dead_code
)]

pub type HANDLE = *mut std::ffi::c_void;
pub type HWND = *mut std::ffi::c_void;
pub type DWORD = u32;
pub type WORD = u16;
pub type BOOL = i32;
pub type LPCWSTR = *const u16;
pub type LPWSTR = *mut u16;

// ═══════════════════════════════════════════════════════════════════════════════
// SendInput structures
// ═══════════════════════════════════════════════════════════════════════════════

pub const INPUT_KEYBOARD: u32 = 1;
pub const INPUT_MOUSE: u32 = 0;

pub const KEYEVENTF_KEYUP: u32 = 0x0002;
pub const KEYEVENTF_EXTENDEDKEY: u32 = 0x0001;

// MOUSEEVENTF_* flags
pub const MOUSEEVENTF_MOVE: u32 = 0x0001;
pub const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
pub const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
pub const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
pub const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
pub const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x0020;
pub const MOUSEEVENTF_MIDDLEUP: u32 = 0x0040;
pub const MOUSEEVENTF_WHEEL: u32 = 0x0800;
pub const MOUSEEVENTF_HWHEEL: u32 = 0x1000;
pub const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MOUSEINPUT {
    pub dx: i32,
    pub dy: i32,
    pub mouseData: u32,
    pub dwFlags: u32,
    pub time: u32,
    pub dwExtraInfo: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct KEYBDINPUT {
    pub wVk: u16,
    pub wScan: u16,
    pub dwFlags: u32,
    pub time: u32,
    pub dwExtraInfo: usize,
}

#[repr(C)]
pub union INPUT_UNION {
    pub ki: KEYBDINPUT,
    pub mi: MOUSEINPUT,
}

#[repr(C)]
pub struct INPUT {
    pub type_: u32,
    pub u: INPUT_UNION,
}

// ═══════════════════════════════════════════════════════════════════════════════
// user32
// ═══════════════════════════════════════════════════════════════════════════════

#[cfg_attr(windows, link(name = "user32"))]
unsafe extern "system" {
    pub fn SendInput(cInputs: u32, pInputs: *const INPUT, cbSize: i32) -> u32;
    pub fn GetForegroundWindow() -> HWND;
    pub fn GetWindowThreadProcessId(hWnd: HWND, lpdwProcessId: *mut DWORD) -> DWORD;
    pub fn RegisterRawInputDevices(
        pRawInputDevices: *const RAWINPUTDEVICE,
        uiNumDevices: u32,
        cbSize: u32,
    ) -> i32;
    pub fn GetRawInputData(
        hRawInput: HANDLE,
        uiCommand: u32,
        pData: *mut std::ffi::c_void,
        pcbSize: *mut u32,
        cbSizeHeader: u32,
    ) -> u32;
    pub fn GetRawInputDeviceInfoW(
        hDevice: HANDLE,
        uiCommand: u32,
        pData: *mut std::ffi::c_void,
        pcbSize: *mut u32,
    ) -> u32;
    pub fn RegisterClassExW(lpWndClass: *const WNDCLASSEXW) -> u16;
    pub fn UnregisterClassW(lpClassName: *const u16, hInstance: HANDLE) -> i32;
    pub fn CreateWindowExW(
        dwExStyle: u32,
        lpClassName: *const u16,
        lpWindowName: *const u16,
        dwStyle: u32,
        X: i32,
        Y: i32,
        nWidth: i32,
        nHeight: i32,
        hWndParent: HWND,
        hMenu: HANDLE,
        hInstance: HANDLE,
        lpParam: *mut std::ffi::c_void,
    ) -> HWND;
    pub fn DestroyWindow(hWnd: HWND) -> i32;
    pub fn DefWindowProcW(hWnd: HWND, Msg: u32, wParam: usize, lParam: isize) -> isize;
    pub fn GetMessageW(lpMsg: *mut MSG, hWnd: HWND, wMsgFilterMin: u32, wMsgFilterMax: u32) -> i32;
    pub fn PeekMessageW(
        lpMsg: *mut MSG,
        hWnd: HWND,
        wMsgFilterMin: u32,
        wMsgFilterMax: u32,
        wRemoveMsg: u32,
    ) -> i32;
    pub fn TranslateMessage(lpMsg: *const MSG) -> i32;
    pub fn DispatchMessageW(lpMsg: *const MSG) -> i32;
    pub fn PostQuitMessage(nExitCode: i32);
}

// ═══════════════════════════════════════════════════════════════════════════════
// Low-level keyboard hook (WH_KEYBOARD_LL)
// ═══════════════════════════════════════════════════════════════════════════════

pub const WH_KEYBOARD_LL: i32 = 13;
/// winuser.h declares `HC_ACTION` as an int; comparing it against the hook's
/// `code: i32` parameter requires the same width here.
pub const HC_ACTION: i32 = 0;
pub const LLKHF_INJECTED: u32 = 0x10;
pub const LLKHF_LOWER_IL_INJECTED: u32 = 0x02;

#[repr(C)]
pub struct KBDLLHOOKSTRUCT {
    pub vkCode: u32,
    pub scanCode: u32,
    pub flags: u32,
    pub time: u32,
    pub dwExtraInfo: usize,
}

pub type HHOOK = isize;
pub type HOOKPROC = unsafe extern "system" fn(code: i32, wParam: usize, lParam: isize) -> isize;

#[cfg_attr(windows, link(name = "user32"))]
#[cfg_attr(windows, link(name = "kernel32"))]
unsafe extern "system" {
    pub fn SetWindowsHookExW(idHook: i32, lpfn: HOOKPROC, hmod: HANDLE, dwThreadId: u32) -> HHOOK;
    pub fn UnhookWindowsHookEx(hhk: HHOOK) -> BOOL;
    pub fn CallNextHookEx(hhk: HHOOK, nCode: i32, wParam: usize, lParam: isize) -> isize;
    pub fn GetModuleHandleW(lpModuleName: *const u16) -> HANDLE;
}

// ── RawInput types ────────────────────────────────────────────────────────

#[repr(C)]
pub struct RAWINPUTDEVICE {
    pub usUsagePage: u16,
    pub usUsage: u16,
    pub dwFlags: u32,
    pub hwndTarget: HWND,
}

#[repr(C)]
pub struct RAWINPUTHEADER {
    pub dwType: u32,
    pub dwSize: u32,
    pub hDevice: HANDLE,
    pub wParam: usize,
}

#[repr(C)]
pub struct RAWHID {
    pub dwSizeHid: u32,
    pub dwCount: u32,
    pub bRawData: [u8; 1],
}

pub const RIDEV_INPUTSINK: u32 = 0x00000100;
pub const RIDEV_EXCLUDE: u32 = 0x00000020;
pub const RID_INPUT: u32 = 0x10000003;
pub const RIM_TYPEHID: u32 = 2;

// ── GetRawInputDeviceInfo ────────────────────────────────────────────────

pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_LBUTTONDBLCLK: u32 = 0x0203;
pub const GW_CHILD: u32 = 5;

#[cfg_attr(windows, link(name = "user32"))]
unsafe extern "system" {
    pub fn GetWindow(hWnd: HWND, uCmd: u32) -> HWND;
}

pub const RIDI_DEVICEINFO: u32 = 0x2000000B;
pub const RIDI_DEVICENAME: u32 = 0x20000007;
pub const RIDI_PREPARSEDDATA: u32 = 0x20000005;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RAWINPUTDEVICELIST {
    pub hDevice: HANDLE,
    pub dwType: DWORD,
}

/// HIDP_CAPS layout (only Usage/UsagePage are read).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct HIDP_CAPS {
    pub Usage: WORD,
    pub UsagePage: WORD,
    pub InputReportByteLength: WORD,
    pub OutputReportByteLength: WORD,
    pub FeatureReportByteLength: WORD,
    pub NumberLinkCollectionNodes: WORD,
    pub NumberInputButtonCaps: WORD,
    pub NumberInputValueCaps: WORD,
    pub NumberInputDataIndices: WORD,
    pub NumberOutputButtonCaps: WORD,
    pub NumberOutputValueCaps: WORD,
    pub NumberOutputDataIndices: WORD,
    pub NumberFeatureButtonCaps: WORD,
    pub NumberFeatureValueCaps: WORD,
    pub NumberFeatureDataIndices: WORD,
}

#[cfg_attr(windows, link(name = "user32"))]
unsafe extern "system" {
    // The user32 export has no W suffix (RAWINPUTDEVICELIST carries no strings).
    pub fn GetRawInputDeviceList(
        pRawInputDeviceList: *mut RAWINPUTDEVICELIST,
        puiNumDevices: *mut u32,
        cbSize: u32,
    ) -> u32;
}

#[cfg_attr(windows, link(name = "hid"))]
unsafe extern "system" {
    /// NTSTATUS; 0 == STATUS_SUCCESS.
    pub fn HidP_GetCaps(
        PreparsedData: *const std::ffi::c_void,
        Capabilities: *mut HIDP_CAPS,
    ) -> i32;
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RID_DEVICE_INFO_HID {
    pub dwVendorId: u32,
    pub dwProductId: u32,
    pub dwVersionNumber: u32,
    pub usUsagePage: u16,
    pub usUsage: u16,
}

#[repr(C)]
pub union RID_DEVICE_INFO_UNION {
    pub hid: RID_DEVICE_INFO_HID,
}

#[repr(C)]
pub struct RID_DEVICE_INFO {
    pub cbSize: u32,
    pub dwType: u32,
    pub u: RID_DEVICE_INFO_UNION,
}

// ── Additional user32 functions ──────────────────────────────────────────

// ── Window message constants ──────────────────────────────────────────────

pub const WM_INPUT: u32 = 0x00FF;
pub const WM_DESTROY: u32 = 0x0002;
pub const WM_QUIT: u32 = 0x0012;
pub const WM_DEVICECHANGE: u32 = 0x0219;
pub const HWND_MESSAGE: isize = -3;

// ── WM_DEVICECHANGE sub‑codes (wParam) ────────────────────────────────────

pub const DBT_DEVICEARRIVAL: u32 = 0x8000;
pub const DBT_DEVICEREMOVECOMPLETE: u32 = 0x8004;
pub const DBT_DEVTYP_DEVICEINTERFACE: u32 = 5;

// ── WM_DEVICECHANGE device-notification structures ────────────────────────

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GUID {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

#[repr(C)]
pub struct DEV_BROADCAST_HDR {
    pub dbcc_size: u32,
    pub dbcc_devicetype: u32,
    pub dbcc_reserved: u32,
}

#[repr(C)]
pub struct DEV_BROADCAST_DEVICEINTERFACE_W {
    pub dbcc_size: u32,
    pub dbcc_devicetype: u32,
    pub dbcc_reserved: u32,
    pub dbcc_classguid: GUID,
    pub dbcc_name: [u16; 1],
}

// setupapi + hid are linked here (previously via build.rs) so the import
// libraries are always available to the Windows backend. kernel32/user32 are
// linked by default by the Rust toolchain and need no explicit attribute.
#[cfg_attr(windows, link(name = "user32"))]
#[cfg_attr(windows, link(name = "setupapi"))]
#[cfg_attr(windows, link(name = "hid"))]
unsafe extern "system" {
    pub fn RegisterDeviceNotificationW(
        hRecipient: HANDLE,
        NotificationFilter: *const DEV_BROADCAST_DEVICEINTERFACE_W,
        Flags: DWORD,
    ) -> HANDLE;
    pub fn UnregisterDeviceNotification(Handle: HANDLE) -> BOOL;
}

/// Use with a window handle recipient (DEVICE_NOTIFY_WINDOW_HANDLE = 0).
pub const DEVICE_NOTIFY_WINDOW_HANDLE: DWORD = 0x00000000;

// ── Window class types ────────────────────────────────────────────────────

#[repr(C)]
pub struct WNDCLASSEXW {
    pub cbSize: u32,
    pub style: u32,
    pub lpfnWndProc: unsafe extern "system" fn(HWND, u32, usize, isize) -> isize,
    pub cbClsExtra: i32,
    pub cbWndExtra: i32,
    pub hInstance: HANDLE,
    pub hIcon: HANDLE,
    pub hCursor: HANDLE,
    pub hbrBackground: HANDLE,
    pub lpszMenuName: *const u16,
    pub lpszClassName: *const u16,
    pub hIconSm: HANDLE,
}

#[repr(C)]
pub struct MSG {
    pub hwnd: HWND,
    pub message: u32,
    pub wParam: usize,
    pub lParam: isize,
    pub time: u32,
    pub pt_x: i32,
    pub pt_y: i32,
}

// ═══════════════════════════════════════════════════════════════════════════════
// kernel32
// ═══════════════════════════════════════════════════════════════════════════════

#[cfg_attr(windows, link(name = "kernel32"))]
unsafe extern "system" {
    pub fn CloseHandle(hObject: HANDLE) -> BOOL;
    pub fn OpenProcess(dwDesiredAccess: DWORD, bInheritHandle: BOOL, dwProcessId: DWORD) -> HANDLE;
    pub fn QueryFullProcessImageNameW(
        hProcess: HANDLE,
        dwFlags: DWORD,
        lpExeName: LPWSTR,
        lpdwSize: *mut DWORD,
    ) -> BOOL;
}

pub const PROCESS_QUERY_LIMITED_INFORMATION: DWORD = 0x1000;

// ═══════════════════════════════════════════════════════════════════════════════
// Windows Virtual-Key codes (user32)
// ═══════════════════════════════════════════════════════════════════════════════

pub const VK_CONTROL: u16 = 0x11;
pub const VK_SHIFT: u16 = 0x10;
pub const VK_MENU: u16 = 0x12; // Alt
pub const VK_LWIN: u16 = 0x5B; // Left Windows key

pub const VK_VOLUME_UP: u16 = 0xAF;
pub const VK_LCONTROL: u16 = 0xA2;
pub const VK_RCONTROL: u16 = 0xA3;
pub const VK_LSHIFT: u16 = 0xA0;
pub const VK_RSHIFT: u16 = 0xA1;
pub const VK_LMENU: u16 = 0xA4;
pub const VK_RMENU: u16 = 0xA5;
pub const VK_RWIN: u16 = 0x5C;
pub const VK_VOLUME_DOWN: u16 = 0xAE;
pub const VK_VOLUME_MUTE: u16 = 0xAD;
pub const VK_MEDIA_PLAY_PAUSE: u16 = 0xB3;
pub const VK_MEDIA_NEXT_TRACK: u16 = 0xB0;
pub const VK_MEDIA_PREV_TRACK: u16 = 0xB1;
pub const VK_MEDIA_STOP: u16 = 0xB2;

// Browser navigation keys (Microsoft Winuser.h, verified 2026-08-31: the
// browser VKs occupy 0xA6–0xAC exactly; 0xE5 is VK_PROCESSKEY and 0xE6–0xF5
// are OEM-specific/unassigned, so no second browser range exists).
pub const VK_BROWSER_BACK: u16 = 0xA6;
pub const VK_BROWSER_FORWARD: u16 = 0xA7;
pub const VK_BROWSER_REFRESH: u16 = 0xA8;
pub const VK_BROWSER_STOP: u16 = 0xA9;
pub const VK_BROWSER_SEARCH: u16 = 0xAA;
pub const VK_BROWSER_FAVORITES: u16 = 0xAB;
pub const VK_BROWSER_HOME: u16 = 0xAC;

// Launch keys.
pub const VK_LAUNCH_MAIL: u16 = 0xB4;
pub const VK_LAUNCH_MEDIA_SELECT: u16 = 0xB5;
pub const VK_LAUNCH_APP1: u16 = 0xB6;
pub const VK_LAUNCH_APP2: u16 = 0xB7;

// ═══════════════════════════════════════════════════════════════════════════════
// Brightness — monitor enumeration (user32) + DXVA2 physical-monitor config
// ═══════════════════════════════════════════════════════════════════════════════

pub type HMONITOR = *mut std::ffi::c_void;
pub type LONG = i32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct POINT {
    pub x: LONG,
    pub y: LONG,
}

/// MONITOR_DEFAULTTOPRIMARY — returns the primary-monitor handle for any point.
pub const MONITOR_DEFAULTTOPRIMARY: DWORD = 0x00000001;

#[cfg_attr(windows, link(name = "user32"))]
unsafe extern "system" {
    pub fn MonitorFromPoint(pt: POINT, dwFlags: DWORD) -> HMONITOR;
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PHYSICAL_MONITOR {
    pub hPhysicalMonitor: HANDLE,
    pub szPhysicalMonitorDescription: [WORD; PHYSICAL_MONITOR_DESCRIPTION_SIZE],
}

pub const PHYSICAL_MONITOR_DESCRIPTION_SIZE: usize = 128;

/// MC_CAPS_BRIGHTNESS — monitor supports GetMonitorBrightness/SetMonitorBrightness
/// (highlevelmonitorconfigurationapi.h).
pub const MC_CAPS_BRIGHTNESS: DWORD = 0x0000_0002;

// dxva2.dll (Dxva2.lib) — monitor configuration is not in the default link set.
#[cfg_attr(windows, link(name = "dxva2"))]
unsafe extern "system" {
    pub fn GetNumberOfPhysicalMonitorsFromHMONITOR(
        hMonitor: HMONITOR,
        pdwNumberOfPhysicalMonitors: *mut DWORD,
    ) -> BOOL;
    pub fn GetPhysicalMonitorsFromHMONITOR(
        hMonitor: HMONITOR,
        dwPhysicalMonitorArraySize: DWORD,
        pPhysicalMonitorArray: *mut PHYSICAL_MONITOR,
    ) -> BOOL;
    pub fn DestroyPhysicalMonitors(
        dwPhysicalMonitorArraySize: DWORD,
        pPhysicalMonitorArray: *mut PHYSICAL_MONITOR,
    ) -> BOOL;
    pub fn GetMonitorCapabilities(
        hMonitor: HMONITOR,
        pdwMonitorCapabilities: *mut DWORD,
        pdwSupportedColorTemperatures: *mut DWORD,
    ) -> BOOL;
    pub fn GetMonitorBrightness(
        hMonitor: HMONITOR,
        pdwMinimumBrightness: *mut DWORD,
        pdwCurrentBrightness: *mut DWORD,
        pdwMaximumBrightness: *mut DWORD,
    ) -> BOOL;
    pub fn SetMonitorBrightness(hMonitor: HMONITOR, newBrightness: DWORD) -> BOOL;
}

// ═══════════════════════════════════════════════════════════════════════════════
// Eject — volume enumeration + IOCTL_STORAGE_EJECT_MEDIA (kernel32)
// ═══════════════════════════════════════════════════════════════════════════════

pub const GENERIC_READ: DWORD = 0x8000_0000;
pub const GENERIC_WRITE: DWORD = 0x4000_0000;
pub const FILE_SHARE_READ: DWORD = 0x0000_0001;
pub const FILE_SHARE_WRITE: DWORD = 0x0000_0002;
pub const OPEN_EXISTING: DWORD = 3;
pub const DRIVE_CDROM: DWORD = 5;
pub const IOCTL_STORAGE_EJECT_MEDIA: DWORD = 0x002D_4808;

pub const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;

#[cfg_attr(windows, link(name = "kernel32"))]
unsafe extern "system" {
    pub fn GetLogicalDrives() -> DWORD;
    pub fn GetDriveTypeW(lpRootPathName: LPCWSTR) -> DWORD;
    pub fn QueryDosDeviceW(lpDeviceName: LPCWSTR, lpTargetPath: LPWSTR, ucchMax: DWORD) -> DWORD;
    pub fn CreateFileW(
        lpFileName: LPCWSTR,
        dwDesiredAccess: DWORD,
        dwShareMode: DWORD,
        lpSecurityAttributes: *mut std::ffi::c_void,
        dwCreationDisposition: DWORD,
        dwFlagsAndAttributes: DWORD,
        hTemplateFile: HANDLE,
    ) -> HANDLE;
    pub fn DeviceIoControl(
        hDevice: HANDLE,
        dwIoControlCode: DWORD,
        lpInBuffer: *const std::ffi::c_void,
        nInBufferSize: DWORD,
        lpOutBuffer: *mut std::ffi::c_void,
        nOutBufferSize: DWORD,
        lpBytesReturned: *mut DWORD,
        lpOverlapped: *mut std::ffi::c_void,
    ) -> BOOL;
}

// ═══════════════════════════════════════════════════════════════════════════════
// Last-error reporting (kernel32)
// ═══════════════════════════════════════════════════════════════════════════════

#[cfg_attr(windows, link(name = "kernel32"))]
unsafe extern "system" {
    pub fn GetLastError() -> DWORD;
}

// ═══════════════════════════════════════════════════════════════════════════════
// Token privileges — SE_SHUTDOWN_PRIVILEGE for sleep/restart/shutdown (advapi32)
// ═══════════════════════════════════════════════════════════════════════════════

pub const SE_SHUTDOWN_NAME: &str = "SeShutdownPrivilege";
pub const TOKEN_QUERY: DWORD = 0x0008;
pub const TOKEN_ADJUST_PRIVILEGES: DWORD = 0x0020;
pub const SE_PRIVILEGE_ENABLED: DWORD = 0x0000_0002;
/// AdjustTokenPrivileges succeeds but the privilege is absent from the token
/// (e.g. a UAC-filtered asInvoker token).
pub const ERROR_NOT_ALL_ASSIGNED: DWORD = 1300;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct LUID {
    pub LowPart: DWORD,
    pub HighPart: LONG,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct LUID_AND_ATTRIBUTES {
    pub Luid: LUID,
    pub Attributes: DWORD,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TOKEN_PRIVILEGES {
    pub PrivilegeCount: DWORD,
    pub Privileges: [LUID_AND_ATTRIBUTES; 1],
}

#[cfg_attr(windows, link(name = "kernel32"))]
unsafe extern "system" {
    pub fn GetCurrentProcessToken() -> HANDLE;
}

#[cfg_attr(windows, link(name = "advapi32"))]
unsafe extern "system" {
    pub fn OpenProcessToken(
        ProcessToken: HANDLE,
        DesiredAccess: DWORD,
        TokenHandle: *mut HANDLE,
    ) -> BOOL;
    pub fn LookupPrivilegeValueW(lpSystemName: LPCWSTR, lpName: LPCWSTR, lpLuid: *mut LUID)
    -> BOOL;
    pub fn AdjustTokenPrivileges(
        TokenHandle: HANDLE,
        DisableAllPrivileges: BOOL,
        NewState: *const TOKEN_PRIVILEGES,
        BufferLength: DWORD,
        PreviousState: *mut TOKEN_PRIVILEGES,
        ReturnLength: *mut DWORD,
    ) -> BOOL;
}

// ═══════════════════════════════════════════════════════════════════════════════
// Device identity — SetupAPI device-property access (DEVPKEY_Device_ContainerId)
// ═══════════════════════════════════════════════════════════════════════════════

pub type HDEVINFO = HANDLE;
pub type DEVPROPTYPE = DWORD;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DEVPROPKEY {
    pub fmtid: GUID,
    pub pid: DWORD,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SP_DEVINFO_DATA {
    pub cbSize: DWORD,
    pub ClassGuid: GUID,
    pub DevInst: DWORD,
    pub Reserved: usize,
}

pub const DIGCF_PRESENT: DWORD = 0x0000_0002;
pub const SPDRP_HARDWAREID: DWORD = 0x0000_0001;

/// HID device class GUID {745A17A0-74D3-11D0-B6FE-00A0C90F57DA} (devguid.h).
pub const GUID_DEVCLASS_HIDCLASS: GUID = GUID {
    data1: 0x745A17A0,
    data2: 0x74D3,
    data3: 0x11D0,
    data4: [0xB6, 0xFE, 0x00, 0xA0, 0xC9, 0x0F, 0x57, 0xDA],
};

/// DEVPKEY_Device_ContainerId — {8C7ED206-3F8A-4827-B3AB-AE9E1FAEFC6C}, pid 2
/// (devpkey.h, verified against mingw-w64 headers 2026-08-31). Its value is a
/// GUID (16 bytes).
pub const DEVPKEY_Device_ContainerId: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID {
        data1: 0x8C7ED206,
        data2: 0x3F8A,
        data3: 0x4827,
        data4: [0xB3, 0xAB, 0xAE, 0x9E, 0x1F, 0xAE, 0xFC, 0x6C],
    },
    pid: 2,
};

// setupapi import live in the host exe only (see cfg_attr on the notification
// block above).
#[cfg_attr(windows, link(name = "setupapi"))]
unsafe extern "system" {
    pub fn SetupDiGetClassDevsW(
        ClassGuid: *const GUID,
        Enumerator: LPCWSTR,
        hwndParent: HWND,
        Flags: DWORD,
    ) -> HDEVINFO;
    pub fn SetupDiEnumDeviceInfo(
        DeviceInfoSet: HDEVINFO,
        MemberIndex: DWORD,
        DeviceInfoData: *mut SP_DEVINFO_DATA,
    ) -> BOOL;
    pub fn SetupDiGetDeviceRegistryPropertyW(
        DeviceInfoSet: HDEVINFO,
        DeviceInfoData: *mut SP_DEVINFO_DATA,
        Property: DWORD,
        PropertyRegDataType: *mut DWORD,
        PropertyBuffer: *mut u8,
        PropertyBufferSize: DWORD,
        RequiredSize: *mut DWORD,
    ) -> BOOL;
    pub fn SetupDiGetDevicePropertyW(
        DeviceInfoSet: HDEVINFO,
        DeviceInfoData: *mut SP_DEVINFO_DATA,
        PropertyKey: *const DEVPROPKEY,
        PropertyType: *mut DEVPROPTYPE,
        PropertyBuffer: *mut u8,
        PropertyBufferSize: DWORD,
        RequiredSize: *mut DWORD,
        Flags: DWORD,
    ) -> BOOL;
    pub fn SetupDiGetDeviceInstanceIdW(
        DeviceInfoSet: HDEVINFO,
        DeviceInfoData: *mut SP_DEVINFO_DATA,
        DeviceInstanceId: LPWSTR,
        DeviceInstanceIdSize: DWORD,
        RequiredSize: *mut DWORD,
    ) -> BOOL;
    pub fn SetupDiDestroyDeviceInfoList(DeviceInfoSet: HDEVINFO) -> BOOL;
}

// ═══════════════════════════════════════════════════════════════════════════════
// Win32 system event helpers (sleep, restart, shutdown)
// ═══════════════════════════════════════════════════════════════════════════════

pub const EWX_LOGOFF: u32 = 0;
pub const EWX_SHUTDOWN: u32 = 1;
pub const EWX_REBOOT: u32 = 2;
pub const EWX_FORCE: u32 = 4;
pub const SHTDN_REASON_MAJOR_OTHER: u32 = 0x00000000;
pub const SHTDN_REASON_MINOR_OTHER: u32 = 0x00000000;
pub const SHTDN_REASON_FLAG_PLANNED: u32 = 0x80000000;

#[cfg_attr(windows, link(name = "user32"))]
unsafe extern "system" {
    pub fn ExitWindowsEx(uFlags: u32, dwReason: u32) -> i32;
}

// powrprof.dll — BOOLEAN (1-byte) params and return, matching the C ABI.
#[cfg_attr(windows, link(name = "powrprof"))]
unsafe extern "system" {
    pub fn SetSuspendState(bHibernate: bool, bForce: bool, bWakeupEventsDisabled: bool) -> bool;
}

// HID device interface GUID: {4D1E55B2-F16F-11CF-88CB-001111000030}
pub const GUID_DEVINTERFACE_HID: GUID = GUID {
    data1: 0x4D1E55B2,
    data2: 0xF16F,
    data3: 0x11CF,
    data4: [0x88, 0xCB, 0x00, 0x11, 0x11, 0x00, 0x00, 0x30],
};

// ═══════════════════════════════════════════════════════════════════════════════
// Named pipes + generic handle I/O (kernel32) — the Windows control plane
// transport (replaces the macOS Unix socket; same NDJSON 1.0 protocol).
// ═══════════════════════════════════════════════════════════════════════════════

pub const PIPE_ACCESS_DUPLEX: DWORD = 0x0000_0003;
pub const FILE_FLAG_FIRST_PIPE_INSTANCE: DWORD = 0x0008_0000;
pub const PIPE_TYPE_BYTE: DWORD = 0x0000_0000;
pub const PIPE_READMODE_BYTE: DWORD = 0x0000_0000;
pub const PIPE_WAIT: DWORD = 0x0000_0000;
pub const PIPE_UNLIMITED_INSTANCES: DWORD = 255;
pub const FILE_ATTRIBUTE_NORMAL: DWORD = 0x0000_0080;
pub const ERROR_FILE_NOT_FOUND: DWORD = 2;
pub const ERROR_PIPE_BUSY: DWORD = 231;
pub const ERROR_PIPE_CONNECTED: DWORD = 535;
pub const ERROR_BROKEN_PIPE: DWORD = 109;
pub const ERROR_NO_DATA: DWORD = 232;
pub const SECURITY_DESCRIPTOR_REVISION: DWORD = 1;
pub const DUPLICATE_SAME_ACCESS: DWORD = 0x0000_0002;
pub const SYNCHRONIZE: DWORD = 0x0010_0000;
pub const MUTEX_ALL_ACCESS: DWORD = 0x001F_0001;
pub const WAIT_OBJECT_0: DWORD = 0;
pub const WAIT_ABANDONED: DWORD = 0x0000_0080;
pub const WAIT_TIMEOUT: DWORD = 0x0000_0102;
pub const ERROR_ALREADY_EXISTS: DWORD = 183;
pub const INFINITE: DWORD = 0xFFFF_FFFF;

#[repr(C)]
pub struct SECURITY_ATTRIBUTES {
    pub nLength: DWORD,
    pub lpSecurityDescriptor: *mut std::ffi::c_void,
    pub bInheritHandle: BOOL,
}

#[cfg_attr(windows, link(name = "kernel32"))]
#[cfg_attr(windows, link(name = "advapi32"))]
unsafe extern "system" {
    pub fn CreateNamedPipeW(
        lpName: LPCWSTR,
        dwOpenMode: DWORD,
        dwPipeMode: DWORD,
        nMaxInstances: DWORD,
        nOutBufferSize: DWORD,
        nInBufferSize: DWORD,
        nDefaultTimeOut: DWORD,
        lpSecurityAttributes: *mut SECURITY_ATTRIBUTES,
    ) -> HANDLE;
    pub fn ConnectNamedPipe(hNamedPipe: HANDLE, lpOverlapped: *mut std::ffi::c_void) -> BOOL;
    pub fn DisconnectNamedPipe(hNamedPipe: HANDLE) -> BOOL;
    pub fn ReadFile(
        hFile: HANDLE,
        lpBuffer: *mut std::ffi::c_void,
        nNumberOfBytesToRead: DWORD,
        lpNumberOfBytesRead: *mut DWORD,
        lpOverlapped: *mut std::ffi::c_void,
    ) -> BOOL;
    pub fn WriteFile(
        hFile: HANDLE,
        lpBuffer: *const std::ffi::c_void,
        nNumberOfBytesToWrite: DWORD,
        lpNumberOfBytesWritten: *mut DWORD,
        lpOverlapped: *mut std::ffi::c_void,
    ) -> BOOL;
    pub fn FlushFileBuffers(hFile: HANDLE) -> BOOL;
    pub fn DuplicateHandle(
        hSourceProcessHandle: HANDLE,
        hSourceHandle: HANDLE,
        hTargetProcessHandle: HANDLE,
        lpTargetHandle: *mut HANDLE,
        dwDesiredAccess: DWORD,
        bInheritHandle: BOOL,
        dwOptions: DWORD,
    ) -> BOOL;
    pub fn GetCurrentProcess() -> HANDLE;
    pub fn CreateMutexW(
        lpMutexAttributes: *mut SECURITY_ATTRIBUTES,
        bInitialOwner: BOOL,
        lpName: LPCWSTR,
    ) -> HANDLE;
    pub fn ReleaseMutex(hMutex: HANDLE) -> BOOL;
    pub fn WaitForSingleObject(hHandle: HANDLE, dwMilliseconds: DWORD) -> DWORD;
    pub fn Sleep(dwMilliseconds: DWORD);
    // advapi32: SDDL string → SECURITY_DESCRIPTOR for the pipe ACL.
    pub fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        StringSecurityDescriptor: LPCWSTR,
        StringSDRevision: DWORD,
        SecurityDescriptor: *mut *mut std::ffi::c_void,
        SecurityDescriptorSize: *mut DWORD,
    ) -> BOOL;
    pub fn LocalFree(hMem: HANDLE) -> HANDLE;
}
