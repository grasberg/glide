// Part 15: Zoom coordinate boundary math, inline data-URL validation, detail
// rectangle calculation, and Rust BGRA -> resized JPEG encoding for detail views.
use crate::imgcodec::DecodedRgb;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use jpeg_encoder::{ColorType, Encoder};

const EPSILON: f64 = 1e-8;
const JPEG_PREFIX: &str = "data:image/jpeg;base64,";

pub fn valid_region(x: f64, y: f64, w: f64, h: f64) -> bool {
    let is_int = |v: f64| v.is_finite() && v.fract() == 0.0;
    is_int(x)
        && is_int(y)
        && is_int(w)
        && is_int(h)
        && x >= 0.0
        && y >= 0.0
        && w >= 10.0
        && h >= 10.0
        && w <= 500.0
        && h <= 500.0
        && x + w <= 1000.0
        && y + h <= 1000.0
}

/// Fast byte-level check matching `^data:image/(?:jpeg|png);base64,[a-zA-Z0-9+/]+={0,2}$`
/// with payload length divisible by 4 (replaces regex scan over multi-100 KB base64 strings!).
pub fn is_inline_image(image: &str) -> bool {
    let rest = if let Some(r) = image.strip_prefix("data:image/jpeg;base64,") {
        r
    } else if let Some(r) = image.strip_prefix("data:image/png;base64,") {
        r
    } else {
        return false;
    };
    let b = rest.as_bytes();
    if b.is_empty() || b.len() % 4 != 0 {
        return false;
    }
    let mut end = b.len();
    let mut eq = 0usize;
    while end > 0 && b[end - 1] == b'=' {
        end -= 1;
        eq += 1;
        if eq > 2 {
            return false;
        }
    }
    if end == 0 {
        return false;
    }
    b[..end]
        .iter()
        .all(|&c| matches!(c, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/'))
}

#[allow(clippy::too_many_arguments)]
pub fn matches_crop(
    bx: f64,
    by: f64,
    bw: f64,
    bh: f64,
    rx: f64,
    ry: f64,
    rw: f64,
    rh: f64,
    has_bounds: bool,
    bounds_w: f64,
    bounds_h: f64,
) -> bool {
    let check_axis = |b_start: f64, b_size: f64, r_start: f64, r_size: f64, len: Option<f64>| {
        if let Some(l) = len {
            if !l.is_finite() || l.fract() != 0.0 || l <= 0.0 || l > 9_007_199_254_740_991.0 {
                return false;
            }
        }
        if !r_start.is_finite() || !r_size.is_finite() || r_size <= 0.0 {
            return false;
        }
        let tol = match len {
            Some(l) => 1000.0 / l,
            None => 2.0,
        };
        let leading = r_start - b_start;
        let trailing = (b_start + b_size) - (r_start + r_size);
        leading >= -EPSILON
            && leading < tol + EPSILON
            && trailing >= -EPSILON
            && trailing < tol + EPSILON
    };
    let lw = if has_bounds { Some(bounds_w) } else { None };
    let lh = if has_bounds { Some(bounds_h) } else { None };
    check_axis(bx, bw, rx, rw, lw) && check_axis(by, bh, ry, rh, lh)
}

/// Bilinear resize + BGRA->RGB + JPEG encoding directly from a BGRA buffer (for detail.js).
#[allow(clippy::too_many_arguments)]
pub fn encode_bgra_jpeg(
    bgra: &[u8],
    sw: usize,
    sh: usize,
    crop_x: usize,
    crop_y: usize,
    crop_w: usize,
    crop_h: usize,
    quality: u8,
) -> Option<String> {
    encode_rgb_jpeg(&scale_bgra(bgra, sw, sh, crop_x, crop_y, crop_w, crop_h)?, quality)
}

/// A picture as a JPEG data URL.
pub fn encode_rgb_jpeg(picture: &DecodedRgb, quality: u8) -> Option<String> {
    Some(format!("{JPEG_PREFIX}{}", jpeg_base64(picture, quality)?))
}

/// A picture as a JPEG in base64, the way Google takes it.
pub fn jpeg_base64(picture: &DecodedRgb, quality: u8) -> Option<String> {
    let w = u16::try_from(picture.width).ok()?;
    let h = u16::try_from(picture.height).ok()?;
    let mut jpeg = Vec::with_capacity(picture.width.saturating_mul(picture.height) / 4);
    Encoder::new(&mut jpeg, quality)
        .encode(&picture.rgb, w, h, ColorType::Rgb)
        .ok()?;
    Some(STANDARD.encode(&jpeg))
}

/// Part of a screen, at most 1920 pixels wide or high. Google doesn't use more than that well:
/// in a test in December 2026, an AI pointed no better in a picture of 2560 pixels.
pub fn scale_bgra(
    bgra: &[u8],
    sw: usize,
    sh: usize,
    crop_x: usize,
    crop_y: usize,
    crop_w: usize,
    crop_h: usize,
) -> Option<DecodedRgb> {
    let scale = (1920.0 / crop_w.max(crop_h).max(1) as f64).min(1.0);
    scale_bgra_by(bgra, sw, sh, crop_x, crop_y, crop_w, crop_h, scale)
}

/// Part of a screen, made smaller or larger.
#[allow(clippy::too_many_arguments)]
pub fn scale_bgra_by(
    bgra: &[u8],
    sw: usize,
    sh: usize,
    crop_x: usize,
    crop_y: usize,
    crop_w: usize,
    crop_h: usize,
    scale: f64,
) -> Option<DecodedRgb> {
    let expected_bgra = sw.checked_mul(sh)?.checked_mul(4)?;
    let end_x = crop_x.checked_add(crop_w)?;
    let end_y = crop_y.checked_add(crop_h)?;
    if sw == 0
        || sh == 0
        || crop_w == 0
        || crop_h == 0
        || !scale.is_finite()
        || scale <= 0.0
        || end_x > sw
        || end_y > sh
        || bgra.len() < expected_bgra
    {
        return None;
    }
    let dw = ((crop_w as f64) * scale).round().clamp(1.0, 16_384.0) as usize;
    let dh = ((crop_h as f64) * scale).round().clamp(1.0, 16_384.0) as usize;
    let out_bytes = dw.checked_mul(dh)?.checked_mul(3)?;
    let mut rgb = vec![0u8; out_bytes];
    let stride = sw * 4;
    if dw == crop_w && dh == crop_h {
        for y in 0..crop_h {
            let src_row = &bgra[(crop_y + y) * stride + crop_x * 4..(crop_y + y) * stride + (crop_x + crop_w) * 4];
            let dst_row = &mut rgb[y * dw * 3..(y + 1) * dw * 3];
            for (s, d) in src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<3>().0.iter_mut()) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
            }
        }
    } else {
        let sx = (crop_w as f64) / (dw as f64);
        let sy = (crop_h as f64) / (dh as f64);
        let mut x0s = Vec::with_capacity(dw);
        let mut x1s = Vec::with_capacity(dw);
        let mut xws = Vec::with_capacity(dw);
        for dx in 0..dw {
            let fx = ((dx as f64) + 0.5) * sx - 0.5;
            let x0 = fx.floor().clamp(0.0, (crop_w - 1) as f64) as usize;
            let x1 = (x0 + 1).min(crop_w - 1);
            let wx = ((fx - (x0 as f64)).clamp(0.0, 1.0) * 256.0).round() as u32;
            x0s.push((crop_x + x0) * 4);
            x1s.push((crop_x + x1) * 4);
            xws.push(wx);
        }
        for dy in 0..dh {
            let fy = ((dy as f64) + 0.5) * sy - 0.5;
            let y0 = fy.floor().clamp(0.0, (crop_h - 1) as f64) as usize;
            let y1 = (y0 + 1).min(crop_h - 1);
            let wy = ((fy - (y0 as f64)).clamp(0.0, 1.0) * 256.0).round() as u32;
            let iwy = 256 - wy;
            let row0 = &bgra[(crop_y + y0) * stride..(crop_y + y0 + 1) * stride];
            let row1 = &bgra[(crop_y + y1) * stride..(crop_y + y1 + 1) * stride];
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
    }

    Some(DecodedRgb { width: dw, height: dh, rgb })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_of_the_screen_can_be_enlarged() {
        // A white pixel at 5, 3 on a black screen.
        let (w, h) = (16, 8);
        let mut bgra = vec![0u8; w * h * 4];
        bgra[(3 * w + 5) * 4..(3 * w + 5) * 4 + 4].fill(255);
        let big = scale_bgra_by(&bgra, w, h, 4, 2, 4, 4, 3.0).unwrap();
        assert_eq!((big.width, big.height), (12, 12));
        let at = |x: usize, y: usize| big.rgb[(y * 12 + x) * 3];
        assert_eq!(at(4, 4), 255, "the middle of the same pixel");
        assert_eq!((at(0, 0), at(11, 11)), (0, 0));
        assert!(scale_bgra_by(&bgra, w, h, 13, 2, 4, 4, 3.0).is_none(), "outside the screen");
        assert!(jpeg_base64(&big, 80).is_some_and(|jpeg| jpeg.starts_with("/9j/")));
    }
}
