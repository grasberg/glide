// Pure-Rust Windows OS primitives for glide-app:
// - DPAPI encryption/decryption (replaces Electron safeStorage)
// - Multi-monitor enumeration & per-monitor GDI capture + clipboard PNG copy
// - Direct Win32 input (click, double_click, right_click, move, scroll, type, chord)
// - Foreground window, process name, input takeover polling
// - Window capture exclusion (WDA_EXCLUDEFROMCAPTURE)
// - Windows app & folder launcher (fixed paths + Store apps, no PATH search)
// - Windows Run-at-login registry toggle
#![cfg(windows)]

use crate::lang::t;
use crate::tf;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use jpeg_encoder::{ColorType, Encoder};
use serde::{Deserialize, Serialize};
use std::mem::{size_of, zeroed};
use std::path::PathBuf;
use std::process::Command;
use std::ptr;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, BOOL, HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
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
use windows_sys::Win32::Storage::Packaging::Appx::GetPackagesByPackageFamily;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
};
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    mouse_event, GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE,
    KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_WHEEL,
    MOUSEINPUT,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, ClipCursor, EnumWindows, GetClassNameW, GetCursorPos, GetForegroundWindow,
    GetAncestor, GetGUIThreadInfo, GetSystemMetrics, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SendMessageTimeoutW,
    SetCursorPos, SetForegroundWindow, SetWindowDisplayAffinity, SetWindowLongW, ShowWindow,
    WindowFromPoint, GA_ROOT, GUITHREADINFO,
    GWL_EXSTYLE, GWL_STYLE, SMTO_ABORTIFHUNG, SW_RESTORE,
    SW_SHOWNORMAL, WDA_EXCLUDEFROMCAPTURE, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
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
    pub title: String,
    pub minimized: bool,
    pub monitor_index: usize,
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

pub fn dpapi_encrypt(plaintext: &str) -> Result<String, &'static str> {
    if plaintext.is_empty() {
        return Ok(String::new());
    }
    let bytes = plaintext.as_bytes();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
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
    let raw = STANDARD
        .decode(ciphertext_b64)
        .map_err(|_| t("Invalid encrypted secret.", "Den krypterade nyckeln är skadad."))?;
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: raw.len() as u32,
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
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let text = String::from_utf8(slice.to_vec()).map_err(|_| t("Invalid UTF-8 secret.", "Den krypterade nyckeln är skadad."))?;
    unsafe {
        LocalFree(out_blob.pbData as _);
    }
    Ok(text)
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

pub fn capture_monitor_jpeg_raw_b64(mon: MonitorRect, quality: u8) -> Result<String, &'static str> {
    let url = capture_monitor_jpeg(mon, quality)?;
    Ok(url
        .strip_prefix("data:image/jpeg;base64,")
        .unwrap_or(&url)
        .to_string())
}

/// Copy a screen region (in 0..1000 coordinates of `mon`) to the Windows clipboard as CF_DIB.
pub fn copy_region_to_clipboard(
    mon: MonitorRect,
    rx: f64,
    ry: f64,
    rw: f64,
    rh: f64,
) -> Result<(), &'static str> {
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

    // Build bottom-up 32-bit DIB for CF_DIB (8).
    let header_size = size_of::<BITMAPINFOHEADER>();
    let pixel_bytes = bgra.len();
    let total = header_size + pixel_bytes;

    unsafe {
        if OpenClipboard(ptr::null_mut()) == 0 {
            return Err(t("Could not open clipboard.", "Urklipp gick inte att öppna."));
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, total);
        if hmem.is_null() {
            CloseClipboard();
            return Err(t("Clipboard memory allocation failed.", "Bilden fick inte plats i urklipp."));
        }
        let ptr_mem = GlobalLock(hmem) as *mut u8;
        if ptr_mem.is_null() {
            CloseClipboard();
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
        const CF_DIB: u32 = 8;
        let ok = !SetClipboardData(CF_DIB, hmem).is_null();
        CloseClipboard();
        if ok {
            Ok(())
        } else {
            Err(t("Could not copy image to clipboard.", "Bilden kunde inte kopieras till urklipp."))
        }
    }
}

// --- Direct Win32 input & takeover polling ---

struct PollState {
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
            let mut now = [0u64; 4];
            for vk in 8..223 {
                if (0xc3..=0xda).contains(&vk) {
                    continue;
                }
                if s.held(vk) < 0 {
                    let idx = (vk as usize) >> 6;
                    let bit = 1u64 << ((vk as usize) & 63);
                    now[idx] |= bit;
                    let is_mod = matches!(
                        vk,
                        16 | 17 | 18 | 91 | 92 | 0xa0 | 0xa1 | 0xa2 | 0xa3 | 0xa4 | 0xa5
                    );
                    if (s.keys_down[idx] & bit) == 0 && !is_mod {
                        s.stroke_count += 1;
                    }
                }
            }
            s.keys_down = now;
            s.stroke_count
        })
        .unwrap_or(0)
}

pub fn is_user_typing() -> bool {
    POLL.lock()
        .map(|mut s| {
            for vk in 8..223 {
                if (0xc3..=0xda).contains(&vk) {
                    continue;
                }
                if s.held(vk) < 0 {
                    return true;
                }
            }
            false
        })
        .unwrap_or(false)
}

pub fn is_user_pressing() -> bool {
    POLL.lock()
        .map(|mut s| [1, 2, 4].iter().any(|&b| s.held(b) < 0))
        .unwrap_or(false)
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
            ShowWindow(h, SW_RESTORE);
        }
        if SetForegroundWindow(h) != 0 && GetForegroundWindow() == h {
            return true;
        }
        // Bypass Windows foreground lock cleanly by briefly attaching thread input to the active window.
        let fg = GetForegroundWindow();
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
        GetForegroundWindow() == h
    }
}

fn process_exe_name(pid: u32) -> Option<String> {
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
        if ok == 0 || sz == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..sz as usize]);
        let id = full.rsplit('\\').next()?.to_string();
        (!id.is_empty()).then_some(id)
    }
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

/// Enumerate top-level visible application windows (excluding Glide itself, taskbar, and tool overlays).
pub fn list_windows(exclude_pid: u32) -> Vec<WindowInfo> {
    struct Ctx {
        exclude_pid: u32,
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
        if title.is_empty() {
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
        let exe_name = process_exe_name(pid).unwrap_or_default();
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
        let mut monitor_index = 0usize;
        if !hmon.is_null() {
            let mut mi: MONITORINFO = zeroed();
            mi.cbSize = size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(hmon, &mut mi) != 0 {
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
            exe_name,
            title,
            minimized,
            monitor_index,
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
        mons,
        out: Vec::new(),
    };
    unsafe {
        EnumWindows(Some(cb), &mut ctx as *mut Ctx as LPARAM);
    }
    ctx.out
}

fn exe_stem_lower(exe: &str) -> String {
    let lower = exe.trim().to_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
}

/// Windows apps from the Store all run inside this program, so its name says nothing.
const STORE_APP_HOST: &str = "applicationframehost";

/// True when the window's own program is the one that was asked for.
fn runs_app(w: &WindowInfo, exe_hint: Option<&str>, app_query: &str) -> bool {
    let stem = exe_stem_lower(&w.exe_name);
    if stem.is_empty() {
        return false;
    }
    if exe_hint.is_some_and(|h| exe_stem_lower(h) == stem) {
        return stem != STORE_APP_HOST || title_names_app(w, app_query);
    }
    let query = crate::app_index::norm_alnum(app_query);
    query.chars().count() >= 3 && crate::app_index::norm_alnum(&stem) == query
}

/// True when the title has the app's name as whole words. A browser shows the
/// title of a page, which can say anything.
fn title_names_app(w: &WindowInfo, app_query: &str) -> bool {
    if matches!(
        exe_stem_lower(&w.exe_name).as_str(),
        "chrome" | "msedge" | "firefox" | "brave" | "opera" | "vivaldi" | "arc"
    ) {
        return false;
    }
    let words = |s: &str| -> Vec<String> {
        s.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect()
    };
    let (title, query) = (words(&w.title), words(app_query));
    query.concat().chars().count() >= 3 && title.windows(query.len()).any(|part| part == query)
}

fn matching_window<'a>(
    wins: &'a [WindowInfo],
    exe_hint: Option<&str>,
    app_query: &str,
) -> Option<&'a WindowInfo> {
    wins.iter()
        .find(|w| runs_app(w, exe_hint, app_query))
        // With a known program, a title that mentions it is some other window.
        .or_else(|| match exe_hint {
            Some(_) => None,
            None => wins.iter().find(|w| title_names_app(w, app_query)),
        })
}

/// Find an already-open visible window matching `exe_hint` or `app_query`.
pub fn find_matching_window(
    exe_hint: Option<&str>,
    app_query: &str,
    self_pid: u32,
) -> Option<WindowInfo> {
    matching_window(&list_windows(self_pid), exe_hint, app_query).cloned()
}

/// Poll until a launched app creates a visible top-level window (or foreground switches to a new app).
pub fn wait_for_app_window(
    exe_hint: Option<&str>,
    app_query: &str,
    pre_existing_hwnds: &[u64],
    self_pid: u32,
    timeout_ms: u64,
    cancel: &std::sync::atomic::AtomicBool,
) -> Option<WindowInfo> {
    const LOOK_EVERY: std::time::Duration = std::time::Duration::from_millis(15);
    // A window that only flashes by is nobody's answer.
    const STAYS: std::time::Duration = std::time::Duration::from_millis(100);
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    let initial_fg = active_window();
    let mut in_front = (initial_fg, std::time::Instant::now());
    while std::time::Instant::now() < deadline {
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        let wins = list_windows(self_pid);
        // 1. Brand-new window matching the app/exe hint
        // Something just launched, so a title is enough even if a launcher started it.
        if let Some(w) = wins.iter().find(|w| {
            !pre_existing_hwnds.contains(&w.hwnd)
                && (runs_app(w, exe_hint, app_query) || title_names_app(w, app_query))
        }) {
            return Some(w.clone());
        }
        // 2. Foreground switched to a different non-Glide window after launch
        let fg = active_window();
        if fg != in_front.0 {
            in_front = (fg, std::time::Instant::now());
        }
        if fg != 0 && fg != initial_fg && in_front.1.elapsed() >= STAYS && !is_taskbar_window(fg) {
            if let Some(w) = wins.iter().find(|w| w.hwnd == fg) {
                return Some(w.clone());
            }
        }
        std::thread::sleep(LOOK_EVERY);
    }
    // Fallback: return any matching window even if it was already listed (e.g. single-instance app raised itself)
    find_matching_window(exe_hint, app_query, self_pid)
}

/// Returns the known executable basename hint for a canonical app name (used to focus already-running windows).
pub fn expected_exe_hint(name: &str) -> Option<&'static str> {
    match crate::commands::map_app_name_pub(name).as_str() {
        "notepad" | "notes" | "textedit" => Some("notepad.exe"),
        "files" => Some("explorer.exe"),
        "calculator" => Some("ApplicationFrameHost.exe"),
        "chrome" => Some("chrome.exe"),
        "edge" => Some("msedge.exe"),
        "firefox" => Some("firefox.exe"),
        "brave" => Some("brave.exe"),
        "word" => Some("WINWORD.EXE"),
        "excel" => Some("EXCEL.EXE"),
        "vscode" => Some("Code.exe"),
        "spotify" | "music" => Some("Spotify.exe"),
        "slack" => Some("slack.exe"),
        "discord" => Some("Discord.exe"),
        "teams" => Some("ms-teams.exe"),
        "whatsapp" => Some("WhatsApp.exe"),
        "terminal" => Some("WindowsTerminal.exe"),
        "cmd" => Some("cmd.exe"),
        "powershell" => Some("powershell.exe"),
        "paint" | "mspaint" => Some("mspaint.exe"),
        "task manager" | "aktivitetshanteraren" => Some("Taskmgr.exe"),
        _ => None,
    }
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
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid = 0u32;
        if GetWindowThreadProcessId(hwnd, &mut pid) == 0 || pid == 0 {
            return None;
        }
        let proc_h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc_h.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut sz = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(proc_h, 0, buf.as_mut_ptr(), &mut sz);
        CloseHandle(proc_h);
        if ok == 0 || sz == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..sz as usize]);
        let id = full.rsplit('\\').next()?.to_string();
        if id.is_empty() {
            return None;
        }
        let name = if id.len() >= 4 && id[id.len() - 4..].eq_ignore_ascii_case(".exe") {
            id[..id.len() - 4].to_string()
        } else {
            id.clone()
        };
        Some(FrontApp { id, name, pid })
    }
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

pub fn pin_cursor(x: i32, y: i32) {
    let rect = RECT {
        left: x,
        top: y,
        right: x + 1,
        bottom: y + 1,
    };
    unsafe {
        ClipCursor(&rect);
    }
}

pub fn unpin_cursor() {
    unsafe {
        ClipCursor(ptr::null());
    }
}

/// Glide's windows as they were before they let clicks through.
pub struct LetThrough(Vec<(isize, i32)>);

/// Let input through Glide's own windows at these places for as long as this is
/// kept. Glide isn't in the pictures an AI gets, so an AI may well point at
/// something behind the bar.
pub fn let_through(places: &[(i32, i32)]) -> LetThrough {
    let mut before = Vec::new();
    for &(x, y) in places {
        // Another one of them may lie below.
        for _ in 0..4 {
            unsafe {
                let hwnd = GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT);
                let mut pid = 0u32;
                if hwnd.is_null()
                    || GetWindowThreadProcessId(hwnd, &mut pid) == 0
                    || pid != std::process::id()
                    || before.iter().any(|(seen, _)| *seen == hwnd as isize)
                {
                    break;
                }
                let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
                before.push((hwnd as isize, style));
                SetWindowLongW(hwnd, GWL_EXSTYLE, style | (WS_EX_LAYERED | WS_EX_TRANSPARENT) as i32);
            }
        }
    }
    LetThrough(before)
}

impl Drop for LetThrough {
    fn drop(&mut self) {
        for (hwnd, style) in self.0.drain(..) {
            unsafe { SetWindowLongW(hwnd as HWND, GWL_EXSTYLE, style) };
        }
    }
}

pub fn send_click(x: i32, y: i32, right: bool, count: usize) -> Result<(), &'static str> {
    let left = unsafe { GetSystemMetrics(76) } as f64;
    let top = unsafe { GetSystemMetrics(77) } as f64;
    let width = unsafe { GetSystemMetrics(78) }.max(1) as f64;
    let height = unsafe { GetSystemMetrics(79) }.max(1) as f64;
    let flag: u32 = if right { 8 } else { 2 };

    let dx = (((x as f64 - left) * 65536.0) / width).ceil() as i32;
    let dy = (((y as f64 - top) * 65536.0) / height).ceil() as i32;

    let mut inputs = Vec::with_capacity(1 + count * 2);
    inputs.push(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: 0xc001,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    });
    for _ in 0..count {
        for f in [flag, flag * 2] {
            inputs.push(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: 0,
                        dwFlags: f,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }
    }
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    if sent != inputs.len() as u32 {
        return Err(t("Windows blocked input to this window.", "Windows släpper inte in klick och tangenter i det här fönstret."));
    }
    Ok(())
}

pub fn send_scroll(dy: i32) {
    unsafe {
        mouse_event(MOUSEEVENTF_WHEEL, 0, 0, -dy, 0);
    }
}

/// Smoothly press, drag, and release the primary mouse button between desktop pixel coords.
/// Calls `on_frame(cur_x, cur_y)` on each eased step so Glide's AI cursor tracks the drag live.
/// Always releases the left mouse button if `cancel` triggers mid-drag!
pub fn send_drag(
    start_x: i32,
    start_y: i32,
    end_x: i32,
    end_y: i32,
    duration_ms: u64,
    cancel: &std::sync::atomic::AtomicBool,
    mut on_frame: impl FnMut(i32, i32),
) -> Result<(), &'static str> {
    let left = unsafe { GetSystemMetrics(76) } as f64;
    let top = unsafe { GetSystemMetrics(77) } as f64;
    let width = unsafe { GetSystemMetrics(78) }.max(1) as f64;
    let height = unsafe { GetSystemMetrics(79) }.max(1) as f64;

    let to_abs = |px: i32, py: i32| -> (i32, i32) {
        (
            (((px as f64 - left) * 65536.0) / width).ceil() as i32,
            (((py as f64 - top) * 65536.0) / height).ceil() as i32,
        )
    };
    let send_mouse = |dx: i32, dy: i32, flags: u32| -> Result<(), &'static str> {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        if unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) } != 1 {
            return Err(t("Windows blocked input to this window.", "Windows släpper inte in klick och tangenter i det här fönstret."));
        }
        Ok(())
    };

    let (sx, sy) = to_abs(start_x, start_y);
    send_mouse(sx, sy, 0xc001)?; // MOVE | ABSOLUTE | VIRTUALDESK
    on_frame(start_x, start_y);
    std::thread::sleep(std::time::Duration::from_millis(25));
    send_mouse(0, 0, 2)?; // LEFTDOWN
    std::thread::sleep(std::time::Duration::from_millis(25));

    let steps = if duration_ms == 0 {
        1
    } else {
        (duration_ms / 16).clamp(6, 40)
    };
    let sleep_each = if duration_ms == 0 {
        0
    } else {
        (duration_ms / steps).max(8)
    };

    let mut cancelled = false;
    for i in 1..=steps {
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            cancelled = true;
            break;
        }
        let t = i as f64 / steps as f64;
        // Smooth ease-out cubic
        let eased = 1.0 - (1.0 - t).powi(3);
        let cx = start_x + ((end_x - start_x) as f64 * eased).round() as i32;
        let cy = start_y + ((end_y - start_y) as f64 * eased).round() as i32;
        let (ax, ay) = to_abs(cx, cy);
        let _ = send_mouse(ax, ay, 0xc001);
        on_frame(cx, cy);
        if sleep_each > 0 {
            std::thread::sleep(std::time::Duration::from_millis(sleep_each));
        }
    }

    // Always release LEFTUP so the user's mouse never gets stuck dragging!
    let _ = send_mouse(0, 0, 4); // LEFTUP
    if cancelled {
        return Err(t("Stopped by user.", "Stoppat."));
    }
    Ok(())
}

fn send_vk(code: u16, down: bool, unicode: bool) -> Result<(), &'static str> {
    let extended = matches!(code, 33 | 34 | 35 | 36 | 37 | 38 | 39 | 40 | 46);
    let arrow_scan = match code {
        37 => 0x4b,
        38 => 0x48,
        39 => 0x4d,
        40 => 0x50,
        _ => 0,
    };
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
                wScan: if unicode { code } else { arrow_scan },
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    if unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) } != 1 {
        return Err(t("Windows blocked input to this window.", "Windows släpper inte in klick och tangenter i det här fönstret."));
    }
    Ok(())
}

pub fn send_chord(chord: &str) -> Result<(), &'static str> {
    let codes = crate::input_guard::windows_chord_codes(chord).ok_or(t("Unsupported shortcut", "Kortkommandot stöds inte"))?;
    let escape = codes.contains(&(ESCAPE as i32));
    if escape {
        note_own_escape();
    }
    let mut held = Vec::with_capacity(codes.len());
    let mut press_err = None;
    for c in codes {
        if let Err(e) = send_vk(c as u16, true, false) {
            press_err = Some(e);
            break;
        }
        held.push(c as u16);
    }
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
    let mut buf = [0u16; 2];
    for &mut unit in first.encode_utf16(&mut buf) {
        send_vk(unit, true, true)?;
        send_vk(unit, false, true)?;
    }
    Ok(first.len_utf8())
}

// --- Windows App & Folder Launcher (no PATH search, exact allowlist) ---

fn package_registered(family: &str) -> bool {
    let mut wide: Vec<u16> = family.encode_utf16().collect();
    wide.push(0);
    let mut count = 0u32;
    let mut buf_len = 0u32;
    let res = unsafe {
        GetPackagesByPackageFamily(
            wide.as_ptr(),
            &mut count,
            ptr::null_mut(),
            &mut buf_len,
            ptr::null_mut(),
        )
    };
    res == 122 && count > 0
}

/// Windows' own switch for which apps may use the microphone.
pub fn open_microphone_settings() -> Result<(), &'static str> {
    shell_open("ms-settings:privacy-microphone")
}

/// True when Windows itself is shown in Swedish.
pub fn windows_in_swedish() -> bool {
    const LANG_SWEDISH: u16 = 0x1d;
    let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    id & 0x3ff == LANG_SWEDISH
}

fn shell_open(target: &str) -> Result<(), &'static str> {
    let mut op: Vec<u16> = "open".encode_utf16().collect();
    op.push(0);
    let mut file: Vec<u16> = target.encode_utf16().collect();
    file.push(0);
    let res = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res as isize) <= 32 {
        return Err(t("Could not open application.", "Programmet kunde inte öppnas."));
    }
    Ok(())
}

/// Launch an allowlisted app, URI scheme, or user folder on Windows.
/// Never passes arbitrary text to a shell unless `allow_all` is explicitly enabled!
pub fn open_known_app(name: &str) -> Result<Option<String>, String> {
    open_known_app_with_options(name, false)
}

/// Same as `open_known_app`, with opt-in `allow_all` mode (disabled by default).
/// When `allow_all` is `true`, shell/terminal apps and arbitrary clean targets on
/// this PC can be opened directly while still stripping `*_API_KEY` env vars.
pub fn open_known_app_with_options(name: &str, allow_all: bool) -> Result<Option<String>, String> {
    let canonical = crate::commands::map_app_name_pub(name);
    // Folders
    if let Some(sub) = match canonical.as_str() {
        "desktop" => Some("Desktop"),
        "downloads" => Some("Downloads"),
        "documents" => Some("Documents"),
        "pictures" => Some("Pictures"),
        "videos" => Some("Videos"),
        _ => None,
    } {
        let home = std::env::var("USERPROFILE").map_err(|_| t("Could not find user folder.", "Din användarmapp hittades inte."))?;
        let dir = PathBuf::from(home).join(sub);
        let target = dir.to_string_lossy().to_string();
        shell_open(&target).map_err(|e| e.to_string())?;
        return Ok(None);
    }

    // URI schemes & built-in System32 executables
    match canonical.as_str() {
        "calendar" => {
            shell_open("outlookcal:").map_err(|e| e.to_string())?;
            return Ok(None);
        }
        "mail" => {
            shell_open("mailto:").map_err(|e| e.to_string())?;
            return Ok(None);
        }
        "browser" => {
            shell_open("https://www.google.com").map_err(|e| e.to_string())?;
            return Ok(None);
        }
        "settings" => {
            shell_open("ms-settings:").map_err(|e| e.to_string())?;
            return Ok(None);
        }
        "music" | "spotify" => {
            if let Some(entry) = crate::app_index::find_app("spotify", allow_all) {
                return launch_app_entry(&entry, allow_all);
            }
            shell_open("spotify:").map_err(|e| e.to_string())?;
            return Ok(Some("Spotify.exe".into()));
        }
        "camera" => {
            shell_open("microsoft.windows.camera:").map_err(|e| e.to_string())?;
            return Ok(None);
        }
        "slack" => {
            if let Some(entry) = crate::app_index::find_app("slack", allow_all) {
                return launch_app_entry(&entry, allow_all);
            }
            shell_open("slack:").map_err(|e| e.to_string())?;
            return Ok(Some("slack.exe".into()));
        }
        "calculator" => {
            Command::new("calc.exe")
                .spawn()
                .map_err(|_| t("Could not open Calculator.", "Kalkylatorn kunde inte öppnas."))?;
            return Ok(None);
        }
        "notes" | "notepad" | "textedit" => {
            Command::new("notepad.exe")
                .spawn()
                .map_err(|_| t("Could not open Notepad.", "Anteckningar kunde inte öppnas."))?;
            return Ok(Some("notepad.exe".into()));
        }
        "files" => {
            Command::new("explorer.exe")
                .spawn()
                .map_err(|_| t("Could not open File Explorer.", "Utforskaren kunde inte öppnas."))?;
            return Ok(Some("explorer.exe".into()));
        }
        _ => {}
    }

    // Store apps
    if let Some((label, app_id)) = match canonical.as_str() {
        "whatsapp" => Some(("WhatsApp", "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App")),
        "teams" => Some(("Teams", "MSTeams_8wekyb3d8bbwe!MSTeams")),
        "terminal" => Some(("Windows Terminal", "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App")),
        _ => None,
    } {
        let family = app_id.split('!').next().unwrap_or("");
        if package_registered(family) {
            let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
            let explorer = PathBuf::from(sysroot).join("explorer.exe");
            Command::new(explorer)
                .arg(format!("shell:AppsFolder\\{app_id}"))
                .spawn()
                .map_err(|_| tf!("Could not open {label}.", "{label} kunde inte öppnas."))?;
            return Ok(expected_exe_hint(&canonical).map(str::to_string));
        }
        // Fallback: look up Classic / MSI / WinGet / updated Store package in AppIndex
        if let Some(entry) = crate::app_index::find_app(&canonical, allow_all) {
            return launch_app_entry(&entry, allow_all);
        }
        return Err(format!(
            "{label} was not found in a standard Windows installation."
        ));
    }

    // Standard installed desktop apps (fixed install roots, fast path)
    let known_target: Option<(&str, &[&str], Option<&str>)> = match canonical.as_str() {
        "chrome" => Some((
            "Google Chrome",
            &["Google/Chrome/Application/chrome.exe"],
            Some("Google/Chrome/Application/chrome.exe"),
        )),
        "edge" => Some((
            "Microsoft Edge",
            &["Microsoft/Edge/Application/msedge.exe"],
            None,
        )),
        "word" => Some((
            "Word",
            &[
                "Microsoft Office/root/Office16/WINWORD.EXE",
                "Microsoft Office/Office16/WINWORD.EXE",
            ],
            None,
        )),
        "excel" => Some((
            "Excel",
            &[
                "Microsoft Office/root/Office16/EXCEL.EXE",
                "Microsoft Office/Office16/EXCEL.EXE",
            ],
            None,
        )),
        "vscode" => Some((
            "VS Code",
            &["Microsoft VS Code/Code.exe"],
            Some("Programs/Microsoft VS Code/Code.exe"),
        )),
        "firefox" => Some(("Firefox", &["Mozilla Firefox/firefox.exe"], None)),
        "brave" => Some((
            "Brave",
            &["BraveSoftware/Brave-Browser/Application/brave.exe"],
            Some("BraveSoftware/Brave-Browser/Application/brave.exe"),
        )),
        _ => None,
    };

    if let Some((label, rels, user_rel)) = known_target {
        let mut candidates = Vec::new();
        for env_key in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
            if let Ok(root) = std::env::var(env_key) {
                for rel in rels {
                    candidates.push(PathBuf::from(&root).join(rel));
                }
            }
        }
        if let Some(urel) = user_rel {
            if let Ok(local) = std::env::var("LOCALAPPDATA") {
                candidates.push(PathBuf::from(local).join(urel));
            }
        }
        if let Some(exe) = candidates.into_iter().find(|p| p.is_file()) {
            return spawn_clean_exe(&exe, label, allow_all);
        }
    }

    // General installed-app lookup (Start Menu .lnk shortcuts & App Paths registry, zero shell by default!)
    let name_ok = crate::commands::is_safe_app_name(name)
        || crate::commands::is_safe_app_name(&canonical)
        || (allow_all && crate::commands::is_valid_unrestricted_app_name(name));
    if !name_ok {
        return Err(t("Unsupported app", "Programmet stöds inte").into());
    }

    // 1. Built-in Windows GUI tools (plus terminals/shells when `allow_all` is enabled)
    let sys_exe = match canonical.as_str() {
        "paint" | "mspaint" => Some("mspaint.exe"),
        "snipping tool" | "skärmklippverktyget" => Some("SnippingTool.exe"),
        "task manager" | "aktivitetshanteraren" => Some("Taskmgr.exe"),
        "remote desktop" | "fjärrskrivbord" => Some("mstsc.exe"),
        "wordpad" => Some("write.exe"),
        "cmd" | "cmd.exe" | "command prompt" | "kommandotolken" if allow_all => Some("cmd.exe"),
        "powershell" | "powershell.exe" if allow_all => Some("WindowsPowerShell\\v1.0\\powershell.exe"),
        "regedit" | "regedit.exe" if allow_all => Some("regedit.exe"),
        "control" | "control panel" | "kontrollpanelen" if allow_all => Some("control.exe"),
        _ => None,
    };
    if let Some(sys_exe) = sys_exe {
        let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let p = PathBuf::from(sysroot).join("System32").join(sys_exe);
        if p.is_file() {
            return spawn_clean_exe(&p, name, allow_all);
        }
    }

    // 2. Cached AppIndex lookup across Start Menu (.lnk/.url/.appref-ms), App Paths, Store/UWP AppsFolder,
    //    Uninstall registry, and PATH — with fuzzy matching for typos & Whisper transcription slips!
    if let Some(entry) = crate::app_index::find_app(name, allow_all)
        .or_else(|| crate::app_index::find_app(&canonical, allow_all))
    {
        return launch_app_entry(&entry, allow_all);
    }

    // 3. Opt-in `allow_all` fallback: let Windows ShellExecuteW launch any installed command/path/URL directly
    if allow_all && crate::commands::is_valid_unrestricted_app_name(name) {
        let trimmed = name.trim();
        shell_open(trimmed).map_err(|e| e.to_string())?;
        return Ok(Some(trimmed.to_string()));
    }

    let suggestions = crate::app_index::suggest_apps(name, allow_all, 3);
    if suggestions.is_empty() {
        Err(tf!(
            "Could not find an installed app matching “{}”.", "Hittade inget installerat program som heter ”{}”.",
            name.trim()
        ))
    } else {
        Err(tf!(
            "Could not find an installed app matching “{}”. Closest matches: {}.", "Hittade inget installerat program som heter ”{}”. Närmast: {}.",
            name.trim(),
            suggestions.join(", ")
        ))
    }
}

fn launch_app_entry(
    entry: &crate::app_index::AppEntry,
    allow_all: bool,
) -> Result<Option<String>, String> {
    match &entry.target {
        crate::app_index::AppTarget::Exe(path) => spawn_clean_exe(path, &entry.name, allow_all),
        crate::app_index::AppTarget::Shell(target) => {
            if let Some(apps_id) = target.strip_prefix("shell:AppsFolder\\") {
                let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
                let explorer = PathBuf::from(sysroot).join("explorer.exe");
                Command::new(explorer)
                    .arg(format!("shell:AppsFolder\\{apps_id}"))
                    .spawn()
                    .map_err(|_| tf!("Could not open {}.", "{} kunde inte öppnas.", entry.name))?;
                return Ok(expected_exe_hint(&entry.name)
                    .map(str::to_string)
                    .or_else(|| Some(entry.name.clone())));
            }
            shell_open(target).map_err(|e| e.to_string())?;
            Ok(expected_exe_hint(&entry.name)
                .map(str::to_string)
                .or_else(|| Some(entry.name.clone())))
        }
    }
}

fn spawn_clean_exe(
    exe: &std::path::Path,
    label: &str,
    allow_all: bool,
) -> Result<Option<String>, String> {
    let basename = exe.file_name().map(|s| s.to_string_lossy().to_string());
    if !allow_all {
        if let Some(ref b) = basename {
            if !crate::commands::is_safe_app_name(b) {
                return Err(t("Blocked shell or script interpreter.", "Kommandotolkar är spärrade.").into());
            }
        }
    }
    let mut cmd = Command::new(exe);
    for (k, _) in std::env::vars() {
        if k.ends_with("_API_KEY") {
            cmd.env_remove(k);
        }
    }
    cmd.spawn()
        .map_err(|_| tf!("Could not open {label}.", "{label} kunde inte öppnas."))?;
    Ok(basename)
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

/// Return `true` only for well-formed `https://` URLs with a host and no control/quote/whitespace chars.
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
    parsed.scheme() == "https" && parsed.has_host()
}

/// Open a validated `https://` URL in the user's default browser.
pub fn open_https_url(raw: &str) -> Result<(), &'static str> {
    if !is_safe_https_url(raw) {
        return Err(t("Refused to open invalid or non-HTTPS link.", "Länken är ogiltig eller osäker och öppnades inte."));
    }
    shell_open(raw)
}

/// Remove unused import warning for Encoder/ColorType if needed.
#[allow(dead_code)]
fn _keep_jpeg_types(_: Option<(Encoder<Vec<u8>>, ColorType)>) {}

#[cfg(test)]
mod tests {
    use super::{first_group, is_safe_https_url, is_text_box, matching_window, WindowInfo, TYPED_AT_ONCE};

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

    fn window(hwnd: u64, exe: &str, title: &str) -> WindowInfo {
        WindowInfo {
            hwnd,
            pid: 1,
            exe_name: exe.into(),
            title: title.into(),
            minimized: false,
            monitor_index: 0,
        }
    }

    #[test]
    fn opening_an_app_never_picks_a_window_that_only_mentions_it() {
        let wins = [
            window(1, "chrome.exe", "Password manager - Google Chrome"),
            window(2, "obsidian.exe", "Knowledge base"),
            window(3, "ApplicationFrameHost.exe", "Settings"),
            window(4, "chrome.exe", "Photoshop tutorial"),
            window(5, "Photoshop.exe", "Untitled-1 @ 100 %"),
            window(6, "launcher.exe", "Affinity Designer 2"),
        ];
        let pick = |hint, name| matching_window(&wins, hint, name).map(|w| w.hwnd);
        assert_eq!(pick(Some("WINWORD.EXE"), "word"), None);
        assert_eq!(pick(Some("msedge.exe"), "edge"), None);
        assert_eq!(pick(Some("ApplicationFrameHost.exe"), "calculator"), None);
        assert_eq!(pick(None, "word"), None);
        assert_eq!(pick(None, "photoshop"), Some(5));
        assert_eq!(pick(None, "affinity designer"), Some(6));
        assert_eq!(pick(Some("chrome.exe"), "chrome"), Some(1));
        assert_eq!(pick(None, ""), None);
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
        assert!(!is_safe_https_url("cmd.exe"));
        assert!(!is_safe_https_url(""));
    }
}
