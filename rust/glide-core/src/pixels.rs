// Part 1: High-speed pixel comparison, scroll motion verification, and
// summed-area table OCR contrast masking.

/// Compare two BGRA/RGBA patches of identical byte length.
/// Returns true if the number of pixels with RGB Manhattan distance > 84
/// does not exceed `limit`.
#[inline]
pub fn patch_matches_rgba(first: &[u8], second: &[u8], limit: usize) -> bool {
    let len = first.len();
    if len == 0 || len != second.len() {
        return false;
    }
    let pixels = len / 4;
    let a = &first[..pixels * 4];
    let b = &second[..pixels * 4];

    // Fast path: identical 8-byte blocks skip per-channel arithmetic completely.
    let mut different = 0usize;
    let (a_chunks, ar) = a.as_chunks::<8>();
    let (b_chunks, br) = b.as_chunks::<8>();
    for (ac, bc) in a_chunks.iter().zip(b_chunks.iter()) {
        if ac == bc {
            continue;
        }
        let d0 = ac[0].abs_diff(bc[0]) as u16
            + ac[1].abs_diff(bc[1]) as u16
            + ac[2].abs_diff(bc[2]) as u16;
        if d0 > 84 {
            different += 1;
            if different > limit {
                return false;
            }
        }
        let d1 = ac[4].abs_diff(bc[4]) as u16
            + ac[5].abs_diff(bc[5]) as u16
            + ac[6].abs_diff(bc[6]) as u16;
        if d1 > 84 {
            different += 1;
            if different > limit {
                return false;
            }
        }
    }
    if ar.len() == 4 {
        let d = ar[0].abs_diff(br[0]) as u16
            + ar[1].abs_diff(br[1]) as u16
            + ar[2].abs_diff(br[2]) as u16;
        if d > 84 && different + 1 > limit {
            return false;
        }
    }
    true
}

/// Verify vertical scroll movement around (x, y) in 0..1000 coordinates.
/// Exact port of app/controls/outcome.js `scrollMoved`.
pub fn scroll_moved(
    a: &[u8],
    b: &[u8],
    width: usize,
    height: usize,
    x: f64,
    y: f64,
    dy: f64,
) -> bool {
    if !(x >= 0.0 && y >= 0.0 && x <= 1000.0 && y <= 1000.0) || dy == 0.0 || !dy.is_finite() {
        return false;
    }
    let expected = match width.checked_mul(height).and_then(|v| v.checked_mul(4)) {
        Some(v) => v,
        None => return false,
    };
    if width < 32 || height < 32 || a.len() != expected || b.len() != expected {
        return false;
    }

    let cx = ((x * (width as f64 - 1.0)) / 1000.0).round() as isize;
    let cy = ((y * (height as f64 - 1.0)) / 1000.0).round() as isize;
    let gap = (width / 55).max(2) as isize;
    let stride = width * 4;

    #[derive(Clone, Copy)]
    struct Sample {
        idx: usize,
        row: isize,
        b0: u8,
        b1: u8,
        b2: u8,
        line_bit: u16,
    }

    let radius = ((height as f64) * 0.38).ceil() as isize;
    let row_start = (cy - radius).max(0) as usize;
    let row_end = (cy + radius).min(height as isize).max(0) as usize;
    let row_step = (((height as f64) / 100.0).ceil() as usize).max(1);

    let mut samples = Vec::with_capacity(256);
    let mut row = row_start;
    while row < row_end {
        let row_off = row * stride;
        for line in -4isize..=4isize {
            let col = cx + line * gap;
            if col < 0 || col >= width as isize {
                continue;
            }
            let idx = row_off + (col as usize) * 4;
            let b0 = b[idx];
            let b1 = b[idx + 1];
            let b2 = b[idx + 2];
            let dist = a[idx].abs_diff(b0) as u16
                + a[idx + 1].abs_diff(b1) as u16
                + a[idx + 2].abs_diff(b2) as u16;
            if dist > 105 {
                samples.push(Sample {
                    idx,
                    row: row as isize,
                    b0,
                    b1,
                    b2,
                    line_bit: 1u16 << ((line + 4) as u32),
                });
            }
        }
        row += row_step;
    }

    if samples.len() < 12 {
        return false;
    }

    let max_shift_f = (height as f64) * 0.88;
    let min_span = (height as f64) * 0.08;
    let h_isize = height as isize;
    let stride_isize = stride as isize;

    let best = |direction: isize| -> usize {
        let mut score = 0usize;
        let mut shift = 2isize;
        while (shift as f64) < max_shift_f {
            let delta = shift * direction;
            let byte_delta = delta * stride_isize;
            let mut total = 0usize;
            let mut hits = 0usize;
            let mut lines: u16 = 0;
            let mut first = h_isize;
            let mut last = 0isize;

            for s in &samples {
                let from = s.row + delta;
                if from < 0 || from >= h_isize {
                    continue;
                }
                total += 1;
                let ai = (s.idx as isize + byte_delta) as usize;
                // SAFETY: `from` is within [0, height) and `s.idx` has column < width,
                // so `ai + 2 < width * height * 4 == a.len()`.
                let (a0, a1, a2) = unsafe {
                    (
                        *a.get_unchecked(ai),
                        *a.get_unchecked(ai + 1),
                        *a.get_unchecked(ai + 2),
                    )
                };
                let dist = a0.abs_diff(s.b0) as u16
                    + a1.abs_diff(s.b1) as u16
                    + a2.abs_diff(s.b2) as u16;
                if dist < 56 {
                    hits += 1;
                    lines |= s.line_bit;
                    if s.row < first {
                        first = s.row;
                    }
                    if s.row > last {
                        last = s.row;
                    }
                }
            }
            if hits >= 12
                && (lines & lines.wrapping_sub(1)) != 0
                && ((last - first) as f64) >= min_span
                && (hits as f64) >= (total as f64) * 0.65
                && hits > score {
                    score = hits;
                }
            shift += 1;
        }
        score
    };

    let dir = if dy > 0.0 { 1isize } else { -1isize };
    let forward = best(dir);
    (forward as f64) >= (samples.len() as f64) * 0.25
        && (forward as f64) > (best(-dir) as f64) * 1.12
}

/// Summed-area table local contrast filter for OCR (exact port of app/label-worker.js `mask`).
/// Modifies BGRA buffer in place: white text on colored surface becomes black (0,0,0),
/// background becomes white (255,255,255), alpha preserved.
/// Uses exact integer cross-multiplication to eliminate floating-point division per pixel.
pub fn mask_contrast(data: &mut [u8], w: usize, h: usize) {
    let expected = match w.checked_mul(h).and_then(|v| v.checked_mul(4)) {
        Some(v) => v,
        None => return,
    };
    if w == 0 || h == 0 || data.len() < expected {
        return;
    }

    let stride = w + 1;
    let mut sum = vec![0u64; stride * (h + 1)];
    let mut gray = vec![0u8; w * h];

    // Pass 1: compute grayscale and build summed-area table.
    for y in 0..h {
        let mut row_acc: u64 = 0;
        let row_pix = y * w;
        let prev_sum_row = y * stride;
        let curr_sum_row = (y + 1) * stride;
        let row_bytes = row_pix * 4;
        for x in 0..w {
            let k = row_bytes + x * 4;
            let g =
                ((data[k] as u32) + (data[k + 1] as u32) * 6 + (data[k + 2] as u32) * 3) / 10;
            gray[row_pix + x] = g as u8;
            row_acc += u64::from(g);
            sum[curr_sum_row + x + 1] = sum[prev_sum_row + x + 1] + row_acc;
        }
    }

    // Pass 2: local 33x33 contrast threshold with pure integer comparisons:
    // gray > 194 && gray > box_sum / area + 33 && box_sum / area < 165
    // <=> gray > 194 && (gray - 33) * area > box_sum && box_sum < 165 * area
    const RADIUS: usize = 16;
    for y in 0..h {
        let top = y.saturating_sub(RADIUS);
        let bottom = (y + RADIUS).min(h);
        let a = top * stride;
        let b = bottom * stride;
        let dy = (bottom - top) as u64;
        let row_pix = y * w;
        let row_bytes = row_pix * 4;

        let sum_a = &sum[a..a + stride];
        let sum_b = &sum[b..b + stride];
        let gray_row = &gray[row_pix..row_pix + w];
        let out_row = &mut data[row_bytes..row_bytes + w * 4];

        for (x, &g) in gray_row.iter().enumerate() {
            let fill = if g > 194 {
                let left = x.saturating_sub(RADIUS);
                let right = (x + RADIUS).min(w);
                let box_sum = (sum_b[right] - sum_a[right]) - (sum_b[left] - sum_a[left]);
                let area = ((right - left) as u64) * dy;
                if box_sum < 165 * area && ((g - 33) as u64) * area > box_sum {
                    0u8
                } else {
                    255u8
                }
            } else {
                255u8
            };
            let k = x * 4;
            out_row[k] = fill;
            out_row[k + 1] = fill;
            out_row[k + 2] = fill;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_matches_respects_threshold_and_limit() {
        let a = vec![100u8; 400];
        let mut b = a.clone();
        assert!(patch_matches_rgba(&a, &b, 0));
        b[0] = 184;
        assert!(patch_matches_rgba(&a, &b, 0));
        b[0] = 185;
        assert!(!patch_matches_rgba(&a, &b, 0));
        assert!(patch_matches_rgba(&a, &b, 1));
    }

    #[test]
    fn mask_contrast_extracts_white_text_on_dark_bg() {
        let w = 40;
        let h = 40;
        let mut buf = vec![0u8; w * h * 4];
        for px in buf.as_chunks_mut::<4>().0 {
            px[0] = 40;
            px[1] = 40;
            px[2] = 40;
            px[3] = 255;
        }
        let idx = (20 * w + 20) * 4;
        buf[idx] = 250;
        buf[idx + 1] = 250;
        buf[idx + 2] = 250;
        mask_contrast(&mut buf, w, h);
        assert_eq!(buf[idx], 0);
        assert_eq!(buf[0], 255);
        assert_eq!(buf[idx + 3], 255);
    }
}
