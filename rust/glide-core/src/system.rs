// Pure-Rust Windows OS primitives for glide-app:
// - DPAPI encryption/decryption (replaces Electron safeStorage)
// - Multi-monitor enumeration & per-monitor GDI capture + clipboard PNG copy
// - Direct Win32 input (click, double_click, right_click, move, scroll, type, chord)
// - Foreground window, process name, input takeover polling
// - Window capture exclusion (WDA_EXCLUDEFROMCAPTURE)
// - Windows Run-at-login registry toggle
#![cfg(windows)]

use crate::lang::t;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use jpeg_encoder::{ColorType, Encoder};
use serde::{Deserialize, Serialize};
use std::mem::{size_of, zeroed};
use std::ptr;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, GlobalFree, LocalFree, BOOL, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HWND, LPARAM, POINT, RECT, WAIT_OBJECT_0,
};
use windows_sys::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CLOAK, DWMWA_CLOAKED, DWM_CLOAKED_SHELL,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    EnumDisplayMonitors, GetDC, GetDIBits, GetDeviceCaps, GetMonitorInfoW, MonitorFromPoint,
    MonitorFromWindow, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC, HMONITOR,
    LOGPIXELSX, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTONULL, SRCCOPY,
};
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
};
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
    SECURITY_ATTRIBUTES, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows_sys::Win32::System::StationsAndDesktops::{CloseDesktop, OpenInputDesktop, DESKTOP_READOBJECTS};
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, CreateEventW, CreateMutexW, GetCurrentThreadId, OpenEventW, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, MapVirtualKeyW, SendInput, VkKeyScanExW, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE,
    KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSEEVENTF_WHEEL,
    MOUSEINPUT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, ClipCursor, EnumChildWindows, EnumWindows, GetClassNameW, GetCursorPos, GetForegroundWindow,
    GetAncestor, GetGUIThreadInfo, GetSystemMetrics, GetWindow, SM_SWAPBUTTON, GetWindowLongW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SendMessageTimeoutW,
    SetCursorPos, SetForegroundWindow, SetWindowDisplayAffinity, SetWindowLongW, SetWindowPos, ShowWindow, ShowWindowAsync,
    WindowFromPoint, GA_ROOT, GA_ROOTOWNER, GUITHREADINFO, GWL_EXSTYLE, GWL_STYLE, GW_OWNER, HWND_TOPMOST, SMTO_ABORTIFHUNG, SW_HIDE, SW_RESTORE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, ASFW_ANY, WDA_EXCLUDEFROMCAPTURE, WM_NULL, WS_CAPTION, WS_EX_APPWINDOW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_THICKFRAME,
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct MonitorRect {
    pub index: usize,
    pub primary: bool,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub work_x: i32,
    pub work_y: i32,
    pub work_width: i32,
    pub work_height: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrontApp {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub pid: u32,
}

#[derive(Debug, Clone)]
pub struct WindowInfo {
    pub hwnd: u64,
    pub pid: u32,
    pub exe_name: String,
    /// The whole path of its program file.
    pub path: String,
    pub title: String,
    pub minimized: bool,
    pub monitor_index: usize,
    /// It has a title bar or edges to drag, or covers the whole screen. A splash
    /// screen doesn't.
    pub framed: bool,
    /// It stays in front of the ordinary ones, whichever is used. Windows lists those first.
    pub on_top: bool,
}

impl WindowInfo {
    /// The id of the app it belongs to, when Windows knows.
    pub fn app_id(&self) -> Option<String> {
        crate::shell::window_app_id(self.hwnd)
            .or_else(|| crate::shell::process_app_id(self.pid))
            // Windows shows some apps from the Store inside a program of its own.
            .or_else(|| crate::shell::process_app_id(process_inside(self.hwnd)?))
    }

    /// Maybe only a splash screen that goes away.
    pub fn looks_unfinished(&self) -> bool {
        !self.framed && !self.minimized
    }
}

pub fn set_dpi_aware() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Primary display DPI scale factor (e.g. 1.0 at 96 DPI, 1.25 at 120 DPI, 1.5 at 144 DPI).
pub fn primary_dpi_scale() -> f32 {
    set_dpi_aware();
    unsafe {
        let dc = GetDC(ptr::null_mut());
        if dc.is_null() {
            return 1.0;
        }
        let dpi = GetDeviceCaps(dc, LOGPIXELSX as i32);
        ReleaseDC(ptr::null_mut(), dc);
        if dpi > 0 {
            (dpi as f32 / 96.0).clamp(1.0, 4.0)
        } else {
            1.0
        }
    }
}

pub fn exclude_window_from_capture(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe { SetWindowDisplayAffinity(hwnd as HWND, WDA_EXCLUDEFROMCAPTURE) != 0 }
}

/// Apply native Windows 11 rounded corners, shadow, dark titlebar hint, and subtle hairline border.
pub fn apply_window_chrome(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let h = hwnd as HWND;
        let round: u32 = DWMWCP_ROUND as u32;
        let _ = DwmSetWindowAttribute(
            h,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &round as *const u32 as *const _,
            size_of::<u32>() as u32,
        );
        let dark: u32 = 1;
        let _ = DwmSetWindowAttribute(
            h,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            &dark as *const u32 as *const _,
            size_of::<u32>() as u32,
        );
        // Subtle sea-ink hairline border (#2c4c56 in COLORREF 0x00BBGGRR)
        let border_color: u32 = 0x0056_4C2C;
        let _ = DwmSetWindowAttribute(
            h,
            DWMWA_BORDER_COLOR as u32,
            &border_color as *const u32 as *const _,
            size_of::<u32>() as u32,
        );
    }
}

// --- Multi-monitor enumeration ---

unsafe extern "system" fn monitor_enum_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let list = &mut *(lparam as *mut Vec<MonitorRect>);
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(hmon, &mut mi) != 0 {
        let r = mi.rcMonitor;
        let w = mi.rcWork;
        let idx = list.len();
        list.push(MonitorRect {
            index: idx,
            primary: (mi.dwFlags & 1) != 0, // MONITORINFOF_PRIMARY == 1
            x: r.left,
            y: r.top,
            width: r.right - r.left,
            height: r.bottom - r.top,
            work_x: w.left,
            work_y: w.top,
            work_width: w.right - w.left,
            work_height: w.bottom - w.top,
        });
    }
    1
}

pub fn enum_monitors() -> Vec<MonitorRect> {
    set_dpi_aware();
    let mut list: Vec<MonitorRect> = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            ptr::null_mut(),
            ptr::null(),
            Some(monitor_enum_cb),
            &mut list as *mut Vec<MonitorRect> as LPARAM,
        );
    }
    // Keep primary display first (index 0 = screen 1), matching user expectations.
    list.sort_by_key(|m| (!m.primary, m.x, m.y));
    for (i, m) in list.iter_mut().enumerate() {
        m.index = i;
    }
    if list.is_empty() {
        let w = unsafe { GetSystemMetrics(0) }.max(1);
        let h = unsafe { GetSystemMetrics(1) }.max(1);
        list.push(MonitorRect {
            index: 0,
            primary: true,
            x: 0,
            y: 0,
            width: w,
            height: h,
            work_x: 0,
            work_y: 0,
            work_width: w,
            work_height: h,
        });
    }
    list
}

/// How much larger than 96 DPI things are on this screen.
pub fn monitor_scale(mon: MonitorRect) -> f32 {
    let (mut x, mut y) = (0u32, 0u32);
    unsafe {
        let middle = POINT { x: mon.x + mon.width / 2, y: mon.y + mon.height / 2 };
        let monitor = MonitorFromPoint(middle, MONITOR_DEFAULTTONEAREST);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) != 0 {
            return 1.0;
        }
    }
    (x as f32 / 96.0).clamp(1.0, 4.0)
}

/// The screen that a place is on.
pub fn monitor_at(x: i32, y: i32) -> Option<MonitorRect> {
    enum_monitors().into_iter().find(|m| (m.x..m.x + m.width).contains(&x) && (m.y..m.y + m.height).contains(&y))
}

/// Windows' own desktop, with its icons. It covers all of the screens.
pub fn is_desktop(hwnd: u64) -> bool {
    hwnd != 0 && matches!(window_class(hwnd as usize as HWND).as_str(), "Progman" | "WorkerW")
}

pub fn monitor_for_window(hwnd: u64) -> Option<MonitorRect> {
    if hwnd == 0 {
        return None;
    }
    let hmon = unsafe { MonitorFromWindow(hwnd as usize as HWND, MONITOR_DEFAULTTONULL) };
    if hmon.is_null() {
        return None;
    }
    let mut mi: MONITORINFO = unsafe { zeroed() };
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(hmon, &mut mi) } == 0 {
        return None;
    }
    let r = mi.rcMonitor;
    let mons = enum_monitors();
    mons.into_iter().find(|m| {
        m.x == r.left
            && m.y == r.top
            && m.width == (r.right - r.left)
            && m.height == (r.bottom - r.top)
    })
}

// --- Windows DPAPI secret storage (replaces Electron safeStorage) ---

const MAX_DPAPI_B64: usize = 1024 * 1024;

fn zero_slice(buf: &mut [u8]) {
    for b in buf {
        unsafe { ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

pub fn dpapi_encrypt(plaintext: &str) -> Result<String, &'static str> {
    if plaintext.is_empty() {
        return Ok(String::new());
    }
    let bytes = plaintext.as_bytes();
    let cb_data = u32::try_from(bytes.len())
        .map_err(|_| t("Secret is too large to encrypt.", "Hemligheten är för stor för att krypteras."))?;
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: cb_data,
        pbData: bytes.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return Err(t("Windows DPAPI encryption failed.", "Windows kunde inte kryptera."));
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let encoded = STANDARD.encode(slice);
    unsafe {
        LocalFree(out_blob.pbData as _);
    }
    Ok(encoded)
}

pub fn dpapi_decrypt(ciphertext_b64: &str) -> Result<String, &'static str> {
    if ciphertext_b64.is_empty() {
        return Ok(String::new());
    }
    if ciphertext_b64.len() > MAX_DPAPI_B64 {
        return Err(t("Invalid encrypted secret.", "Den krypterade nyckeln är skadad."));
    }
    let raw = STANDARD
        .decode(ciphertext_b64)
        .map_err(|_| t("Invalid encrypted secret.", "Den krypterade nyckeln är skadad."))?;
    let cb_data = u32::try_from(raw.len())
        .map_err(|_| t("Invalid encrypted secret.", "Den krypterade nyckeln är skadad."))?;
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: cb_data,
        pbData: raw.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            ptr::null_mut(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return Err(t("Windows DPAPI decryption failed.", "Windows kunde inte läsa den krypterade nyckeln."));
    }
    let slice = unsafe { std::slice::from_raw_parts_mut(out_blob.pbData, out_blob.cbData as usize) };
    let mut copy = slice.to_vec();
    zero_slice(slice);
    unsafe {
        LocalFree(out_blob.pbData as _);
    }
    match String::from_utf8(copy) {
        Ok(text) => Ok(text),
        Err(e) => {
            copy = e.into_bytes();
            zero_slice(&mut copy);
            Err(t("Invalid UTF-8 secret.", "Den krypterade nyckeln är skadad."))
        }
    }
}

// --- Direct GDI multi-monitor screen capture & clipboard DIB copy ---

pub fn capture_rect_bgra(sx: i32, sy: i32, sw: i32, sh: i32) -> Result<Vec<u8>, &'static str> {
    if sw <= 0 || sh <= 0 {
        return Err(t("Invalid screen dimensions.", "Skärmens storlek gick inte att läsa."));
    }
    set_dpi_aware();
    unsafe {
        let screen_dc = GetDC(ptr::null_mut());
        if screen_dc.is_null() {
            return Err(t("Could not acquire screen DC.", "Skärmen gick inte att läsa."));
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(ptr::null_mut(), screen_dc);
            return Err(t("Could not create compatible DC.", "Skärmen gick inte att läsa."));
        }
        let bmp = CreateCompatibleBitmap(screen_dc, sw, sh);
        if bmp.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(ptr::null_mut(), screen_dc);
            return Err(t("Could not create bitmap.", "Skärmbilden fick inte plats i minnet."));
        }
        let old = SelectObject(mem_dc, bmp);
        let blt_ok = BitBlt(mem_dc, 0, 0, sw, sh, screen_dc, sx, sy, SRCCOPY) != 0;

        let mut buf = vec![0u8; (sw as usize) * (sh as usize) * 4];
        let mut ok = false;
        if blt_ok {
            let mut bi: BITMAPINFO = zeroed();
            bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = sw;
            bi.bmiHeader.biHeight = -sh;
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB;
            ok = GetDIBits(
                mem_dc,
                bmp,
                0,
                sh as u32,
                buf.as_mut_ptr() as *mut _,
                &mut bi,
                DIB_RGB_COLORS,
            ) == sh;
        }
        SelectObject(mem_dc, old);
        DeleteObject(bmp);
        DeleteDC(mem_dc);
        ReleaseDC(ptr::null_mut(), screen_dc);
        if ok {
            Ok(buf)
        } else {
            Err(t("Screen capture failed.", "Skärmbilden misslyckades."))
        }
    }
}

pub fn capture_monitor_jpeg(mon: MonitorRect, quality: u8) -> Result<String, &'static str> {
    let bgra = capture_rect_bgra(mon.x, mon.y, mon.width, mon.height)?;
    crate::zoom::encode_bgra_jpeg(
        &bgra,
        mon.width as usize,
        mon.height as usize,
        0,
        0,
        mon.width as usize,
        mon.height as usize,
        quality,
    )
    .ok_or(t("JPEG encoding failed.", "Skärmbilden kunde inte sparas."))
}

/// The screen as an AI gets to see it.
pub fn see_monitor(mon: MonitorRect) -> Result<crate::look::Seen, &'static str> {
    let bgra = capture_rect_bgra(mon.x, mon.y, mon.width, mon.height)?;
    let (w, h) = (mon.width as usize, mon.height as usize);
    crate::zoom::scale_bgra(&bgra, w, h, 0, 0, w, h)
        .map(|picture| crate::look::Seen { screen: mon.index, windows: Default::default(), picture })
        .ok_or(t("Screen capture failed.", "Skärmbilden misslyckades."))
}

/// Part of the screen, enlarged so that an AI can see what is small.
pub fn look_closer(mon: MonitorRect, area: crate::look::Area) -> Option<crate::imgcodec::DecodedRgb> {
    let bgra = capture_rect_bgra(mon.x, mon.y, mon.width, mon.height).ok()?;
    let (w, h) = (mon.width as usize, mon.height as usize);
    let part = |start: f64, whole: usize| (start * whole as f64 / 1000.0).round() as usize;
    let (cw, ch) = (part(area.size, w), part(area.size, h));
    if cw == 0 || ch == 0 {
        return None;
    }
    let (x, y) = (part(area.x, w).min(w.saturating_sub(cw)), part(area.y, h).min(h.saturating_sub(ch)));
    crate::zoom::scale_bgra_by(&bgra, w, h, x, y, cw, ch, 1280.0 / cw.max(ch).max(1) as f64)
}

/// A quick look, only to notice changes.
pub fn glance_at(mon: MonitorRect) -> Option<crate::look::Glance> {
    let bgra = capture_rect_bgra(mon.x, mon.y, mon.width, mon.height).ok()?;
    crate::look::Glance::of(&bgra, mon.width as usize, mon.height as usize)
}

/// What is right at a place, about as large as a button.
pub fn patch_at(x: i32, y: i32) -> Option<crate::look::Patch> {
    capture_rect_bgra(x - 48, y - 16, 96, 32).ok().map(crate::look::Patch)
}

/// The screen from the top to the bottom, in a narrow part around a place.
pub fn strip_at(mon: MonitorRect, x: i32) -> Option<crate::look::Strip> {
    let wide = (crate::look::Strip::WIDTH as i32).min(mon.width);
    let left = (x - wide / 2).clamp(mon.x, mon.x + mon.width - wide);
    capture_rect_bgra(left, mon.y, wide, mon.height).ok().map(|bgra| crate::look::Strip::of(&bgra, wide as usize))
}

/// How many times something new has come into the clipboard. It says nothing about what that is.
pub fn times_copied() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Copy a screen region (in 0..1000 coordinates of `mon`) to the Windows clipboard as CF_DIB.
pub fn copy_region_to_clipboard(
    mon: MonitorRect,
    rx: f64,
    ry: f64,
    rw: f64,
    rh: f64,
) -> Result<(), &'static str> {
    if mon.width <= 0
        || mon.height <= 0
        || !(rx.is_finite() && ry.is_finite() && rw.is_finite() && rh.is_finite())
    {
        return Err(t("Invalid screen region.", "Ogiltig del av skärmen."));
    }
    let left = (((mon.width as f64) * rx) / 1000.0)
        .floor()
        .clamp(0.0, (mon.width - 1) as f64) as i32;
    let top = (((mon.height as f64) * ry) / 1000.0)
        .floor()
        .clamp(0.0, (mon.height - 1) as f64) as i32;
    let width = (((mon.width as f64) * rw) / 1000.0)
        .floor()
        .clamp(1.0, (mon.width - left) as f64) as i32;
    let height = (((mon.height as f64) * rh) / 1000.0)
        .floor()
        .clamp(1.0, (mon.height - top) as f64) as i32;

    let bgra = capture_rect_bgra(mon.x + left, mon.y + top, width, height)?;

    // Build bottom-up 32-bit DIB for CF_DIB (8) BEFORE opening/emptying the clipboard.
    let header_size = size_of::<BITMAPINFOHEADER>();
    let pixel_bytes = bgra.len();
    let total = header_size
        .checked_add(pixel_bytes)
        .ok_or_else(|| t("Clipboard memory allocation failed.", "Bilden fick inte plats i urklipp."))?;

    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, total);
        if hmem.is_null() {
            return Err(t("Clipboard memory allocation failed.", "Bilden fick inte plats i urklipp."));
        }
        let ptr_mem = GlobalLock(hmem) as *mut u8;
        if ptr_mem.is_null() {
            GlobalFree(hmem);
            return Err(t("Clipboard lock failed.", "Urklipp gick inte att skriva till."));
        }
        let hdr = BITMAPINFOHEADER {
            biSize: header_size as u32,
            biWidth: width,
            biHeight: height, // positive = bottom-up DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: pixel_bytes as u32,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        ptr::copy_nonoverlapping(&hdr as *const _ as *const u8, ptr_mem, header_size);
        let row_bytes = (width as usize) * 4;
        for y in 0..(height as usize) {
            let src_row = (height as usize - 1 - y) * row_bytes;
            let dst_row = header_size + y * row_bytes;
            ptr::copy_nonoverlapping(bgra.as_ptr().add(src_row), ptr_mem.add(dst_row), row_bytes);
        }
        GlobalUnlock(hmem);
        if OpenClipboard(ptr::null_mut()) == 0 {
            GlobalFree(hmem);
            return Err(t("Could not open clipboard.", "Urklipp gick inte att öppna."));
        }
        EmptyClipboard();
        const CF_DIB: u32 = 8;
        let ok = !SetClipboardData(CF_DIB, hmem).is_null();
        CloseClipboard();
        if ok {
            Ok(())
        } else {
            GlobalFree(hmem);
            Err(t("Could not copy image to clipboard.", "Bilden kunde inte kopieras till urklipp."))
        }
    }
}

// --- Direct Win32 input & takeover polling ---

struct PollState {
    /// When the person last pressed something, as far as anyone has looked.
    pressed: Option<std::time::Instant>,
    latched_hangul: bool,
    latched_media: bool,
    mouse_down: u8,
    click_count: u64,
    keys_down: [u64; 4],
    stroke_count: u64,
}

impl PollState {
    const fn new() -> Self {
        Self {
            pressed: None,
            latched_hangul: false,
            latched_media: false,
            mouse_down: 0,
            click_count: 0,
            keys_down: [0; 4],
            stroke_count: 0,
        }
    }

    fn read_vk(&mut self, vk: i32) -> i16 {
        let state = unsafe { GetAsyncKeyState(vk) };
        let latched = match vk {
            0x15 => &mut self.latched_hangul,
            0xb3 => &mut self.latched_media,
            _ => return state,
        };
        if !*latched {
            return state;
        }
        if state < 0 && (state & 1) == 0 {
            return 0;
        }
        *latched = false;
        state
    }

    fn held(&mut self, vk: i32) -> i16 {
        let state = self.read_vk(vk);
        let bit = match vk {
            1 => Some(1u8 << 0),
            2 => Some(1u8 << 1),
            4 => Some(1u8 << 2),
            5 => Some(1u8 << 3),
            6 => Some(1u8 << 4),
            _ => None,
        };
        if let Some(b) = bit {
            if (state & 1) != 0 || (state < 0 && (self.mouse_down & b) == 0) {
                self.click_count += 1;
                self.pressed = Some(std::time::Instant::now());
            }
            if state < 0 {
                self.mouse_down |= b;
            } else {
                self.mouse_down &= !b;
            }
        }
        state
    }
}

impl PollState {
    /// The keys that write something and are down now, as one bit each.
    fn keys_now(&mut self) -> [u64; 4] {
        let mut now = [0u64; 4];
        for vk in keys_that_write() {
            if self.held(vk) < 0 {
                now[(vk as usize) >> 6] |= 1u64 << ((vk as usize) & 63);
            }
        }
        now
    }

    /// Count those that weren't down the last time.
    fn count_strokes(&mut self, now: [u64; 4]) {
        let new: u32 = now.iter().zip(self.keys_down).map(|(now, before)| (now & !before).count_ones()).sum();
        if new > 0 {
            self.stroke_count += u64::from(new);
            self.pressed = Some(std::time::Instant::now());
        }
        self.keys_down = now;
    }

    /// Those that are down now are for Glide, so take them back if they were counted.
    fn take_back(&mut self, now: [u64; 4]) {
        let counted: u32 = now.iter().zip(self.keys_down).map(|(now, before)| (now & before).count_ones()).sum();
        self.stroke_count = self.stroke_count.saturating_sub(u64::from(counted));
        (self.keys_down, self.pressed) = (now, None);
    }
}

static POLL: Mutex<PollState> = Mutex::new(PollState::new());

pub fn begin_input() {
    if let Ok(mut s) = POLL.lock() {
        s.latched_hangul = unsafe { GetAsyncKeyState(0x15) } < 0;
        s.latched_media = unsafe { GetAsyncKeyState(0xb3) } < 0;
    }
}

pub fn clicks_count() -> u64 {
    POLL.lock()
        .map(|mut s| {
            for b in [1, 2, 4, 5, 6] {
                s.held(b);
            }
            s.click_count
        })
        .unwrap_or(0)
}

pub fn strokes_count() -> u64 {
    POLL.lock()
        .map(|mut s| {
            let now = s.keys_now();
            s.count_strokes(now);
            s.stroke_count
        })
        .unwrap_or(0)
}

pub fn is_user_typing() -> bool {
    POLL.lock().is_ok_and(|mut s| keys_that_write().any(|vk| s.held(vk) < 0))
}

/// The keys that do something in an app when someone presses them. Ctrl, Shift, Alt
/// and Windows do nothing by themselves, and may be the beginning of Glide's own
/// shortcut. The keys for sound are for Windows.
fn keys_that_write() -> impl Iterator<Item = i32> {
    (8..223).filter(|vk| !matches!(vk, 0xc3..=0xda | 16..=18 | 91 | 92 | 0xa0..=0xa5 | 0xad..=0xb7))
}

/// Notice what the person presses, also between the times that someone needs to
/// know. Call it often while Glide works. What they press in Glide is meant for it.
pub fn notice_presses() {
    clicks_count();
    strokes_count();
    if active_window_pid() == std::process::id() {
        forget_presses();
    }
}

/// The person has just pressed Glide's own shortcut. That is no sign that they work
/// somewhere else.
pub fn pressed_for_glide() {
    if let Ok(mut s) = POLL.lock() {
        let now = s.keys_now();
        s.take_back(now);
    }
}

fn forget_presses() {
    if let Ok(mut s) = POLL.lock() {
        s.pressed = None;
    }
}

/// Whether the person pressed something a moment ago.
pub fn just_pressed() -> bool {
    let at = POLL.lock().ok().and_then(|s| s.pressed);
    at.is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(1))
}

pub fn is_user_pressing() -> bool {
    POLL.lock()
        .map(|mut s| [1, 2, 4].iter().any(|&b| s.held(b) < 0))
        .unwrap_or(false)
}

/// Whether the person holds down a key or a mouse button that would change what
/// Glide's own input means.
pub fn holds_something() -> bool {
    const SHIFT_CTRL_ALT_WIN_ENTER_SPACE_AND_MOUSE: [i32; 10] = [16, 17, 18, 91, 92, 13, 32, 1, 2, 4];
    SHIFT_CTRL_ALT_WIN_ENTER_SPACE_AND_MOUSE.iter().any(|vk| unsafe { GetAsyncKeyState(*vk) } < 0)
}

/// Wait until the person has let go of Ctrl, Shift, Alt, Windows, what they may have
/// answered Glide with, and the mouse buttons: a click with Ctrl held is another kind
/// of click. Blocks.
pub fn wait_for_free_keys(patience: std::time::Duration, stop: &dyn Fn() -> bool) {
    let began = std::time::Instant::now();
    while holds_something() && began.elapsed() < patience && !stop() {
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
}

/// Notices when the person uses the mouse or the keyboard, while Glide uses them too.
pub struct Hands {
    clicks: u64,
    strokes: u64,
    pointer: Option<(i32, i32)>,
}

/// What the person has done themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Used {
    Nothing,
    /// Only moved the mouse.
    Moved,
    /// Clicked or pressed a key.
    Pressed,
}

impl Hands {
    /// A hand that rests on a mouse moves it a little.
    const RESTS: i32 = 8;

    pub fn watch() -> Self {
        begin_input();
        Self { clicks: clicks_count(), strokes: strokes_count(), pointer: cursor_pixels().ok() }
    }

    /// All of it up to now was Glide itself, or has been dealt with.
    pub fn forget(&mut self) {
        *self = Self { clicks: clicks_count(), strokes: strokes_count(), pointer: cursor_pixels().ok() };
        forget_presses();
    }

    /// What has happened since then. A movement is only told once.
    pub fn used(&mut self) -> Used {
        if clicks_count() > self.clicks || strokes_count() > self.strokes || is_user_typing() {
            return Used::Pressed;
        }
        let now = cursor_pixels().ok();
        let far = |(a, b): ((i32, i32), (i32, i32))| (a.0 - b.0).abs().max((a.1 - b.1).abs()) > Self::RESTS;
        if self.pointer.zip(now).is_some_and(far) {
            self.pointer = now;
            return Used::Moved;
        }
        Used::Nothing
    }
}

pub fn active_window() -> u64 {
    unsafe { GetForegroundWindow() as usize as u64 }
}

/// The process that owns the window in front, or 0.
pub fn active_window_pid() -> u32 {
    let mut pid = 0u32;
    unsafe {
        let hwnd = GetForegroundWindow();
        if !hwnd.is_null() {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
    }
    pid
}

const ESCAPE: u16 = 27;
/// When Glide itself last pressed Escape.
static OWN_ESCAPE: Mutex<Option<std::time::Instant>> = Mutex::new(None);

fn note_own_escape() {
    if let Ok(mut at) = OWN_ESCAPE.lock() {
        *at = Some(std::time::Instant::now());
    }
}

/// True when the person presses Escape in any app. Glide's own Escape doesn't
/// count. Ask often: a short tap is only remembered until the next question.
pub fn escape_pressed() -> bool {
    let pressed = unsafe { GetAsyncKeyState(ESCAPE as i32) } != 0;
    pressed
        && OWN_ESCAPE.lock().is_ok_and(|at| {
            at.is_none_or(|t| t.elapsed() > std::time::Duration::from_millis(200))
        })
}

/// Whether a window is there to be seen. The Start menu and some closed apps keep
/// theirs, and Windows only stops showing it.
pub fn is_shown(hwnd: u64) -> bool {
    let hwnd = hwnd as usize as HWND;
    unsafe { IsWindowVisible(hwnd) != 0 && hidden_by_windows(hwnd) == 0 }
}

/// Take one of Glide's own windows away, or bring it back without giving it the
/// keyboard. Call it from the window's own thread.
///
/// It's cloaked: nobody sees it and clicks go through it, but for Windows it's still
/// there. A window that is really hidden is never asked to draw itself, so Glide's
/// would hear of nothing, and eframe 0.31 would go round and round waiting for it.
pub fn conceal(hwnd: u64, on: bool) {
    let hwnd = hwnd as usize as HWND;
    let cloak = || {
        let on = BOOL::from(on);
        unsafe { DwmSetWindowAttribute(hwnd, DWMWA_CLOAK as u32, &on as *const BOOL as *const _, size_of::<BOOL>() as u32) };
    };
    if on {
        cloak();
    }
    unsafe {
        // The taskbar and Alt+Tab only look at what kind of window it is when it
        // comes up, so it's hidden for a moment. The keyboard then goes to the window
        // that had it before, as when any window closes.
        ShowWindow(hwnd, SW_HIDE);
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let aside = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let style = if on { style & !WS_EX_APPWINDOW | aside } else { style & !aside | WS_EX_APPWINDOW };
        SetWindowLongW(hwnd, GWL_EXSTYLE, style as i32);
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
    }
    if !on {
        cloak();
    }
}

/// Windows lets the program that had the last input choose the window in front.
/// A mouse event that does nothing counts, and nobody notices it.
unsafe fn may_choose_front() {
    let nothing = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: zeroed() } };
    SendInput(1, &nothing, size_of::<INPUT>() as i32);
}

/// Let whatever is started now come to the front.
pub fn pass_on_front() {
    unsafe {
        may_choose_front();
        AllowSetForegroundWindow(ASFW_ANY);
    }
}

/// Wait until a window has handled what it was sent, but not for an app that hangs.
unsafe fn answers(hwnd: HWND) -> bool {
    let mut answer = 0;
    SendMessageTimeoutW(hwnd, WM_NULL, 0, 0, SMTO_ABORTIFHUNG, 250, &mut answer) != 0
}

/// Whether this is the only Glide that runs. Two of them would fight over the shortcut, the
/// microphone and the settings. When there is one already, it's asked to come up instead.
pub fn is_the_only_one(name: &str) -> bool {
    let (runs, comes_up) = (to_wide(&format!("Local\\{name} runs")), to_wide(&format!("Local\\{name} comes up")));
    unsafe {
        // Kept for as long as this one runs. One that runs as administrator lets nobody else
        // touch it.
        let mutex = CreateMutexW(ptr::null(), 0, runs.as_ptr());
        if !matches!(GetLastError(), ERROR_ALREADY_EXISTS | ERROR_ACCESS_DENIED) {
            return true;
        }
        if !mutex.is_null() {
            CloseHandle(mutex);
        }
        AllowSetForegroundWindow(ASFW_ANY);
        // It may only just have started itself.
        for _ in 0..30 {
            let event = OpenEventW(EVENT_MODIFY_STATE, 0, comes_up.as_ptr());
            if !event.is_null() {
                SetEvent(event);
                CloseHandle(event);
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    // It doesn't answer, so it's no help to anyone.
    true
}

/// Build a security descriptor granting only `SYNCHRONIZE | EVENT_MODIFY_STATE` to
/// authenticated users (and full access to the owner/SYSTEM/Administrators), with a
/// Medium integrity label so a normal second launch can signal an elevated instance
/// while Low-IL / AppContainer processes cannot hijack or modify the event.
unsafe fn with_signal_access<T>(make: impl FnOnce(*const SECURITY_ATTRIBUTES) -> T) -> Option<T> {
    const SDDL_REVISION_1: u32 = 1;
    let sddl = to_wide("D:(A;;0x00100002;;;AU)(A;;GA;;;OW)(A;;GA;;;SY)(A;;GA;;;BA)S:(ML;;NW;;;ME)");
    let mut sd = ptr::null_mut();
    if ConvertStringSecurityDescriptorToSecurityDescriptorW(
        sddl.as_ptr(),
        SDDL_REVISION_1,
        &mut sd,
        ptr::null_mut(),
    ) == 0
        || sd.is_null()
    {
        return None;
    }
    let out = make(&SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    });
    LocalFree(sd);
    Some(out)
}

/// Call `come_up` each time someone starts Glide although this one runs. They may do that also
/// when this one runs as administrator, so authenticated users in the session may signal it.
pub fn when_started_again(name: &str, come_up: impl Fn() + Send + 'static) {
    let comes_up = to_wide(&format!("Local\\{name} comes up"));
    std::thread::spawn(move || unsafe {
        let Some(event) = with_signal_access(|access| CreateEventW(access, 0, 0, comes_up.as_ptr())) else {
            return;
        };
        if event.is_null() {
            return;
        }
        while WaitForSingleObject(event, INFINITE) == WAIT_OBJECT_0 {
            come_up();
        }
        CloseHandle(event);
    });
}

/// Try once to put a window in front.
pub fn focus_window(hwnd: u64) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe {
        let h = hwnd as usize as HWND;
        if IsWindow(h) == 0 {
            return false;
        }
        if IsIconic(h) != 0 {
            // Doesn't wait for an app that hangs.
            ShowWindowAsync(h, SW_RESTORE);
        }
        if GetForegroundWindow() == h {
            return true;
        }
        may_choose_front();
        // The window comes forward a moment later, when its app gets to it.
        if SetForegroundWindow(h) != 0 && answers(h) && GetForegroundWindow() == h {
            return true;
        }
        // Windows said no. Sharing input with the window in front for a moment gets
        // past that, but an app that hangs would take Glide with it.
        let fg = GetForegroundWindow();
        if fg == h || !answers(h) || (!fg.is_null() && !answers(fg)) {
            return fg == h;
        }
        let fg_tid = if !fg.is_null() {
            GetWindowThreadProcessId(fg, ptr::null_mut())
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(h, ptr::null_mut());
        let cur_tid = GetCurrentThreadId();
        let attached_fg = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, 1) != 0;
        let attached_tgt = target_tid != 0
            && target_tid != cur_tid
            && target_tid != fg_tid
            && AttachThreadInput(cur_tid, target_tid, 1) != 0;
        BringWindowToTop(h);
        let _ = SetForegroundWindow(h);
        if attached_tgt {
            AttachThreadInput(cur_tid, target_tid, 0);
        }
        if attached_fg {
            AttachThreadInput(cur_tid, fg_tid, 0);
        }
        answers(h) && GetForegroundWindow() == h
    }
}

/// Put a window in front and make sure that it stays there. An app that has just
/// started may take a moment, and a dialog of its own may come first. Blocks.
pub fn bring_forward(hwnd: u64, stop: &dyn Fn() -> bool) -> bool {
    let began = std::time::Instant::now();
    let mut since: Option<std::time::Instant> = None;
    while began.elapsed() < std::time::Duration::from_millis(1500) && !stop() {
        if in_front(hwnd) {
            if since.get_or_insert_with(std::time::Instant::now).elapsed().as_millis() >= 120 {
                return true;
            }
        } else {
            since = None;
            focus_window(hwnd);
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    in_front(hwnd)
}

/// Whether Windows shows its own question about permission, on a screen of its own
/// that no app may look at.
pub fn is_asking_permission() -> bool {
    unsafe {
        let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desktop.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        CloseDesktop(desktop);
    }
    false
}

/// Wait until the window in front can take keys: its app answers, and something in
/// it has the keyboard. Some apps never say, so this gives up. Blocks.
pub fn wait_for_keys(patience: std::time::Duration, stop: &dyn Fn() -> bool) {
    let ready = || unsafe {
        let front = GetForegroundWindow();
        let thread = GetWindowThreadProcessId(front, ptr::null_mut());
        let mut info: GUITHREADINFO = zeroed();
        info.cbSize = size_of::<GUITHREADINFO>() as u32;
        thread != 0 && GetGUIThreadInfo(thread, &mut info) != 0 && !info.hwndFocus.is_null() && answers(front)
    };
    let began = std::time::Instant::now();
    while !ready() && began.elapsed() < patience && !stop() {
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
}

/// The window, or a dialog that belongs to it, is in front.
pub fn in_front(hwnd: u64) -> bool {
    let mut front = unsafe { GetForegroundWindow() };
    for _ in 0..4 {
        if front.is_null() {
            return false;
        }
        if front as usize as u64 == hwnd {
            return true;
        }
        front = unsafe { GetWindow(front, GW_OWNER) };
    }
    false
}

/// Whether a good part of a window is on a screen, also when most of it is on another one.
pub fn lies_on(window: u64, screen: usize) -> bool {
    let mut r: RECT = unsafe { zeroed() };
    let read = unsafe { GetWindowRect(window as usize as HWND, &mut r) } != 0;
    let size = |w: i32, h: i32| i64::from(w.max(0)) * i64::from(h.max(0));
    let Some(m) = enum_monitors().get(screen).copied().filter(|_| read) else { return false };
    let there = size(r.right.min(m.x + m.width) - r.left.max(m.x), r.bottom.min(m.y + m.height) - r.top.max(m.y));
    there * 4 >= size(r.right - r.left, r.bottom - r.top).max(1)
}

/// Whether some of Windows' own desktop can be seen on a screen.
pub fn shows_desktop(screen: usize) -> bool {
    /// So many places are looked at across, and down.
    const MANY: i32 = 12;
    let Some(m) = enum_monitors().get(screen).copied() else { return false };
    (0..MANY * MANY).any(|i| {
        let x = m.work_x + m.work_width * (2 * (i % MANY) + 1) / (2 * MANY);
        let y = m.work_y + m.work_height * (2 * (i / MANY) + 1) / (2 * MANY);
        is_desktop(window_at(x, y))
    })
}

/// The window that a dialog or the like belongs to in the end. Alt+Tab shows them as one.
pub fn root_owner(window: u64) -> u64 {
    match unsafe { GetAncestor(window as usize as HWND, GA_ROOTOWNER) } as usize as u64 {
        0 => window,
        root => root,
    }
}

/// Which program a window belongs to. The Start menu and the search count as one,
/// since they take over from each other. Empty when nobody can tell.
pub fn program_of(window: u64) -> String {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(window as usize as HWND, &mut pid) };
    let path = process_path(pid).unwrap_or_default().to_lowercase();
    let of_windows = ["searchhost.exe", "searchapp.exe", "startmenuexperiencehost.exe", "shellexperiencehost.exe"];
    match of_windows.contains(&path.rsplit('\\').next().unwrap_or("")) {
        true => "windows".into(),
        false => path,
    }
}

/// The whole path of a process's program file.
fn process_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let proc_h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc_h.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut sz = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(proc_h, 0, buf.as_mut_ptr(), &mut sz);
        CloseHandle(proc_h);
        (ok != 0 && sz > 0).then(|| String::from_utf16_lossy(&buf[..sz as usize]))
    }
}

/// The process of an app that is shown inside another program's window.
fn process_inside(hwnd: u64) -> Option<u32> {
    unsafe extern "system" fn other_process(child: HWND, found: LPARAM) -> BOOL {
        let (outside, inside) = &mut *(found as *mut (u32, u32));
        GetWindowThreadProcessId(child, inside);
        i32::from(*inside == *outside)
    }
    let hwnd = hwnd as usize as HWND;
    if window_class(hwnd) != "ApplicationFrameWindow" {
        return None;
    }
    let mut found = (0u32, 0u32);
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut found.0);
        found.1 = found.0;
        EnumChildWindows(hwnd, Some(other_process), &mut found as *mut (u32, u32) as LPARAM);
    }
    (found.1 != found.0).then_some(found.1)
}

/// Windows keeps the windows of some closed apps and of other virtual desktops,
/// without showing them. Then this isn't 0.
fn hidden_by_windows(hwnd: HWND) -> u32 {
    let mut hidden = 0u32;
    unsafe {
        DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as u32, &mut hidden as *mut u32 as *mut _, size_of::<u32>() as u32);
    }
    hidden
}

fn window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize]).trim().to_string()
    }
}

fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

/// The windows of apps that someone can see, the one in front first. Not Glide's
/// own, the taskbar or small tool windows.
pub fn list_windows(exclude_pid: u32) -> Vec<WindowInfo> {
    windows_of_apps(exclude_pid, 0)
}

/// The same on the person's other virtual desktops. Windows goes there when one of
/// them is brought forward.
pub fn list_windows_elsewhere(exclude_pid: u32) -> Vec<WindowInfo> {
    let hidden = windows_of_apps(exclude_pid, DWM_CLOAKED_SHELL);
    if hidden.is_empty() {
        return hidden;
    }
    // It hides apps that are only resting in the same way.
    let elsewhere = crate::shell::on_another_desktop(hidden.iter().map(|w| w.hwnd).collect());
    hidden.into_iter().filter(|w| elsewhere.contains(&w.hwnd)).collect()
}

fn windows_of_apps(exclude_pid: u32, hidden: u32) -> Vec<WindowInfo> {
    struct Ctx {
        exclude_pid: u32,
        hidden: u32,
        mons: Vec<(usize, RECT)>,
        out: Vec<WindowInfo>,
    }

    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam as *mut Ctx);
        if IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW) != 0 {
            return 1;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 || pid == ctx.exclude_pid {
            return 1;
        }
        let cls = window_class(hwnd);
        if matches!(
            cls.as_str(),
            "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Progman" | "WorkerW"
        ) {
            return 1;
        }
        let title = window_title(hwnd);
        if title.is_empty() || hidden_by_windows(hwnd) != ctx.hidden {
            return 1;
        }
        let minimized = IsIconic(hwnd) != 0;
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if !minimized
            && GetWindowRect(hwnd, &mut rect) != 0
            && (rect.right - rect.left < 120 || rect.bottom - rect.top < 80)
        {
            return 1;
        }
        let path = process_path(pid).unwrap_or_default();
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
        let mut monitor_index = 0usize;
        let mut covers = false;
        if !hmon.is_null() {
            let mut mi: MONITORINFO = zeroed();
            mi.cbSize = size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(hmon, &mut mi) != 0 {
                let all = mi.rcMonitor;
                covers = !minimized && rect.left <= all.left && rect.top <= all.top && rect.right >= all.right && rect.bottom >= all.bottom;
                if let Some((idx, _)) = ctx.mons.iter().find(|(_, r)| {
                    r.left == mi.rcMonitor.left
                        && r.top == mi.rcMonitor.top
                        && r.right == mi.rcMonitor.right
                        && r.bottom == mi.rcMonitor.bottom
                }) {
                    monitor_index = *idx;
                }
            }
        }
        ctx.out.push(WindowInfo {
            hwnd: hwnd as usize as u64,
            pid,
            exe_name: path.rsplit('\\').next().unwrap_or_default().to_string(),
            path,
            title,
            minimized,
            monitor_index,
            framed: covers || style & WS_THICKFRAME != 0 || style & WS_CAPTION == WS_CAPTION,
            on_top: ex_style & WS_EX_TOPMOST != 0,
        });
        1
    }

    let mons = enum_monitors()
        .into_iter()
        .map(|m| {
            (
                m.index,
                RECT {
                    left: m.x,
                    top: m.y,
                    right: m.x + m.width,
                    bottom: m.y + m.height,
                },
            )
        })
        .collect();
    let mut ctx = Ctx {
        exclude_pid,
        hidden,
        mons,
        out: Vec::new(),
    };
    unsafe {
        EnumWindows(Some(cb), &mut ctx as *mut Ctx as LPARAM);
    }
    ctx.out
}

pub fn is_taskbar_window(hwnd: u64) -> bool {
    if hwnd == 0 {
        return false;
    }
    let mut buf = [0u16; 32];
    let len = unsafe { GetClassNameW(hwnd as usize as HWND, buf.as_mut_ptr(), 32) };
    if len <= 0 {
        return false;
    }
    let name = String::from_utf16_lossy(&buf[..len as usize]);
    name == "Shell_TrayWnd" || name == "Shell_SecondaryTrayWnd"
}

pub fn front_app() -> Option<FrontApp> {
    app_of(active_window())
}

/// The app that a window belongs to.
pub fn app_of(window: u64) -> Option<FrontApp> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(window as usize as HWND, &mut pid) };
    app_from(&process_path(pid)?, &window_class(window as usize as HWND), pid)
}

fn app_from(path: &str, class: &str, pid: u32) -> Option<FrontApp> {
    let id = path.rsplit('\\').next().filter(|id| !id.is_empty())?.to_string();
    let name = match id.len().checked_sub(4).and_then(|at| id.split_at_checked(at)) {
        Some((name, end)) if end.eq_ignore_ascii_case(".exe") => name.to_string(),
        _ => id.clone(),
    };
    // What is written in a console runs there, whatever program it shows.
    let id = if class == "ConsoleWindowClass" { "conhost.exe".to_string() } else { id };
    Some(FrontApp { id, name, pid })
}

pub fn cursor_pixels() -> Result<(i32, i32), &'static str> {
    let mut p = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut p) } == 0 {
        return Err(t("Paused · The target changed. Ask again.", "Pausad. Målet ändrades. Be om det igen."));
    }
    Ok((p.x, p.y))
}

pub fn move_cursor(x: i32, y: i32) -> Result<(), &'static str> {
    if unsafe { SetCursorPos(x, y) } == 0 {
        return Err(t("Windows could not move the pointer.", "Windows kunde inte flytta pekaren."));
    }
    Ok(())
}

/// Keeps the pointer in one place for as long as this is kept, so that a hand on
/// the mouse can't turn a click into a drag.
struct Pinned;

impl Pinned {
    fn at(x: i32, y: i32) -> Self {
        unsafe { ClipCursor(&RECT { left: x, top: y, right: x + 1, bottom: y + 1 }) };
        Self
    }
}

impl Drop for Pinned {
    fn drop(&mut self) {
        unsafe { ClipCursor(ptr::null()) };
    }
}

/// Glide's windows, and what was added to their style to let clicks through.
pub struct LetThrough(Vec<(isize, i32)>);

/// Let input through Glide's own windows at these places for as long as this is
/// kept. Glide isn't in the pictures an AI gets, so an AI may well point at
/// something behind the bar.
pub fn let_through(places: &[(i32, i32)]) -> LetThrough {
    let mut changed = Vec::new();
    for &(x, y) in places {
        // Another one of them may lie below.
        for _ in 0..4 {
            unsafe {
                let hwnd = GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT);
                let mut pid = 0u32;
                if hwnd.is_null()
                    || GetWindowThreadProcessId(hwnd, &mut pid) == 0
                    || pid != std::process::id()
                    || changed.iter().any(|(seen, _)| *seen == hwnd as isize)
                {
                    break;
                }
                let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
                let added = (WS_EX_LAYERED | WS_EX_TRANSPARENT) as i32 & !style;
                changed.push((hwnd as isize, added));
                SetWindowLongW(hwnd, GWL_EXSTYLE, style | added);
            }
        }
    }
    LetThrough(changed)
}

impl Drop for LetThrough {
    fn drop(&mut self) {
        for (hwnd, added) in self.0.drain(..) {
            // The rest of the style may have changed since, if someone hid Glide.
            let h = hwnd as HWND;
            if unsafe { IsWindow(h) } != 0 {
                unsafe { SetWindowLongW(h, GWL_EXSTYLE, GetWindowLongW(h, GWL_EXSTYLE) & !added) };
            }
        }
    }
}

/// What Windows does with input it won't let through.
fn blocked() -> &'static str {
    t("Windows blocked input to this window.", "Windows släpper inte in klick och tangenter i det här fönstret.")
}

fn mouse(dx: i32, dy: i32, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn send(inputs: &[INPUT]) -> Result<(), &'static str> {
    let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    if sent == inputs.len() as u32 { Ok(()) } else { Err(blocked()) }
}

/// Move the pointer the way a mouse does, so the app under it notices.
fn glide_to(x: i32, y: i32) -> INPUT {
    let left = unsafe { GetSystemMetrics(76) } as f64;
    let top = unsafe { GetSystemMetrics(77) } as f64;
    let width = unsafe { GetSystemMetrics(78) }.max(1) as f64;
    let height = unsafe { GetSystemMetrics(79) }.max(1) as f64;
    let dx = (((x as f64 - left) * 65536.0) / width).ceil() as i32;
    let dy = (((y as f64 - top) * 65536.0) / height).ceil() as i32;
    mouse(dx, dy, 0xc001) // MOVE | ABSOLUTE | VIRTUALDESK
}

/// What came of a click.
#[derive(Debug, PartialEq, Eq)]
pub enum Clicked {
    Yes,
    /// Someone moved the mouse at the same time, so nothing was pressed.
    PersonMoves,
    /// `ready` said no, so nothing was pressed.
    NotNow,
}

/// What it's called to press and let go of the button that clicks, or the one that brings
/// up a menu. Someone may have swapped them, and then so has Windows.
fn buttons(right: bool) -> (u32, u32) {
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    if right != swapped { (8, 16) } else { (2, 4) }
}

/// Point at a place, rest there for a moment and click. What only shows up under
/// the pointer gets time to do so, and the press lasts long enough for every app
/// to see it. `ready` is asked just before the button goes down. Blocks.
pub fn send_click(
    x: i32,
    y: i32,
    right: bool,
    count: usize,
    rest: std::time::Duration,
    ready: &mut dyn FnMut() -> bool,
) -> Result<Clicked, &'static str> {
    /// As long as a quick finger.
    const PRESS: std::time::Duration = std::time::Duration::from_millis(35);
    const BETWEEN: std::time::Duration = std::time::Duration::from_millis(70);
    let (down, up) = buttons(right);
    send(&[glide_to(x, y)])?;
    std::thread::sleep(rest);
    if !ready() {
        return Ok(Clicked::NotNow);
    }
    let near = |(px, py): (i32, i32)| (px - x).abs() <= 2 && (py - y).abs() <= 2;
    if !cursor_pixels().is_ok_and(near) {
        return Ok(Clicked::PersonMoves);
    }
    let _pinned = Pinned::at(x, y);
    for n in 0..count {
        if n > 0 {
            std::thread::sleep(BETWEEN);
        }
        send(&[mouse(0, 0, down)])?;
        std::thread::sleep(PRESS);
        // The button must never stay down.
        send(&[mouse(0, 0, up)]).or_else(|_| send(&[mouse(0, 0, up)]))?;
    }
    Ok(Clicked::Yes)
}

/// How far a process may reach: Windows lets no input through to one that may
/// reach further. `Err` when it's kept from Glide, which it is for those.
fn integrity(pid: u32) -> Result<Option<u32>, ()> {
    unsafe {
        let refused = || if GetLastError() == ERROR_ACCESS_DENIED { Err(()) } else { Ok(None) };
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return refused();
        }
        let mut token = ptr::null_mut();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token) != 0;
        let why = if opened { Ok(None) } else { refused() };
        CloseHandle(process);
        if !opened {
            return why;
        }
        let (mut label, mut len) = ([0u64; 16], 0u32);
        let read = GetTokenInformation(token, TokenIntegrityLevel, label.as_mut_ptr().cast(), size_of_val(&label) as u32, &mut len) != 0;
        CloseHandle(token);
        if !read || (len as usize) < size_of::<TOKEN_MANDATORY_LABEL>() {
            return Ok(None);
        }
        let sid = (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
        if sid.is_null() {
            return Ok(None);
        }
        let count_ptr = GetSidSubAuthorityCount(sid);
        if count_ptr.is_null() {
            return Ok(None);
        }
        let parts = *count_ptr;
        if parts == 0 {
            return Ok(None);
        }
        let sub_ptr = GetSidSubAuthority(sid, u32::from(parts) - 1);
        Ok((!sub_ptr.is_null()).then(|| *sub_ptr))
    }
}

/// Whether Windows keeps clicks and keys from Glide away from a window, because
/// its app runs as administrator and Glide doesn't. Windows drops them without a word.
pub fn out_of_reach(hwnd: u64) -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd as usize as HWND, &mut pid) };
    if pid == 0 {
        return false;
    }
    match (integrity(std::process::id()), integrity(pid)) {
        (_, Err(())) => true,
        (Ok(Some(own)), Ok(Some(its))) => its > own,
        _ => false,
    }
}

/// The window at a place.
pub fn window_at(x: i32, y: i32) -> u64 {
    unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) as usize as u64 }
}

/// The middle of a window, in pixels.
pub fn middle_of(hwnd: u64) -> Option<(i32, i32)> {
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let read = unsafe { GetWindowRect(hwnd as usize as HWND, &mut r) } != 0;
    (read && r.right > r.left && r.bottom > r.top).then(|| ((r.left + r.right) / 2, (r.top + r.bottom) / 2))
}

/// Turn the wheel, down when `dy` is positive, until `stop` says so. 120 is one
/// notch, and many apps only understand whole ones. Blocks.
pub fn send_scroll(dy: i32, stop: &dyn Fn() -> bool) {
    const NOTCH: i32 = 120;
    let (mut left, way) = (dy.saturating_abs(), if dy < 0 { NOTCH } else { -NOTCH });
    while left > 0 && !stop() {
        let part = if left >= NOTCH { way } else { way.signum() * left };
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: part as u32,
                    dwFlags: MOUSEEVENTF_WHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let _ = send(&[input]);
        left = left.saturating_sub(NOTCH);
        std::thread::sleep(std::time::Duration::from_millis(12));
    }
}

/// Press the mouse button at one place, move to another and let go there. Calls
/// `on_frame` on the way, so Glide's own pointer can follow. `stop` ends it: then
/// Escape is pressed first, so that what is dragged goes back. Blocks.
pub fn send_drag(
    from: (i32, i32),
    to: (i32, i32),
    duration: std::time::Duration,
    stop: &dyn Fn() -> bool,
    on_frame: &mut dyn FnMut(i32, i32),
) -> Result<(), &'static str> {
    let pause = |ms: u64| std::thread::sleep(std::time::Duration::from_millis(ms));
    let (dx, dy) = ((to.0 - from.0) as f64, (to.1 - from.1) as f64);
    let place = |part: f64| (from.0 + (dx * part).round() as i32, from.1 + (dy * part).round() as i32);
    send(&[glide_to(from.0, from.1)])?;
    on_frame(from.0, from.1);
    pause(60);
    if stop() {
        return Err(t("Stopped by user.", "Stoppat."));
    }
    let (down, up) = buttons(false);
    send(&[mouse(0, 0, down)])?;
    pause(80);
    // Windows only calls it a drag after a few pixels, and some apps need to see them.
    let first = (8.0 / dx.hypot(dy).max(8.0)).min(1.0);
    for part in [first * 0.5, first] {
        let (x, y) = place(part);
        let _ = send(&[glide_to(x, y)]);
        pause(25);
    }
    let began = std::time::Instant::now();
    let mut stopped = false;
    loop {
        stopped |= stop();
        let t = (began.elapsed().as_secs_f64() / duration.as_secs_f64().max(0.05)).min(1.0);
        if stopped || t >= 1.0 {
            break;
        }
        // Slower towards the end.
        let (x, y) = place(first + (1.0 - first) * (1.0 - (1.0 - t).powi(3)));
        let _ = send(&[glide_to(x, y)]);
        on_frame(x, y);
        pause(12);
    }
    if stopped {
        let _ = send_chord("escape");
        pause(30);
    } else {
        // What it's dropped on needs a moment to notice.
        if dx != 0.0 || dy != 0.0 {
            let nudge_x = if dx == 0.0 { 0 } else { dx.signum() as i32 };
            let nudge_y = if dy == 0.0 { 0 } else { dy.signum() as i32 };
            let _ = send(&[glide_to(to.0 - nudge_x, to.1 - nudge_y)]);
            pause(40);
        }
        let _ = send(&[glide_to(to.0, to.1)]);
        on_frame(to.0, to.1);
        pause(150);
    }
    // The button must never stay down.
    let released = send(&[mouse(0, 0, up)]).or_else(|_| send(&[mouse(0, 0, up)]));
    if stopped {
        return Err(t("Stopped by user.", "Stoppat."));
    }
    released
}

fn send_vk(code: u16, down: bool, unicode: bool) -> Result<(), &'static str> {
    let extended = matches!(code, 33..=40 | 46 | 91 | 173..=179);
    // Which key on the keyboard it is. Some web pages only look at that.
    let place = if unicode { 0 } else { unsafe { MapVirtualKeyW(u32::from(code), MAPVK_VK_TO_VSC) as u16 } };
    let mut flags = if unicode {
        KEYEVENTF_UNICODE
    } else if extended {
        KEYEVENTF_EXTENDEDKEY
    } else {
        0
    };
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: if unicode { 0 } else { code },
                wScan: if unicode { code } else { place },
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    if unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) } != 1 {
        return Err(blocked());
    }
    Ok(())
}

/// The keys for a sign, as they are on the person's own keyboard: “/” is Shift and
/// 7 on a Swedish one. Only for a sign by itself. In a shortcut, its place counts.
fn keys_for_sign(chord: &str) -> Option<Vec<i32>> {
    let sign = match chord {
        "plus" => '+',
        _ => chord.chars().next().filter(|c| chord.len() == 1 && c.is_ascii_punctuation())?,
    };
    let found = unsafe {
        let front = GetWindowThreadProcessId(GetForegroundWindow(), ptr::null_mut());
        VkKeyScanExW(sign as u16, GetKeyboardLayout(front))
    };
    if found == -1 {
        return None;
    }
    let held = [(1, 16), (2, 17), (4, 18)].into_iter().filter(|(bit, _)| (found >> 8) & bit != 0).map(|(_, code)| code);
    Some(held.chain([i32::from(found & 0xff)]).collect())
}

pub fn send_chord(chord: &str) -> Result<(), &'static str> {
    let codes = keys_for_sign(chord)
        .or_else(|| crate::input_guard::windows_chord_codes(chord))
        .ok_or(t("Unsupported shortcut", "Kortkommandot stöds inte"))?;
    let escape = codes.contains(&(ESCAPE as i32));
    if escape {
        note_own_escape();
    }
    // Nobody may take these keys for the person's.
    let _not_theirs = POLL.lock();
    let mut held = Vec::with_capacity(codes.len());
    let mut press_err = None;
    for c in codes {
        if let Err(e) = send_vk(c as u16, true, false) {
            press_err = Some(e);
            break;
        }
        held.push(c as u16);
    }
    // As long as a quick finger. Some apps only look now and then.
    std::thread::sleep(std::time::Duration::from_millis(25));
    let mut release_err = None;
    for c in held.into_iter().rev() {
        if let Err(e) = send_vk(c, false, false) {
            release_err = release_err.or(Some(e));
        }
    }
    if escape {
        note_own_escape();
    }
    if let Some(e) = press_err.or(release_err) {
        return Err(e);
    }
    Ok(())
}

/// How many characters a text box gets at once. Stop is checked between each group.
const TYPED_AT_ONCE: usize = 16;

/// The first part of `text` to give a text box. A new line or a tab ends it, since
/// the app may do something with it before the next character comes.
fn first_group(text: &str) -> &str {
    let mut count = 0;
    for (at, ch) in text.char_indices() {
        count += 1;
        let end = at + ch.len_utf8();
        if ch == '\r' && text[end..].starts_with('\n') {
            return &text[..end + 1];
        }
        if count == TYPED_AT_ONCE || matches!(ch, '\n' | '\r' | '\t') {
            return &text[..end];
        }
    }
    text
}

/// One of Windows' own text boxes, and whether it has more than one line.
struct TextBox {
    hwnd: HWND,
    many_lines: bool,
}

/// The text box with the keyboard, when it's a kind that can be given text
/// directly. Not one that is read-only or only takes digits: the app decides
/// there, so it gets keys.
fn focused_text_box() -> Option<TextBox> {
    const ES_MULTILINE: u32 = 0x4;
    const ES_READONLY: u32 = 0x800;
    const ES_NUMBER: u32 = 0x2000;
    unsafe {
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), ptr::null_mut());
        let mut info: GUITHREADINFO = zeroed();
        info.cbSize = size_of::<GUITHREADINFO>() as u32;
        if thread == 0 || GetGUIThreadInfo(thread, &mut info) == 0 || info.hwndFocus.is_null() {
            return None;
        }
        let style = GetWindowLongW(info.hwndFocus, GWL_STYLE) as u32;
        (is_text_box(&window_class(info.hwndFocus)) && style & (ES_READONLY | ES_NUMBER) == 0)
            .then_some(TextBox { hwnd: info.hwndFocus, many_lines: style & ES_MULTILINE != 0 })
    }
}

fn is_text_box(class: &str) -> bool {
    let class = class.to_ascii_lowercase();
    class == "edit" || class.starts_with("richedit")
}

/// Put text where the cursor is, as typing would, and wait until it's there.
fn give_text(to: &TextBox, text: &str) -> Result<(), &'static str> {
    if text.contains('\0') {
        return Err(t("Text contains a NUL character.", "Texten innehåller ett ogiltigt nolltecken."));
    }
    const EM_REPLACESEL: u32 = 0xC2;
    let text = text.replace("\r\n", "\n").replace(['\n', '\r'], "\r\n");
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let mut answer = 0;
    // 1 lets the person undo it.
    let done = unsafe {
        SendMessageTimeoutW(to.hwnd, EM_REPLACESEL, 1, wide.as_ptr() as LPARAM, SMTO_ABORTIFHUNG, 2000, &mut answer)
    };
    if done == 0 {
        // It may still arrive, so it's never typed again.
        return Err(t("The app didn’t take the text. Check what was typed.", "Programmet tog inte emot texten. Kontrollera vad som skrevs."));
    }
    Ok(())
}

const ENTER: u16 = 13;
const TAB: u16 = 9;
const SHIFT: u16 = 16;

/// The key that `text` begins with, when that is no letter, and how many bytes it
/// takes. Browsers throw a new line and a tab away when they come as letters.
fn key_for(text: &str) -> Option<(u16, usize)> {
    match text.as_bytes().first()? {
        b'\r' if text[1..].starts_with('\n') => Some((ENTER, 2)),
        b'\r' | b'\n' => Some((ENTER, 1)),
        b'\t' => Some((TAB, 1)),
        _ => None,
    }
}

/// Whether Enter may send what is written in the window in front, and Tab go to a button
/// that does: on a web page, in a chat and in an editor with an AI of its own. There, Shift
/// and Enter makes a new line and sends nothing.
fn enter_may_send() -> bool {
    let app = front_app().map(|app| app.id).unwrap_or_default();
    if crate::controls::is_an_editor(&app) {
        // In a file with Python, that runs the line.
        let title = window_title(unsafe { GetForegroundWindow() }).to_lowercase();
        let is_python = title
            .split(|c: char| !(c.is_alphanumeric() || c == '.' || c == '_' || c == '-'))
            .any(|tok| tok.ends_with(".py") || tok.ends_with(".ipynb"));
        return !is_python;
    }
    crate::controls::is_a_chat(&app) || is_a_page()
}

/// Whether there is a web page in the window in front, in a browser or an app that is one. In
/// a box with one line there, Shift and Enter may send the form that it's in, too. An editor
/// has only a tiny hidden box, whatever is written in.
pub fn is_a_page() -> bool {
    unsafe extern "system" fn shows_one(child: HWND, found: LPARAM) -> BOOL {
        let page = window_class(child).starts_with("Chrome_");
        *(found as *mut bool) |= page;
        i32::from(!page)
    }
    let app = front_app().map(|app| app.id).unwrap_or_default();
    if crate::controls::is_a_terminal(&app) || crate::controls::is_a_chat(&app) || crate::controls::is_an_editor(&app) {
        return false;
    }
    let front = unsafe { GetForegroundWindow() };
    let class = window_class(front);
    let mut page = class.starts_with("Chrome_") || class == "MozillaWindowClass";
    if !page {
        unsafe { EnumChildWindows(front, Some(shows_one), &mut page as *mut bool as LPARAM) };
    }
    page
}

/// Type the first part of `text`, and say how many bytes of it that was. Call it
/// until nothing is left.
///
/// Notepad looks up each key too late and gets the wrong letters when they come
/// quickly, so Windows' own text boxes are given the text itself. Other apps get
/// one key at a time.
pub fn type_some(text: &str) -> Result<usize, &'static str> {
    let Some(first) = text.chars().next() else {
        return Ok(0);
    };
    if let Some(to) = focused_text_box() {
        let group = first_group(text);
        // In a box with one line, a new line or a tab is for the app.
        let group = if to.many_lines { group } else { group.trim_end_matches(['\n', '\r', '\t']) };
        if !group.is_empty() {
            return give_text(&to, group).map(|()| group.len());
        }
    }
    if let Some((key, len)) = key_for(text) {
        let quietly = enter_may_send();
        if quietly && key == TAB {
            for _ in 0..4 {
                send_vk(u16::from(b' '), true, true)?;
                send_vk(u16::from(b' '), false, true)?;
            }
            return Ok(len);
        }
        let _not_theirs = POLL.lock();
        if quietly {
            send_vk(SHIFT, true, false)?;
        }
        let pressed = send_vk(key, true, false).and_then(|()| send_vk(key, false, false));
        // Shift must never stay down.
        let released = if quietly { send_vk(SHIFT, false, false) } else { Ok(()) };
        return pressed.and(released).map(|()| len);
    }
    let mut buf = [0u16; 2];
    for &mut unit in first.encode_utf16(&mut buf) {
        send_vk(unit, true, true)?;
        send_vk(unit, false, true)?;
    }
    Ok(first.len_utf8())
}

/// Type `text` with a short pause after each part, until all of it is there or
/// `ends` says so. Returns how many bytes were typed, also when it failed. Blocks.
pub fn type_text(text: &str, pause: std::time::Duration, ends: &mut dyn FnMut() -> bool) -> (usize, Result<(), &'static str>) {
    let mut done = 0;
    while done < text.len() && !ends() {
        match type_some(&text[done..]) {
            Ok(typed) => done += typed,
            Err(why) => return (done, Err(why)),
        }
        std::thread::sleep(pause);
    }
    (done, Ok(()))
}

/// Let Windows open one of Glide's own links. Says what is wrong when that is known
/// soon enough for someone who has just pressed it.
fn open_link(what: &str) -> Result<(), String> {
    match crate::shell::open_with_windows(what).done(std::time::Duration::from_millis(500)) {
        Some(Err(why)) => Err(why.shown().to_string()),
        _ => Ok(()),
    }
}

/// Windows' own switch for which apps may use the microphone.
pub fn open_microphone_settings() -> Result<(), String> {
    open_link("ms-settings:privacy-microphone")
}

/// True when Windows itself is shown in Swedish.
pub fn windows_in_swedish() -> bool {
    const LANG_SWEDISH: u16 = 0x1d;
    let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    id & 0x3ff == LANG_SWEDISH
}

// --- Windows Open-at-Login registry entry ---

const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "Glide";

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn get_open_at_login() -> bool {
    let subkey = to_wide(RUN_SUBKEY);
    let val = to_wide(RUN_VALUE);
    unsafe {
        let mut hkey = ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let mut ty = 0u32;
        let mut sz = 0u32;
        let exists = RegQueryValueExW(
            hkey,
            val.as_ptr(),
            ptr::null_mut(),
            &mut ty,
            ptr::null_mut(),
            &mut sz,
        ) == 0;
        RegCloseKey(hkey);
        exists
    }
}

pub fn set_open_at_login(enabled: bool) -> Result<(), &'static str> {
    let subkey = to_wide(RUN_SUBKEY);
    let val = to_wide(RUN_VALUE);
    unsafe {
        let mut hkey = ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_WRITE, &mut hkey) != 0 {
            return Err(t("Could not open Windows startup registry key.", "Windows inställning för autostart gick inte att öppna."));
        }
        let status = if enabled {
            let exe = std::env::current_exe()
                .map_err(|_| t("Cannot find Glide executable.", "Glide hittar inte sin egen programfil."))?;
            let cmd = format!("\"{}\" --tray", exe.to_string_lossy());
            let wcmd = to_wide(&cmd);
            RegSetValueExW(
                hkey,
                val.as_ptr(),
                0,
                REG_SZ,
                wcmd.as_ptr() as *const u8,
                (wcmd.len() * 2) as u32,
            )
        } else {
            let r = RegDeleteValueW(hkey, val.as_ptr());
            if r == 2 { 0 } else { r } // ERROR_FILE_NOT_FOUND is OK
        };
        RegCloseKey(hkey);
        if status == 0 {
            Ok(())
        } else {
            Err(t("Could not update Windows startup setting.", "Windows inställning för autostart gick inte att ändra."))
        }
    }
}

/// Return `true` only for well-formed `https://` URLs with a host, without a user name or password and
/// without control/quote/whitespace chars.
pub fn is_safe_https_url(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > 2048 {
        return false;
    }
    if raw
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '"' || c == '\'' || c == '`')
    {
        return false;
    }
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    parsed.scheme() == "https" && parsed.has_host() && parsed.username().is_empty() && parsed.password().is_none()
}

/// Open a validated `https://` URL in the user's default browser.
pub fn open_https_url(raw: &str) -> Result<(), String> {
    if !is_safe_https_url(raw) {
        return Err(t("Refused to open unsafe URL.", "Adressen öppnades inte, för den är inte säker.").to_string());
    }
    open_link(raw)
}

/// Remove unused import warning for Encoder/ColorType if needed.
#[allow(dead_code)]
fn _keep_jpeg_types(_: Option<(Encoder<Vec<u8>>, ColorType)>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::{GetKernelObjectSecurity, GetSecurityDescriptorDacl, DACL_SECURITY_INFORMATION};

    #[test]
    fn a_sign_is_pressed_as_on_the_persons_own_keyboard() {
        let swedish = unsafe { GetKeyboardLayout(GetWindowThreadProcessId(GetForegroundWindow(), ptr::null_mut())) } as usize & 0xffff == 0x41d;
        if swedish {
            assert_eq!(keys_for_sign("/"), Some(vec![16, 55]), "Shift and 7");
            assert_eq!(keys_for_sign("="), Some(vec![16, 48]), "Shift and 0");
            assert_eq!(keys_for_sign("["), Some(vec![17, 18, 56]), "Alt Gr and 8");
        }
        assert!(keys_for_sign("plus").is_some() && keys_for_sign("/").is_some());
        for other in ["a", "7", "enter", "ctrl+/", "f5", ""] {
            assert_eq!(keys_for_sign(other), None, "{other}");
        }
    }

    /// Enter runs what is written there, also in Python and Node.
    #[test]
    fn a_console_is_a_terminal_whatever_is_in_it() {
        let app = |path: &str, class: &str| app_from(path, class, 1).map(|app| (app.id, app.name));
        assert_eq!(app(r"C:\Python\python.exe", "ConsoleWindowClass"), Some(("conhost.exe".into(), "python".into())));
        assert_eq!(app(r"C:\Python\pythonw.exe", "TkTopLevel"), Some(("pythonw.exe".into(), "pythonw".into())));
        assert!(crate::controls::classify_cost("press", Some("none"), Some("enter"), false, None, Some("conhost.exe")) == Some("run"));
    }

    #[test]
    fn a_second_glide_brings_up_the_first() {
        let brings_up = |name: &str| {
            let (tell, told) = std::sync::mpsc::channel();
            when_started_again(name, move || tell.send(()).unwrap());
            assert!(!is_the_only_one(name), "{name}");
            assert!(told.recv_timeout(std::time::Duration::from_secs(5)).is_ok(), "{name}");
        };
        let name = format!("Glide test {}", std::process::id());
        assert!(is_the_only_one(&name));
        brings_up(&name);
        // When the first one runs as administrator, Windows lets nobody else touch what it has made.
        let name = format!("Glide test {} as administrator", std::process::id());
        unsafe {
            let mut empty_sd = ptr::null_mut();
            assert!(ConvertStringSecurityDescriptorToSecurityDescriptorW(
                to_wide("D:").as_ptr(),
                1,
                &mut empty_sd,
                ptr::null_mut(),
            ) != 0);
            let access = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: empty_sd,
                bInheritHandle: 0,
            };
            let runs = to_wide(&format!("Local\\{name} runs"));
            assert!(!CreateMutexW(&access, 0, runs.as_ptr()).is_null());
            LocalFree(empty_sd);
        }
        brings_up(&name);
        // The event uses an explicit DACL (never a NULL DACL), while still letting anyone signal it.
        const READ_CONTROL: u32 = 0x2_0000;
        unsafe {
            let event = OpenEventW(READ_CONTROL, 0, to_wide(&format!("Local\\{name} comes up")).as_ptr());
            assert!(!event.is_null());
            let (mut access, mut size) = ([0u64; 64], 0);
            assert!(GetKernelObjectSecurity(event, DACL_SECURITY_INFORMATION, access.as_mut_ptr().cast(), 512, &mut size) != 0);
            let (mut has_list, mut list, mut default) = (0, ptr::null_mut(), 0);
            assert!(GetSecurityDescriptorDacl(access.as_mut_ptr().cast(), &mut has_list, &mut list, &mut default) != 0);
            assert!(has_list != 0 && !list.is_null());
            CloseHandle(event);
        }
    }

    /// Space is a part of the shortcut, and nobody has gone to another app.
    #[test]
    fn the_shortcut_is_no_sign_of_working_elsewhere() {
        let (none, space, both) = ([0, 0, 0, 0], [1 << 32, 0, 0, 0], [1 << 32, 1 << 1, 0, 0]);
        // Counted before Windows tells about the shortcut, and after.
        for counted_first in [true, false] {
            let mut keys = PollState::new();
            if counted_first {
                keys.count_strokes(space);
                assert!(keys.stroke_count == 1 && keys.pressed.is_some());
            }
            keys.take_back(space);
            keys.count_strokes(space);
            keys.count_strokes(none);
            assert!(keys.stroke_count == 0 && keys.pressed.is_none(), "{counted_first}");
        }
        // Someone who writes is noticed, and each key only once.
        let mut keys = PollState::new();
        keys.count_strokes(space);
        keys.count_strokes(both);
        keys.count_strokes(both);
        assert_eq!(keys.stroke_count, 2);
    }

    /// Browsers throw a new line away when it comes as a letter.
    #[test]
    fn a_new_line_and_a_tab_are_keys() {
        assert_eq!(key_for("\nbröd"), Some((13, 1)));
        assert_eq!(key_for("\r\nbröd"), Some((13, 2)));
        assert_eq!(key_for("\rbröd"), Some((13, 1)));
        assert_eq!(key_for("\t"), Some((9, 1)));
        assert_eq!((key_for("bröd\n"), key_for("å"), key_for("")), (None, None, None));
    }

    #[test]
    fn a_text_box_gets_small_groups_and_nothing_is_lost() {
        let text = format!("Hej 👋🏽\nnästa rad\toch {} slut\r\nklart", "å".repeat(50));
        let (mut rest, mut groups) = (&text[..], Vec::new());
        while !rest.is_empty() {
            groups.push(first_group(rest));
            rest = &rest[groups[groups.len() - 1].len()..];
        }
        assert_eq!(groups.concat(), text);
        assert!(groups.iter().all(|g| (1..=TYPED_AT_ONCE + 1).contains(&g.chars().count())));
        // Nothing follows a new line or a tab in the same group, and \r\n is one new line.
        assert_eq!(&groups[..2], ["Hej 👋🏽\n", "nästa rad\t"]);
        assert!(groups.iter().any(|g| g.ends_with(" slut\r\n")));
        assert_eq!(first_group(""), "");
    }

    #[test]
    fn only_windows_own_text_boxes_are_given_text() {
        for class in ["Edit", "RichEditD2DPT", "RICHEDIT50W", "RichEdit20W"] {
            assert!(is_text_box(class), "{class}");
        }
        for class in ["Chrome_WidgetWin_1", "Scintilla", "EditorWindow", "ConsoleWindowClass", ""] {
            assert!(!is_text_box(class), "{class}");
        }
    }

    #[test]
    fn safe_https_url_validation() {
        assert!(is_safe_https_url("https://aistudio.google.com/api-keys"));
        assert!(is_safe_https_url("https://platform.openai.com/api-keys"));
        assert!(is_safe_https_url("https://vercel.com/dashboard"));
        assert!(!is_safe_https_url("http://platform.openai.com/api-keys"));
        assert!(!is_safe_https_url("file:///C:/Windows/System32/cmd.exe"));
        assert!(!is_safe_https_url("javascript:alert(1)"));
        assert!(!is_safe_https_url("https://example.com/a b"));
        assert!(!is_safe_https_url("https://example.com/\"x\""));
        assert!(!is_safe_https_url("https://user:secret@example.com/"));
        assert!(!is_safe_https_url("cmd.exe"));
        assert!(!is_safe_https_url(""));
    }
}
