// Part 7: Native Windows GDI screen capture + bilinear resize + JPEG/PNG encoding.
// Replaces spawning powershell.exe + System.Drawing in app/headless/capture.js.
#![cfg(windows)]

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use jpeg_encoder::{ColorType, Encoder};
use std::mem::{size_of, zeroed};
use std::ptr;

use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetSystemMetrics;

const JPEG_PREFIX: &str = "data:image/jpeg;base64,";
const PNG_PREFIX: &str = "data:image/png;base64,";

/// Capture a rectangle (sx, sy, sw, sh) from the desktop in physical pixels into top-down BGRA.
fn capture_bgra(sx: i32, sy: i32, sw: i32, sh: i32) -> Result<Vec<u8>, &'static str> {
    if sw <= 0 || sh <= 0 {
        return Err("Invalid screen dimensions.");
    }
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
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
            bi.bmiHeader.biHeight = -sh; // top-down DIB
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB;
            let lines = GetDIBits(
                mem_dc,
                bmp,
                0,
                sh as u32,
                buf.as_mut_ptr() as *mut _,
                &mut bi,
                DIB_RGB_COLORS,
            );
            ok = lines == sh;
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

/// Bilinear resize from top-down BGRA (sw x sh) directly into packed RGB (dw x dh).
fn resize_bgra_to_rgb(bgra: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    let mut rgb = vec![0u8; dw * dh * 3];
    if sw == dw && sh == dh {
        for (src, dst) in bgra.as_chunks::<4>().0.iter().zip(rgb.as_chunks_mut::<3>().0.iter_mut()) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
        }
        return rgb;
    }

    let scale_x = (sw as f64) / (dw as f64);
    let scale_y = (sh as f64) / (dh as f64);

    // Precompute X coordinates and weights once!
    let mut x0s = Vec::with_capacity(dw);
    let mut x1s = Vec::with_capacity(dw);
    let mut xws = Vec::with_capacity(dw);
    for dx in 0..dw {
        let fx = ((dx as f64) + 0.5) * scale_x - 0.5;
        let x0 = fx.floor().clamp(0.0, (sw - 1) as f64) as usize;
        let x1 = (x0 + 1).min(sw - 1);
        let wx = ((fx - (x0 as f64)).clamp(0.0, 1.0) * 256.0).round() as u32;
        x0s.push(x0 * 4);
        x1s.push(x1 * 4);
        xws.push(wx);
    }

    let stride = sw * 4;
    for dy in 0..dh {
        let fy = ((dy as f64) + 0.5) * scale_y - 0.5;
        let y0 = fy.floor().clamp(0.0, (sh - 1) as f64) as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = ((fy - (y0 as f64)).clamp(0.0, 1.0) * 256.0).round() as u32;
        let iwy = 256 - wy;

        let row0 = &bgra[y0 * stride..(y0 + 1) * stride];
        let row1 = &bgra[y1 * stride..(y1 + 1) * stride];
        let out_row = &mut rgb[dy * dw * 3..(dy + 1) * dw * 3];

        for dx in 0..dw {
            let x0 = x0s[dx];
            let x1 = x1s[dx];
            let wx = xws[dx];
            let iwx = 256 - wx;

            let w00 = iwx * iwy;
            let w10 = wx * iwy;
            let w01 = iwx * wy;
            let w11 = wx * wy;

            let o = dx * 3;
            // BGRA -> RGB: channel 2 = R, 1 = G, 0 = B
            let r = (row0[x0 + 2] as u32) * w00
                + (row0[x1 + 2] as u32) * w10
                + (row1[x0 + 2] as u32) * w01
                + (row1[x1 + 2] as u32) * w11;
            let g = (row0[x0 + 1] as u32) * w00
                + (row0[x1 + 1] as u32) * w10
                + (row1[x0 + 1] as u32) * w01
                + (row1[x1 + 1] as u32) * w11;
            let b = (row0[x0] as u32) * w00
                + (row0[x1] as u32) * w10
                + (row1[x0] as u32) * w01
                + (row1[x1] as u32) * w11;
            out_row[o] = ((r + 32768) >> 16) as u8;
            out_row[o + 1] = ((g + 32768) >> 16) as u8;
            out_row[o + 2] = ((b + 32768) >> 16) as u8;
        }
    }
    rgb
}

pub fn capture_frame_jpeg(quality: u8) -> Result<String, &'static str> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let sw = unsafe { GetSystemMetrics(0) };
    let sh = unsafe { GetSystemMetrics(1) };
    let bgra = capture_bgra(0, 0, sw, sh)?;
    let max_dim = sw.max(sh) as f64;
    let scale = (1440.0 / max_dim).min(1.0);
    let dw = ((sw as f64) * scale).round().max(1.0) as usize;
    let dh = ((sh as f64) * scale).round().max(1.0) as usize;

    let rgb = resize_bgra_to_rgb(&bgra, sw as usize, sh as usize, dw, dh);
    let mut jpeg_bytes = Vec::with_capacity(dw * dh / 4);
    let encoder = Encoder::new(&mut jpeg_bytes, quality);
    encoder
        .encode(&rgb, dw as u16, dh as u16, ColorType::Rgb)
        .map_err(|_| "JPEG encoding failed.")?;

    let mut out = String::with_capacity(JPEG_PREFIX.len() + jpeg_bytes.len().div_ceil(3) * 4);
    out.push_str(JPEG_PREFIX);
    STANDARD.encode_string(&jpeg_bytes, &mut out);
    Ok(out)
}

pub fn capture_crop_png(rx: f64, ry: f64, rw: f64, rh: f64) -> Result<String, &'static str> {
    if !rx.is_finite() || !ry.is_finite() || !rw.is_finite() || !rh.is_finite() {
        return Err("Invalid crop region.");
    }
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let sw = unsafe { GetSystemMetrics(0) };
    let sh = unsafe { GetSystemMetrics(1) };
    if sw <= 0 || sh <= 0 {
        return Err("Invalid screen dimensions.");
    }
    let left = (((sw as f64) * rx) / 1000.0)
        .floor()
        .max(0.0)
        .min((sw - 1) as f64) as i32;
    let top = (((sh as f64) * ry) / 1000.0)
        .floor()
        .max(0.0)
        .min((sh - 1) as f64) as i32;
    let width = (((sw as f64) * rw) / 1000.0)
        .floor()
        .min((sw - left) as f64)
        .max(1.0) as i32;
    let height = (((sh as f64) * rh) / 1000.0)
        .floor()
        .min((sh - top) as f64)
        .max(1.0) as i32;

    let bgra = capture_bgra(left, top, width, height)?;
    let mut rgb = vec![0u8; (width as usize) * (height as usize) * 3];
    for (src, dst) in bgra.as_chunks::<4>().0.iter().zip(rgb.as_chunks_mut::<3>().0.iter_mut()) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
    }

    let mut png_bytes = Vec::with_capacity(rgb.len() / 2);
    {
        let mut enc = png::Encoder::new(&mut png_bytes, width as u32, height as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut writer = enc.write_header().map_err(|_| "PNG header failed.")?;
        writer
            .write_image_data(&rgb)
            .map_err(|_| "PNG encode failed.")?;
    }

    let mut out = String::with_capacity(PNG_PREFIX.len() + png_bytes.len().div_ceil(3) * 4);
    out.push_str(PNG_PREFIX);
    STANDARD.encode_string(&png_bytes, &mut out);
    Ok(out)
}

