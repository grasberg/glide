//! Pure-Rust Win32 per-pixel transparent click-through screen overlay (`UpdateLayeredWindow`)
//! + native Windows GGUF file dialog (`GetOpenFileNameW`).
//!
//! Renders:
//! - Numbered UI Automation control badges (`1..48`) for `"visa nummer"` / `"show numbers"`
//! - Visual pointer annotations (`box`, `line`, `label`)
//! - Subtle beacon-teal border around the active monitor while Glide is acting
//!
//! Always excludes itself from screenshots (`WDA_EXCLUDEFROMCAPTURE`) and never steals focus
//! (`WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST`).

use glide_core::system::MonitorRect;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct NumberBadge {
    pub index: usize, // 1..=48
    pub px: i32,      // monitor-local pixel X
    pub py: i32,      // monitor-local pixel Y
}

#[derive(Debug, Clone)]
pub enum OverlayAnnotation {
    Box { x: f64, y: f64, w: f64, h: f64 },
    Line { x: f64, y: f64, w: f64, h: f64 },
    Label { x: f64, y: f64, text: String },
}

#[derive(Debug, Clone)]
enum OverlayCmd {
    Render {
        mon: MonitorRect,
        badges: Vec<NumberBadge>,
        annotations: Vec<OverlayAnnotation>,
        active_border: bool,
    },
    Clear,
    Shutdown,
}

#[derive(Clone)]
pub struct OverlayHandle {
    tx: mpsc::Sender<OverlayCmd>,
    hwnd_raw: Arc<Mutex<isize>>,
}

impl OverlayHandle {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel::<OverlayCmd>();
        let hwnd_raw = Arc::new(Mutex::new(0isize));
        let hwnd_bg = hwnd_raw.clone();

        #[cfg(windows)]
        std::thread::Builder::new()
            .name("glide-overlay".into())
            .spawn(move || {
                win_impl::run_overlay_thread(rx, hwnd_bg);
            })
            .ok();

        Self { tx, hwnd_raw }
    }

    pub fn show(
        &self,
        mon: MonitorRect,
        badges: Vec<NumberBadge>,
        annotations: Vec<OverlayAnnotation>,
        active_border: bool,
    ) {
        let _ = self.tx.send(OverlayCmd::Render {
            mon,
            badges,
            annotations,
            active_border,
        });
        self.wake();
    }

    pub fn clear(&self) {
        let _ = self.tx.send(OverlayCmd::Clear);
        self.wake();
    }

    pub fn shutdown(&self) {
        let _ = self.tx.send(OverlayCmd::Shutdown);
        self.wake();
    }

    fn wake(&self) {
        #[cfg(windows)]
        {
            let h = *self.hwnd_raw.lock().unwrap();
            if h != 0 {
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                        h as *mut core::ffi::c_void,
                        win_impl::WM_OVERLAY_UPDATE,
                        0,
                        0,
                    );
                }
            }
        }
    }
}

/// Native Windows Open File dialog for selecting a local `.gguf` model file.
#[cfg(windows)]
pub fn pick_gguf_file() -> Option<String> {
    use std::mem::{size_of, zeroed};
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    let mut file_buf = vec![0u16; 4096];
    let filter: Vec<u16> = "GGUF Models (*.gguf)\0*.gguf\0All Files (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title: Vec<u16> = "Select Local GGUF Model\0".encode_utf16().collect();

    unsafe {
        let mut ofn: OPENFILENAMEW = zeroed();
        ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.lpstrFile = file_buf.as_mut_ptr();
        ofn.nMaxFile = file_buf.len() as u32;
        ofn.lpstrTitle = title.as_ptr();
        ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;

        if GetOpenFileNameW(&mut ofn) != 0 {
            let len = file_buf.iter().position(|&c| c == 0).unwrap_or(0);
            let path = String::from_utf16_lossy(&file_buf[..len]);
            if !path.trim().is_empty() {
                return Some(path);
            }
        }
    }
    None
}

#[cfg(not(windows))]
pub fn pick_gguf_file() -> Option<String> {
    None
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::mem::{size_of, zeroed};
    use std::ptr;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
        GetDC, ReleaseDC, SelectObject, SetBkMode, SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, DT_CENTER,
        DT_NOCLIP, DT_SINGLELINE, DT_VCENTER, TRANSPARENT,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        PostQuitMessage, RegisterClassExW, ShowWindow, TranslateMessage, UpdateLayeredWindow, MSG,
        SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_APP, WM_DESTROY, WNDCLASSEXW,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
        WS_POPUP,
    };

    pub const WM_OVERLAY_UPDATE: u32 = WM_APP + 11;

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_DESTROY {
            PostQuitMessage(0);
            return 0;
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    pub fn run_overlay_thread(rx: mpsc::Receiver<OverlayCmd>, hwnd_out: Arc<Mutex<isize>>) {
        glide_core::system::set_dpi_aware();

        let class_name: Vec<u16> = "GlideOverlayWindowClass\0".encode_utf16().collect();
        let title: Vec<u16> = "Glide Overlay\0".encode_utf16().collect();

        unsafe {
            let hinst = GetModuleHandleW(ptr::null());
            let mut wc: WNDCLASSEXW = zeroed();
            wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
            wc.lpfnWndProc = Some(wnd_proc);
            wc.hInstance = hinst;
            wc.lpszClassName = class_name.as_ptr();
            RegisterClassExW(&wc);

            let ex_style = WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE;

            let hwnd = CreateWindowExW(
                ex_style,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                ptr::null_mut(),
                ptr::null_mut(),
                hinst,
                ptr::null(),
            );
            if hwnd.is_null() {
                return;
            }

            // Exclude our overlay from screen captures so the AI never sees Glide's own badges/boxes
            glide_core::system::exclude_window_from_capture(hwnd as isize);
            *hwnd_out.lock().unwrap() = hwnd as isize;

            let mut msg: MSG = zeroed();
            while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                if msg.message == WM_OVERLAY_UPDATE {
                    let mut latest: Option<OverlayCmd> = None;
                    let mut quit = false;
                    while let Ok(cmd) = rx.try_recv() {
                        match cmd {
                            OverlayCmd::Shutdown => quit = true,
                            other => latest = Some(other),
                        }
                    }
                    if quit {
                        DestroyWindow(hwnd);
                        break;
                    }
                    if let Some(cmd) = latest {
                        match cmd {
                            OverlayCmd::Clear => {
                                ShowWindow(hwnd, SW_HIDE);
                            }
                            OverlayCmd::Render {
                                mon,
                                badges,
                                annotations,
                                active_border,
                            } => {
                                if badges.is_empty() && annotations.is_empty() && !active_border {
                                    ShowWindow(hwnd, SW_HIDE);
                                } else {
                                    render_layered(hwnd, mon, &badges, &annotations, active_border);
                                }
                            }
                            OverlayCmd::Shutdown => {}
                        }
                    }
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            *hwnd_out.lock().unwrap() = 0;
        }
    }

    /// Premultiplied BGRA pixel helper
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn put_px(buf: &mut [u8], w: usize, h: usize, x: i32, y: i32, r: u8, g: u8, b: u8, a: u8) {
        if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
            return;
        }
        let off = ((y as usize) * w + (x as usize)) * 4;
        let af = (a as u32) + 1;
        buf[off] = ((b as u32 * af) >> 8) as u8;
        buf[off + 1] = ((g as u32 * af) >> 8) as u8;
        buf[off + 2] = ((r as u32 * af) >> 8) as u8;
        buf[off + 3] = a;
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_rect(
        buf: &mut [u8],
        w: usize,
        h: usize,
        x0: i32,
        y0: i32,
        rw: i32,
        rh: i32,
        r: u8,
        g: u8,
        b: u8,
        a: u8,
    ) {
        let x1 = (x0 + rw).min(w as i32);
        let y1 = (y0 + rh).min(h as i32);
        for y in y0.max(0)..y1 {
            for x in x0.max(0)..x1 {
                put_px(buf, w, h, x, y, r, g, b, a);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn stroke_rect(
        buf: &mut [u8],
        w: usize,
        h: usize,
        x0: i32,
        y0: i32,
        rw: i32,
        rh: i32,
        thick: i32,
        r: u8,
        g: u8,
        b: u8,
        a: u8,
    ) {
        fill_rect(buf, w, h, x0, y0, rw, thick, r, g, b, a);
        fill_rect(buf, w, h, x0, y0 + rh - thick, rw, thick, r, g, b, a);
        fill_rect(buf, w, h, x0, y0, thick, rh, r, g, b, a);
        fill_rect(buf, w, h, x0 + rw - thick, y0, thick, rh, r, g, b, a);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_line(
        buf: &mut [u8],
        w: usize,
        h: usize,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        r: u8,
        g: u8,
        b: u8,
        a: u8,
    ) {
        let dx = (x1 - x0).abs();
        let dy = (y1 - y0).abs();
        let steps = dx.max(dy).max(1);
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let cx = x0 + ((x1 - x0) as f32 * t).round() as i32;
            let cy = y0 + ((y1 - y0) as f32 * t).round() as i32;
            fill_rect(buf, w, h, cx - 1, cy - 1, 3, 3, r, g, b, a);
        }
    }

    /// Fix up GDI text alpha: GDI DrawTextW clears alpha channel on touched pixels;
    /// restore full alpha wherever RGB > 0 inside the bounding box.
    fn restore_text_alpha(buf: &mut [u8], w: usize, h: usize, x0: i32, y0: i32, rw: i32, rh: i32) {
        let x1 = (x0 + rw).min(w as i32);
        let y1 = (y0 + rh).min(h as i32);
        for y in y0.max(0)..y1 {
            for x in x0.max(0)..x1 {
                let off = ((y as usize) * w + (x as usize)) * 4;
                if buf[off + 3] == 0 && (buf[off] | buf[off + 1] | buf[off + 2]) != 0 {
                    buf[off + 3] = 255;
                }
            }
        }
    }

    unsafe fn render_layered(
        hwnd: HWND,
        mon: MonitorRect,
        badges: &[NumberBadge],
        annotations: &[OverlayAnnotation],
        active_border: bool,
    ) {
        let w = mon.width.max(1) as usize;
        let h = mon.height.max(1) as usize;

        let screen_dc = GetDC(ptr::null_mut());
        if screen_dc.is_null() {
            return;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(ptr::null_mut(), screen_dc);
            return;
        }

        let mut bi: BITMAPINFO = zeroed();
        bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w as i32;
        bi.bmiHeader.biHeight = -(h as i32); // top-down
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB;

        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let dib = CreateDIBSection(mem_dc, &bi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
        if dib.is_null() || bits.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(ptr::null_mut(), screen_dc);
            return;
        }

        let old_bmp = SelectObject(mem_dc, dib);
        let buf = std::slice::from_raw_parts_mut(bits as *mut u8, w * h * 4);
        buf.fill(0);

        // 1. Active monitor border (beacon teal #5fd3c2)
        if active_border {
            stroke_rect(buf, w, h, 0, 0, w as i32, h as i32, 4, 95, 211, 194, 215);
        }

        // Prepare font for badges & labels
        let font_face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
        let font = CreateFontW(
            18,
            0,
            0,
            0,
            700,
            0,
            0,
            0,
            0,
            0,
            0,
            4, // ANTIALIASED_QUALITY (clean alpha)
            0,
            font_face.as_ptr(),
        );
        let old_font = SelectObject(mem_dc, font);
        SetBkMode(mem_dc, TRANSPARENT as i32);

        // 2. Pointer annotations (box / line / label)
        for ann in annotations {
            match ann {
                OverlayAnnotation::Box {
                    x,
                    y,
                    w: rw,
                    h: rh,
                } => {
                    let px = ((*x / 1000.0) * (w as f64)).round() as i32;
                    let py = ((*y / 1000.0) * (h as f64)).round() as i32;
                    let pw = ((*rw / 1000.0) * (w as f64)).round().max(12.0) as i32;
                    let ph = ((*rh / 1000.0) * (h as f64)).round().max(12.0) as i32;
                    fill_rect(buf, w, h, px, py, pw, ph, 245, 197, 24, 34);
                    stroke_rect(buf, w, h, px, py, pw, ph, 3, 245, 197, 24, 240);
                }
                OverlayAnnotation::Line {
                    x,
                    y,
                    w: rw,
                    h: rh,
                } => {
                    let x0 = ((*x / 1000.0) * (w as f64)).round() as i32;
                    let y0 = ((*y / 1000.0) * (h as f64)).round() as i32;
                    let x1 = (((*x + *rw) / 1000.0) * (w as f64)).round() as i32;
                    let y1 = (((*y + *rh) / 1000.0) * (h as f64)).round() as i32;
                    draw_line(buf, w, h, x0, y0, x1, y1, 95, 211, 194, 240);
                }
                OverlayAnnotation::Label { x, y, text } => {
                    let clean = glide_core::approval::visible(text);
                    let px = ((*x / 1000.0) * (w as f64)).round() as i32;
                    let py = ((*y / 1000.0) * (h as f64)).round() as i32;
                    let pw = ((clean.chars().count() as i32) * 9 + 24).clamp(72, 360);
                    let ph = 30;
                    let lx = (px - pw / 2).clamp(6, (w as i32 - pw - 6).max(6));
                    let ly = (py - ph / 2).clamp(6, (h as i32 - ph - 6).max(6));
                    fill_rect(buf, w, h, lx, ly, pw, ph, 16, 49, 61, 242);
                    stroke_rect(buf, w, h, lx, ly, pw, ph, 2, 95, 211, 194, 245);
                    SetTextColor(mem_dc, 0x00F2F5F3); // BGR for #f3f5f2
                    let wide: Vec<u16> = clean.encode_utf16().collect();
                    let mut r = RECT {
                        left: lx,
                        top: ly,
                        right: lx + pw,
                        bottom: ly + ph,
                    };
                    DrawTextW(
                        mem_dc,
                        wide.as_ptr(),
                        wide.len() as i32,
                        &mut r,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
                    );
                    restore_text_alpha(buf, w, h, lx, ly, pw, ph);
                }
            }
        }

        // 3. Numbered UIA badges (`1..=48`) in sea-ink + signal-yellow
        for b in badges {
            let bw = if b.index >= 10 { 30 } else { 26 };
            let bh = 24;
            let lx = (b.px - bw / 2).clamp(2, (w as i32 - bw - 2).max(2));
            let ly = (b.py - bh / 2).clamp(2, (h as i32 - bh - 2).max(2));
            fill_rect(buf, w, h, lx, ly, bw, bh, 16, 49, 61, 245);
            stroke_rect(buf, w, h, lx, ly, bw, bh, 2, 245, 197, 24, 255);
            SetTextColor(mem_dc, 0x0018C5F5); // BGR for signal yellow #f5c518
            let txt = b.index.to_string();
            let wide: Vec<u16> = txt.encode_utf16().collect();
            let mut r = RECT {
                left: lx,
                top: ly,
                right: lx + bw,
                bottom: ly + bh,
            };
            DrawTextW(
                mem_dc,
                wide.as_ptr(),
                wide.len() as i32,
                &mut r,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
            );
            restore_text_alpha(buf, w, h, lx, ly, bw, bh);
        }

        let dst_pt = POINT { x: mon.x, y: mon.y };
        let size = SIZE {
            cx: w as i32,
            cy: h as i32,
        };
        let src_pt = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        UpdateLayeredWindow(
            hwnd,
            screen_dc,
            &dst_pt,
            &size,
            mem_dc,
            &src_pt,
            0,
            &blend,
            ULW_ALPHA,
        );

        SelectObject(mem_dc, old_font);
        DeleteObject(font);
        SelectObject(mem_dc, old_bmp);
        DeleteObject(dib);
        DeleteDC(mem_dc);
        ReleaseDC(ptr::null_mut(), screen_dc);
    }
}
