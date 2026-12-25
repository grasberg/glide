//! Pure-Rust Win32 per-pixel transparent click-through screen overlay (`UpdateLayeredWindow`)
//!
//! Renders:
//! - Numbered UI Automation control badges (`1..48`) for `"visa nummer"` / `"show numbers"`
//! - What the AI draws to show something (`circle`, `box`, `arrow`, `label`)
//! - Subtle beacon-teal border around the active monitor while Glide is acting
//!
//! Always excludes itself from screenshots (`WDA_EXCLUDEFROMCAPTURE`) and never steals focus
//! (`WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST`).

use glide_core::system::MonitorRect;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct NumberBadge {
    pub index: usize, // 1..=48
    pub px: i32,      // monitor-local pixel X
    pub py: i32,      // monitor-local pixel Y
}

/// Something to draw. Places are thousandths of the screen.
#[derive(Debug, Clone)]
pub enum OverlayAnnotation {
    Circle { x: f64, y: f64, w: f64, h: f64 },
    Box { x: f64, y: f64, w: f64, h: f64 },
    /// The head is at `to_x`, `to_y`.
    Arrow { x: f64, y: f64, to_x: f64, to_y: f64 },
    /// The middle of the label is at `x`, `y`, unless that covers a mark.
    Label { x: f64, y: f64, text: String },
}

#[derive(Debug, Clone, Copy)]
pub struct AiCursor {
    pub px: i32, // monitor-local pixel X
    pub py: i32, // monitor-local pixel Y
    pub clicking: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct OverlayTheme {
    pub accent: (u8, u8, u8),
    pub bg: (u8, u8, u8),
    pub text: (u8, u8, u8),
}

impl Default for OverlayTheme {
    fn default() -> Self {
        Self {
            accent: (245, 197, 24),
            bg: (16, 49, 61),
            text: (243, 245, 242),
        }
    }
}

#[derive(Debug, Clone)]
enum OverlayCmd {
    Render {
        mon: MonitorRect,
        badges: Vec<NumberBadge>,
        annotations: Vec<OverlayAnnotation>,
        active_border: bool,
        cursor: Option<AiCursor>,
        theme: OverlayTheme,
    },
    Clear,
    Shutdown,
}

#[derive(Clone)]
pub struct OverlayHandle {
    tx: mpsc::Sender<OverlayCmd>,
    hwnd_raw: Arc<Mutex<isize>>,
    theme: Arc<Mutex<OverlayTheme>>,
    shown: Arc<Mutex<Shown>>,
    asking: Arc<AtomicBool>,
}

/// What is on the overlay. Every change gets a new number, so an old drawing
/// can never take away something newer.
#[derive(Default)]
struct Shown {
    number: u64,
    drawing: bool,
}

impl OverlayHandle {
    pub fn spawn(allow_capture: bool) -> Self {
        let (tx, rx) = mpsc::channel::<OverlayCmd>();
        let hwnd_raw = Arc::new(Mutex::new(0isize));
        let hwnd_bg = hwnd_raw.clone();
        let asking = Arc::new(AtomicBool::new(false));
        let asking_bg = asking.clone();

        #[cfg(windows)]
        std::thread::Builder::new()
            .name("glide-overlay".into())
            .spawn(move || {
                #[cfg(not(test))]
                win_impl::run_overlay_thread(rx, hwnd_bg, allow_capture, asking_bg);
                // Nothing of a test shows on the screen.
                #[cfg(test)]
                let _ = (&hwnd_bg, allow_capture, asking_bg, rx.iter().count());
            })
            .ok();

        Self {
            tx,
            hwnd_raw,
            theme: Arc::default(),
            shown: Arc::default(),
            asking,
        }
    }

    #[cfg(test)]
    fn new(tx: mpsc::Sender<OverlayCmd>, hwnd_raw: Arc<Mutex<isize>>) -> Self {
        Self {
            tx,
            hwnd_raw,
            theme: Arc::default(),
            shown: Arc::default(),
            asking: Arc::default(),
        }
    }

    /// Nothing may be drawn while a question is up: an AI's label could cover
    /// it or look like part of it (ASK-4).
    pub fn set_asking(&self, asking: bool) {
        let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        self.asking.store(asking, Ordering::SeqCst);
        if asking {
            shown.number += 1;
            shown.drawing = false;
            let _ = self.tx.send(OverlayCmd::Clear);
            drop(shown);
            self.wake();
        }
    }

    /// Show a drawing that stays. Returns its number.
    pub fn show_drawing(&self, mon: MonitorRect, annotations: Vec<OverlayAnnotation>) -> u64 {
        let theme = self.theme.lock().map(|t| *t).unwrap_or_default();
        let (number, wake) = {
            let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
            let is_asking = self.asking.load(Ordering::SeqCst);
            let annotations = if is_asking { Vec::new() } else { annotations };
            shown.number += 1;
            shown.drawing = !is_asking;
            let _ = self.tx.send(OverlayCmd::Render {
                mon,
                badges: Vec::new(),
                annotations,
                active_border: false,
                cursor: None,
                theme,
            });
            (shown.number, true)
        };
        if wake {
            self.wake();
        }
        number
    }

    /// Is there a drawing on the screen? With a number: is it still that one?
    pub fn drawing_is_up(&self, number: Option<u64>) -> bool {
        let shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        shown.drawing && number.is_none_or(|n| n == shown.number)
    }

    /// Take away a drawing, but nothing else.
    pub fn clear_drawing(&self, number: Option<u64>) {
        let should_clear = {
            let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
            if shown.drawing && number.is_none_or(|n| n == shown.number) {
                shown.number += 1;
                shown.drawing = false;
                let _ = self.tx.send(OverlayCmd::Clear);
                true
            } else {
                false
            }
        };
        if should_clear {
            self.wake();
        }
    }

    pub fn set_theme(&self, accent: (u8, u8, u8), bg: (u8, u8, u8), text: (u8, u8, u8)) {
        if let Ok(mut t) = self.theme.lock() {
            *t = OverlayTheme { accent, bg, text };
        }
    }

    pub fn show(
        &self,
        mon: MonitorRect,
        badges: Vec<NumberBadge>,
        annotations: Vec<OverlayAnnotation>,
        active_border: bool,
    ) {
        self.show_with_cursor(mon, badges, annotations, active_border, None);
    }

    pub fn show_with_cursor(
        &self,
        mon: MonitorRect,
        badges: Vec<NumberBadge>,
        annotations: Vec<OverlayAnnotation>,
        active_border: bool,
        cursor: Option<AiCursor>,
    ) {
        let theme = self.theme.lock().map(|t| *t).unwrap_or_default();
        {
            let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
            let annotations = if self.asking.load(Ordering::SeqCst) { Vec::new() } else { annotations };
            shown.number += 1;
            shown.drawing = false;
            let _ = self.tx.send(OverlayCmd::Render {
                mon,
                badges,
                annotations,
                active_border,
                cursor,
                theme,
            });
        }
        self.wake();
    }

    pub fn clear(&self) {
        {
            let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
            shown.number += 1;
            shown.drawing = false;
            let _ = self.tx.send(OverlayCmd::Clear);
        }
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

#[cfg(windows)]
#[cfg_attr(test, allow(dead_code))]
mod win_impl {
    use super::*;
    use crate::draw::{place_label, Area, Canvas};
    use std::mem::{size_of, zeroed};
    use std::ptr;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
        SelectObject, SetBkMode, SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, GdiFlush, DT_CALCRECT,
        DT_CENTER, DT_NOCLIP, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, HDC, HGDIOBJ,
        TRANSPARENT,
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

    pub fn run_overlay_thread(
        rx: mpsc::Receiver<OverlayCmd>,
        hwnd_out: Arc<Mutex<isize>>,
        allow_capture: bool,
        asking: Arc<AtomicBool>,
    ) {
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
            if !allow_capture {
                glide_core::system::exclude_window_from_capture(hwnd as isize);
            }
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
                                cursor,
                                theme,
                            } => {
                                let annotations = if asking.load(Ordering::SeqCst) {
                                    Vec::new()
                                } else {
                                    annotations
                                };
                                if badges.is_empty()
                                    && annotations.is_empty()
                                    && !active_border
                                    && cursor.is_none()
                                {
                                    ShowWindow(hwnd, SW_HIDE);
                                } else {
                                    render_layered(
                                        hwnd,
                                        mon,
                                        &badges,
                                        &annotations,
                                        active_border,
                                        cursor,
                                        theme,
                                    );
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

    #[allow(clippy::too_many_arguments)]
    fn draw_circle_ring(
        buf: &mut [u8],
        w: usize,
        h: usize,
        cx: i32,
        cy: i32,
        radius: i32,
        thick: i32,
        r: u8,
        g: u8,
        b: u8,
        a: u8,
    ) {
        let r_out = (radius + thick).max(1);
        let r_in = (radius - thick).max(0);
        let out_sq = r_out * r_out;
        let in_sq = r_in * r_in;
        for dy in -r_out..=r_out {
            for dx in -r_out..=r_out {
                let d2 = dx * dx + dy * dy;
                if d2 <= out_sq && d2 >= in_sq {
                    put_px(buf, w, h, cx + dx, cy + dy, r, g, b, a);
                }
            }
        }
    }

    /// Draw Glide's dedicated AI pointer (sharp sail-arrow with dark ink outline + optional click ring).
    fn draw_ai_cursor(
        buf: &mut [u8],
        w: usize,
        h: usize,
        cur: AiCursor,
        theme: OverlayTheme,
    ) {
        let (ar, ag, ab) = theme.accent;
        let (br, bg, bb) = theme.bg;
        if cur.clicking {
            draw_circle_ring(buf, w, h, cur.px, cur.py, 15, 2, ar, ag, ab, 230);
            draw_circle_ring(buf, w, h, cur.px, cur.py, 22, 1, ar, ag, ab, 130);
        }
        // Crisp 22px triangle arrow polygon pointing to `(cur.px, cur.py)`
        let arrow_h = 22i32;
        for dy in 0..=arrow_h {
            let max_x = ((dy as f32) * 0.72).round() as i32;
            for dx in 0..=max_x {
                // Cut inner notch at bottom so it reads as a sleek pilot arrow
                if dy > 15 && dx > 5 && dx < (max_x - 3) {
                    continue;
                }
                let is_edge = dx == 0
                    || dx == max_x
                    || dy == 0
                    || dy == arrow_h
                    || (dy >= 15 && (5..=7).contains(&dx));
                if is_edge {
                    put_px(buf, w, h, cur.px + dx, cur.py + dy, br, bg, bb, 255);
                } else {
                    put_px(buf, w, h, cur.px + dx, cur.py + dy, ar, ag, ab, 255);
                }
            }
        }
        // Outer outline glow-free crisp 1px left/top edge
        for dy in 0..=arrow_h {
            put_px(buf, w, h, cur.px - 1, cur.py + dy, br, bg, bb, 240);
        }
        // Small Glide badge pill below/right of the cursor
        let bx = cur.px + 18;
        let by = cur.py + 18;
        fill_rect(buf, w, h, bx, by, 14, 14, br, bg, bb, 245);
        stroke_rect(buf, w, h, bx, by, 14, 14, 2, ar, ag, ab, 255);
        fill_rect(buf, w, h, bx + 5, by + 4, 4, 6, ar, ag, ab, 255);
    }

    fn rgb_to_colorref(rgb: (u8, u8, u8)) -> u32 {
        (rgb.0 as u32) | ((rgb.1 as u32) << 8) | ((rgb.2 as u32) << 16)
    }

    /// Pixels that both Glide and GDI can paint in.
    struct Surface {
        dc: HDC,
        bitmap: HGDIOBJ,
        before: HGDIOBJ,
        bits: *mut u8,
        w: usize,
        h: usize,
    }

    impl Surface {
        unsafe fn new(w: usize, h: usize) -> Option<Self> {
            let dc = CreateCompatibleDC(ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let mut bi: BITMAPINFO = zeroed();
            bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = w as i32;
            bi.bmiHeader.biHeight = -(h as i32); // top-down
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB;
            let mut bits: *mut core::ffi::c_void = ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let before = SelectObject(dc, bitmap);
            let bits = bits as *mut u8;
            ptr::write_bytes(bits, 0, w * h * 4);
            Some(Self { dc, bitmap, before, bits, w, h })
        }

        fn pixels(&mut self) -> &mut [u8] {
            unsafe { std::slice::from_raw_parts_mut(self.bits, self.w * self.h * 4) }
        }
    }

    impl Drop for Surface {
        fn drop(&mut self) {
            unsafe {
                SelectObject(self.dc, self.before);
                DeleteObject(self.bitmap);
                DeleteDC(self.dc);
            }
        }
    }

    unsafe fn segoe(height: i32) -> HGDIOBJ {
        let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
        // ANTIALIASED_QUALITY (4) keeps the alpha clean.
        CreateFontW(height, 0, 0, 0, 700, 0, 0, 0, 0, 0, 0, 4, 0, face.as_ptr())
    }

    /// Paint what the AI draws: the marks first, then labels that keep off them.
    unsafe fn paint_drawing(
        surface: &mut Surface,
        annotations: &[OverlayAnnotation],
        theme: OverlayTheme,
        scale: f32,
    ) {
        let (dc, w, h) = (surface.dc, surface.w, surface.h);
        let screen = (w as f32, h as f32);
        let at = |x: f64, y: f64| {
            ((x / 1000.0 * w as f64) as f32, (y / 1000.0 * h as f64) as f32)
        };
        let mut canvas = Canvas {
            pixels: surface.pixels(),
            width: w,
            height: h,
            scale,
            ink: theme.accent,
            edge: theme.bg,
        };
        let mut taken: Vec<Area> = Vec::new();
        for ann in annotations {
            match *ann {
                OverlayAnnotation::Circle { x, y, w, h } | OverlayAnnotation::Box { x, y, w, h } => {
                    let ((left, top), (width, height)) = (at(x, y), at(w, h));
                    let area = Area::new(left, top, width, height);
                    if matches!(ann, OverlayAnnotation::Circle { .. }) {
                        canvas.circle(area);
                    } else {
                        canvas.boxed(area);
                    }
                    taken.push(area.grow(canvas.room() * 2.0));
                }
                OverlayAnnotation::Arrow { x, y, to_x, to_y } => {
                    let (from, to) = (at(x, y), at(to_x, to_y));
                    canvas.arrow(from, to);
                    taken.push(Area::new(to.0, to.1, 0.0, 0.0).grow(18.0 * scale));
                }
                OverlayAnnotation::Label { .. } => {}
            }
        }

        let font = segoe((18.0 * scale).round() as i32);
        let old_font = SelectObject(dc, font);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, rgb_to_colorref(theme.text));
        let layout = DT_CENTER | DT_WORDBREAK | DT_NOPREFIX;
        for ann in annotations {
            let OverlayAnnotation::Label { x, y, text } = ann else {
                continue;
            };
            let shown = glide_core::approval::visible(text.trim());
            let wide: Vec<u16> = shown.encode_utf16().collect();
            let mut needs = RECT { left: 0, top: 0, right: (320.0 * scale) as i32, bottom: 0 };
            DrawTextW(dc, wide.as_ptr(), wide.len() as i32, &mut needs, layout | DT_CALCRECT);
            let (pad_x, pad_y) = (12.0 * scale, 6.0 * scale);
            let size = (needs.right as f32 + pad_x * 2.0, needs.bottom as f32 + pad_y * 2.0);
            let area = place_label(at(*x, *y), size, &taken, screen, 8.0 * scale);
            canvas.plate(area);
            taken.push(area);
            let mut inside = RECT {
                left: (area.left + pad_x) as i32,
                top: (area.top + pad_y) as i32,
                right: (area.right - pad_x).ceil() as i32,
                bottom: (area.bottom - pad_y).ceil() as i32,
            };
            DrawTextW(dc, wide.as_ptr(), wide.len() as i32, &mut inside, layout);
            // GDI can wait with the painting, and the pixels are read next.
            GdiFlush();
            restore_text_alpha(
                canvas.pixels,
                w,
                h,
                area.left as i32,
                area.top as i32,
                size.0 as i32,
                size.1 as i32,
            );
        }
        SelectObject(dc, old_font);
        DeleteObject(font);
    }

    unsafe fn render_layered(
        hwnd: HWND,
        mon: MonitorRect,
        badges: &[NumberBadge],
        annotations: &[OverlayAnnotation],
        active_border: bool,
        cursor: Option<AiCursor>,
        theme: OverlayTheme,
    ) {
        let w = mon.width.max(1) as usize;
        let h = mon.height.max(1) as usize;
        let Some(mut surface) = Surface::new(w, h) else {
            return;
        };
        let scale = glide_core::system::monitor_scale(mon);
        if !annotations.is_empty() {
            paint_drawing(&mut surface, annotations, theme, scale);
        }
        let mem_dc = surface.dc;
        let buf = surface.pixels();

        let (ar, ag, ab) = theme.accent;
        let (br, bg, bb) = theme.bg;
        let accent_cref = rgb_to_colorref(theme.accent);

        // 1. Active monitor border (beacon teal on Fairway, theme accent otherwise)
        if active_border {
            let (er, eg, eb) = if theme.accent == (245, 197, 24) {
                (95, 211, 194)
            } else {
                (ar, ag, ab)
            };
            let border = (4.0 * scale).round().max(2.0) as i32;
            stroke_rect(buf, w, h, 0, 0, w as i32, h as i32, border, er, eg, eb, 215);
        }

        let font = segoe((18.0 * scale).round().max(12.0) as i32);
        let old_font = SelectObject(mem_dc, font);
        SetBkMode(mem_dc, TRANSPARENT as i32);

        // 2. Numbered UIA badges (`1..=48`) in sea-ink + signal-yellow
        for b in badges {
            let bw = ((if b.index >= 10 { 30.0 } else { 26.0 }) * scale).round() as i32;
            let bh = (24.0 * scale).round() as i32;
            let stroke_w = (2.0 * scale).round().max(1.0) as i32;
            let lx = (b.px - bw / 2).clamp(2, (w as i32 - bw - 2).max(2));
            let ly = (b.py - bh / 2).clamp(2, (h as i32 - bh - 2).max(2));
            fill_rect(buf, w, h, lx, ly, bw, bh, br, bg, bb, 245);
            stroke_rect(buf, w, h, lx, ly, bw, bh, stroke_w, ar, ag, ab, 255);
            SetTextColor(mem_dc, accent_cref);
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
            // Flush GDI before reading DIB pixels to restore alpha.
            GdiFlush();
            restore_text_alpha(buf, w, h, lx, ly, bw, bh);
        }

        // 3. Dedicated Glide AI pointer overlay
        if let Some(cur) = cursor {
            draw_ai_cursor(buf, w, h, cur, theme);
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

        SelectObject(mem_dc, old_font);
        DeleteObject(font);
        UpdateLayeredWindow(
            hwnd,
            ptr::null_mut(),
            &dst_pt,
            &size,
            mem_dc,
            &src_pt,
            0,
            &blend,
            ULW_ALPHA,
        );
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// To look at it: set GLIDE_DRAWING to a file name ending in .png.
        #[test]
        fn a_drawing_with_words_in_it() {
            use OverlayAnnotation::*;
            let words = glide_core::lang::t("Turn on dark mode here", "Slå på mörkt läge här");
            let drawing = [
                Circle { x: 300.0, y: 300.0, w: 120.0, h: 50.0 },
                Label { x: 360.0, y: 325.0, text: words.into() },
                Box { x: 600.0, y: 600.0, w: 200.0, h: 120.0 },
                Arrow { x: 500.0, y: 900.0, to_x: 595.0, to_y: 740.0 },
                Label { x: 420.0, y: 920.0, text: format!("{words}\u{202E} & {}", "word ".repeat(12)) },
            ];
            let (w, h) = (900, 560);
            let mut surface = unsafe { Surface::new(w, h) }.unwrap();
            unsafe { paint_drawing(&mut surface, &drawing, OverlayTheme::default(), 1.25) };
            let pixels = surface.pixels().to_vec();
            let filled = |x: usize, y: usize| pixels[(y * w + x) * 4 + 3];
            assert_eq!(filled(324, 182), 0, "the label moved off the middle of the circle");
            assert!(pixels.as_chunks::<4>().0.iter().all(|p| p[..3].iter().all(|c| *c <= p[3])), "premultiplied");
            // White text is somewhere on a label.
            assert!(pixels.as_chunks::<4>().0.iter().any(|p| p[..3].iter().all(|c| *c > 235)));
            if let Ok(file) = std::env::var("GLIDE_DRAWING") {
                // Half of it on a light window and half on a dark one.
                let rgb: Vec<u8> = pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .enumerate()
                    .flat_map(|(i, p)| {
                        let under = if i % w < w / 2 { 245u32 } else { 32 };
                        [2, 1, 0].map(|c| (p[c] as u32 + under * (255 - p[3] as u32) / 255) as u8)
                    })
                    .collect();
                let out = std::fs::File::create(file).unwrap();
                let mut png = png::Encoder::new(out, w as u32, h as u32);
                png.set_color(png::ColorType::Rgb);
                png.write_header().unwrap().write_image_data(&rgb).unwrap();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drawing_goes_away_without_taking_anything_else() {
        let (tx, rx) = mpsc::channel();
        let overlay = OverlayHandle::new(tx, Arc::default());
        let mon = glide_core::system::enum_monitors()[0];
        let mark = || vec![OverlayAnnotation::Label { x: 1.0, y: 1.0, text: "Here".into() }];
        let first = overlay.show_drawing(mon, mark());
        assert!(overlay.drawing_is_up(Some(first)));
        let second = overlay.show_drawing(mon, mark());
        overlay.clear_drawing(Some(first));
        assert!(overlay.drawing_is_up(Some(second)), "the old one doesn't clear the new one");
        // Numbers came up instead.
        overlay.show(mon, Vec::new(), Vec::new(), true);
        while rx.try_recv().is_ok() {}
        overlay.clear_drawing(None);
        assert!(rx.try_recv().is_err(), "nothing was cleared");
        // Nothing is drawn over a question.
        overlay.show_drawing(mon, mark());
        overlay.set_asking(true);
        assert!(!overlay.drawing_is_up(None));
        while rx.try_recv().is_ok() {}
        overlay.show_drawing(mon, mark());
        assert!(!overlay.drawing_is_up(None));
        assert!(rx.try_iter().all(|cmd| match cmd {
            OverlayCmd::Render { annotations, .. } => annotations.is_empty(),
            _ => true,
        }));
    }
}
