// Pure-Rust Windows OS primitives for glide-app:
// - DPAPI encryption/decryption (replaces Electron safeStorage)
// - Multi-monitor enumeration & per-monitor GDI capture + clipboard PNG copy
// - Direct Win32 input (click, double_click, right_click, move, scroll, type, chord)
// - Foreground window, process name, input takeover polling
// - Window capture exclusion (WDA_EXCLUDEFROMCAPTURE)
// - Windows app & folder launcher (fixed paths + Store apps, no PATH search)
// - Windows Run-at-login registry toggle
#![cfg(windows)]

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
    EnumDisplayMonitors, GetDC, GetDIBits, GetDeviceCaps, GetMonitorInfoW, MonitorFromWindow,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC, HMONITOR,
    LOGPIXELSX, MONITORINFO, MONITOR_DEFAULTTONULL, SRCCOPY,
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
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_SZ,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    mouse_event, GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE,
    KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_WHEEL,
    MOUSEINPUT,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ClipCursor, GetClassNameW, GetCursorPos, GetForegroundWindow, GetSystemMetrics,
    SetCursorPos, SetForegroundWindow, SetWindowDisplayAffinity, GetWindowThreadProcessId,
    SW_SHOWNORMAL, WDA_EXCLUDEFROMCAPTURE,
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
        return Err("Windows DPAPI encryption failed.");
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
        .map_err(|_| "Invalid encrypted secret.")?;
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
        return Err("Windows DPAPI decryption failed.");
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let text = String::from_utf8(slice.to_vec()).map_err(|_| "Invalid UTF-8 secret.")?;
    unsafe {
        LocalFree(out_blob.pbData as _);
    }
    Ok(text)
}

// --- Direct GDI multi-monitor screen capture & clipboard DIB copy ---

pub fn capture_rect_bgra(sx: i32, sy: i32, sw: i32, sh: i32) -> Result<Vec<u8>, &'static str> {
    if sw <= 0 || sh <= 0 {
        return Err("Invalid screen dimensions.");
    }
    set_dpi_aware();
    unsafe {
        let screen_dc = GetDC(ptr::null_mut());
        if screen_dc.is_null() {
            return Err("Could not acquire screen DC.");
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(ptr::null_mut(), screen_dc);
            return Err("Could not create compatible DC.");
        }
        let bmp = CreateCompatibleBitmap(screen_dc, sw, sh);
        if bmp.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(ptr::null_mut(), screen_dc);
            return Err("Could not create bitmap.");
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
            Err("Screen capture failed.")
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
    .ok_or("JPEG encoding failed.")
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
            return Err("Could not open clipboard.");
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, total);
        if hmem.is_null() {
            CloseClipboard();
            return Err("Clipboard memory allocation failed.");
        }
        let ptr_mem = GlobalLock(hmem) as *mut u8;
        if ptr_mem.is_null() {
            CloseClipboard();
            return Err("Clipboard lock failed.");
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
            Err("Could not copy image to clipboard.")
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

pub fn focus_window(hwnd: u64) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe { SetForegroundWindow(hwnd as usize as HWND) != 0 }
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
        return Err("Paused · The target changed. Ask again.");
    }
    Ok((p.x, p.y))
}

pub fn move_cursor(x: i32, y: i32) -> Result<(), &'static str> {
    if unsafe { SetCursorPos(x, y) } == 0 {
        return Err("Windows could not move the pointer.");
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
        return Err("Windows blocked input to this window.");
    }
    Ok(())
}

pub fn send_scroll(dy: i32) {
    unsafe {
        mouse_event(MOUSEEVENTF_WHEEL, 0, 0, -dy, 0);
    }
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
        return Err("Windows blocked input to this window.");
    }
    Ok(())
}

pub fn send_chord(chord: &str) -> Result<(), &'static str> {
    let codes = crate::input_guard::windows_chord_codes(chord).ok_or("Unsupported shortcut")?;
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
    if let Some(e) = press_err.or(release_err) {
        return Err(e);
    }
    Ok(())
}

pub fn send_type_char(ch: char) -> Result<(), &'static str> {
    let mut buf = [0u16; 2];
    for &mut unit in ch.encode_utf16(&mut buf) {
        send_vk(unit, true, true)?;
        send_vk(unit, false, true)?;
    }
    Ok(())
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
        return Err("Could not open application.");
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
        let home = std::env::var("USERPROFILE").map_err(|_| "Could not find user folder.")?;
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
            shell_open("spotify:").map_err(|e| e.to_string())?;
            return Ok(None);
        }
        "camera" => {
            shell_open("microsoft.windows.camera:").map_err(|e| e.to_string())?;
            return Ok(None);
        }
        "slack" => {
            shell_open("slack:").map_err(|e| e.to_string())?;
            return Ok(None);
        }
        "calculator" => {
            Command::new("calc.exe")
                .spawn()
                .map_err(|_| "Could not open Calculator.")?;
            return Ok(None);
        }
        "notes" | "notepad" | "textedit" => {
            Command::new("notepad.exe")
                .spawn()
                .map_err(|_| "Could not open Notepad.")?;
            return Ok(Some("notepad.exe".into()));
        }
        "files" => {
            Command::new("explorer.exe")
                .spawn()
                .map_err(|_| "Could not open File Explorer.")?;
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
        if !package_registered(family) {
            return Err(format!(
                "{label} was not found in a standard Windows installation."
            ));
        }
        let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let explorer = PathBuf::from(sysroot).join("explorer.exe");
        Command::new(explorer)
            .arg(format!("shell:AppsFolder\\{app_id}"))
            .spawn()
            .map_err(|_| format!("Could not open {label}."))?;
        return Ok(None);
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
        return Err("Unsupported app".into());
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

    // 2. Windows App Paths registry (HKCU then HKLM)
    if let Some(exe) = find_app_path_in_registry(name)
        .or_else(|| find_app_path_in_registry(&canonical))
    {
        return spawn_clean_exe(&exe, name, allow_all);
    }

    // 3. Start Menu & Desktop installed .lnk shortcuts (exact -> starts_with -> contains)
    if let Some(lnk) = find_start_menu_shortcut(name, allow_all)
        .or_else(|| find_start_menu_shortcut(&canonical, allow_all))
    {
        let label = lnk
            .file_stem()
            .map(|s| s.to_string_lossy().to_string());
        let target = lnk.to_string_lossy().to_string();
        shell_open(&target).map_err(|e| e.to_string())?;
        return Ok(label);
    }

    // 4. Opt-in `allow_all` fallback: let Windows ShellExecuteW launch any installed command/path/URL directly
    if allow_all && crate::commands::is_valid_unrestricted_app_name(name) {
        let trimmed = name.trim();
        shell_open(trimmed).map_err(|e| e.to_string())?;
        return Ok(Some(trimmed.to_string()));
    }

    Err(format!(
        "Could not find an installed app matching “{}”.",
        name.trim()
    ))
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
                return Err("Blocked shell or script interpreter.".into());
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
        .map_err(|_| format!("Could not open {label}."))?;
    Ok(basename)
}

fn find_app_path_in_registry(query: &str) -> Option<PathBuf> {
    let clean = query.trim();
    if clean.is_empty() || clean.contains('\\') || clean.contains('/') {
        return None;
    }
    let exe_name = if clean.to_ascii_lowercase().ends_with(".exe") {
        clean.to_string()
    } else {
        format!("{clean}.exe")
    };
    let subkey = to_wide(&format!(
        "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{exe_name}"
    ));
    let empty_val = to_wide("");
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        unsafe {
            let mut hkey: HKEY = ptr::null_mut();
            if RegOpenKeyExW(root, subkey.as_ptr(), 0, KEY_READ, &mut hkey) == 0 {
                let mut typ = 0u32;
                let mut buf = vec![0u16; 1024];
                let mut bytes = (buf.len() * 2) as u32;
                let ok = RegQueryValueExW(
                    hkey,
                    empty_val.as_ptr(),
                    ptr::null_mut(),
                    &mut typ,
                    buf.as_mut_ptr() as *mut u8,
                    &mut bytes,
                ) == 0;
                RegCloseKey(hkey);
                if ok && bytes >= 2 {
                    let units = (bytes as usize / 2).min(buf.len());
                    let len = buf[..units].iter().position(|&c| c == 0).unwrap_or(units);
                    let raw = String::from_utf16_lossy(&buf[..len])
                        .trim()
                        .trim_matches('"')
                        .to_string();
                    let p = PathBuf::from(&raw);
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
        }
    }
    None
}

fn norm_alnum(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn collect_lnk_files(dir: &std::path::Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_lnk_files(&p, depth - 1, out);
        } else if p
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
        {
            out.push(p);
        }
    }
}

fn find_start_menu_shortcut(query: &str, allow_all: bool) -> Option<PathBuf> {
    let q_lower = query.trim().to_lowercase();
    let q_compact = norm_alnum(&q_lower);
    if q_compact.is_empty() {
        return None;
    }

    let mut roots = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        roots.push(PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Ok(progdata) = std::env::var("ProgramData") {
        roots.push(PathBuf::from(progdata).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        roots.push(PathBuf::from(home).join("Desktop"));
    }

    let mut links = Vec::new();
    for r in roots {
        collect_lnk_files(&r, 4, &mut links);
    }

    let mut best_starts: Option<PathBuf> = None;
    let mut best_contains: Option<PathBuf> = None;

    for lnk in links {
        let Some(stem) = lnk.file_stem().map(|s| s.to_string_lossy().to_string()) else {
            continue;
        };
        let s_lower = stem.to_lowercase();
        if s_lower.contains("uninstall")
            || s_lower.contains("avinstallera")
            || s_lower.contains("readme")
            || s_lower.contains("manual")
            || s_lower.contains("help")
            || (!allow_all && !crate::commands::is_safe_app_name(&stem))
        {
            continue;
        }
        let s_compact = norm_alnum(&s_lower);
        if s_lower == q_lower || s_compact == q_compact {
            return Some(lnk);
        }
        if best_starts.is_none()
            && (s_lower.starts_with(&q_lower) || s_compact.starts_with(&q_compact))
        {
            best_starts = Some(lnk);
        } else if best_contains.is_none()
            && q_compact.len() >= 3
            && (s_lower.split_whitespace().any(|w| w == q_lower) || s_compact.contains(&q_compact))
        {
            best_contains = Some(lnk);
        }
    }
    best_starts.or(best_contains)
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
            return Err("Could not open Windows startup registry key.");
        }
        let status = if enabled {
            let exe = std::env::current_exe()
                .map_err(|_| "Cannot find Glide executable.")?;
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
            Err("Could not update Windows startup setting.")
        }
    }
}

/// Remove unused import warning for Encoder/ColorType if needed.
#[allow(dead_code)]
fn _keep_jpeg_types(_: Option<(Encoder<Vec<u8>>, ColorType)>) {}
