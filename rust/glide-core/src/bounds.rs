//! Display/bar placement geometry, detail crop rectangle math, and focus-region guard geometry.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone)]
pub struct FocusField {
    pub id: Option<String>,
    pub rect: BoxRect,
}

#[derive(Debug, Clone)]
pub struct FocusSnapshot {
    pub window: Option<String>,
    pub frame: Option<BoxRect>,
    pub field: Option<FocusField>,
    /// Whether what has the keyboard can be written in, if the app tells.
    pub writes: Option<bool>,
    /// It's a box with one line, such as one to search in.
    pub one_line: bool,
    /// It's in a menu.
    pub menu: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KeyAreaResult {
    Changed,
    Unknown,
    Area(BoxRect),
}

#[inline]
pub fn still(a: BoxRect, b: BoxRect) -> bool {
    (a.x - b.x).abs() < 1.0
        && (a.y - b.y).abs() < 1.0
        && (a.w - b.w).abs() < 1.0
        && (a.h - b.h).abs() < 1.0
}

#[inline]
pub fn overlap(a: BoxRect, b: BoxRect) -> Option<BoxRect> {
    let x = a.x.max(b.x).max(0.0);
    let y = a.y.max(b.y).max(0.0);
    let w = (a.x + a.w).min(b.x + b.w).min(1000.0) - x;
    let h = (a.y + a.h).min(b.y + b.h).min(1000.0) - y;
    if w > 0.0 && h > 0.0 {
        Some(BoxRect { x, y, w, h })
    } else {
        None
    }
}

pub fn guard_key_area(seen: &FocusSnapshot, now: &FocusSnapshot, touched: bool) -> KeyAreaResult {
    if seen.window.is_none() || now.window.is_none() {
        return KeyAreaResult::Unknown;
    }
    if seen.window != now.window {
        return KeyAreaResult::Changed;
    }

    const EVERYTHING: BoxRect = BoxRect {
        x: 0.0,
        y: 0.0,
        w: 1000.0,
        h: 1000.0,
    };

    if seen.field.is_some() != now.field.is_some() {
        return KeyAreaResult::Changed;
    }

    if let (Some(sf), Some(nf)) = (&seen.field, &now.field) {
        if sf.id != nf.id || !still(sf.rect, nf.rect) {
            return KeyAreaResult::Changed;
        }
        let frame = seen.frame.unwrap_or(EVERYTHING);
        let area = overlap(sf.rect, frame);
        let tiny = area.is_some_and(|a| a.w < 10.0 || a.h < 6.0);
        if !touched
            && !tiny
            && area.is_none_or(|a| a.w * a.h <= (frame.w * frame.h) / 2.0)
        {
            return match area {
                Some(a) => KeyAreaResult::Area(a),
                None => KeyAreaResult::Unknown,
            };
        }
    }

    let (Some(sf), Some(nf)) = (seen.frame, now.frame) else {
        return KeyAreaResult::Unknown;
    };
    if !still(sf, nf) {
        return KeyAreaResult::Changed;
    }
    match overlap(sf, EVERYTHING) {
        Some(a) => KeyAreaResult::Area(a),
        None => KeyAreaResult::Unknown,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetailRectOut {
    pub pixel_rect: BoxRect,
    pub norm_region: BoxRect,
}

pub fn detail_rect(
    width: f64,
    height: f64,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) -> Result<DetailRectOut, &'static str> {
    let left = ((width * x) / 1000.0).ceil();
    let top = ((height * y) / 1000.0).ceil();
    let wide = ((width * (x + w)) / 1000.0).floor() - left;
    let tall = ((height * (y + h)) / 1000.0).floor() - top;

    if !(wide > 0.0
        && tall > 0.0
        && left >= 0.0
        && top >= 0.0
        && left + wide <= width
        && top + tall <= height)
    {
        return Err("Invalid region");
    }

    Ok(DetailRectOut {
        pixel_rect: BoxRect {
            x: left,
            y: top,
            w: wide,
            h: tall,
        },
        norm_region: BoxRect {
            x: (left * 1000.0) / width,
            y: (top * 1000.0) / height,
            w: (wide * 1000.0) / width,
            h: (tall * 1000.0) / height,
        },
    })
}

#[allow(clippy::too_many_arguments)]
pub fn place_bar_bounds(
    ax: f64,
    ay: f64,
    aw: f64,
    ah: f64,
    sw: f64,
    sh: f64,
    center: f64,
    top: f64,
) -> BoxRect {
    let within = |val: f64, low: f64, high: f64| high.min(low.max(val.ceil()));
    let width = within(sw, 180.0, aw.min(480.0));
    let height = within(sh, 42.0, ah - 24.0);
    let x = ax.max((center - width / 2.0).round().min(ax + aw - width));
    let y = ay.max(top.min(ay + ah - height));
    BoxRect {
        x,
        y,
        w: width,
        h: height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn box_rect(x: f64, y: f64, w: f64, h: f64) -> BoxRect {
        BoxRect { x, y, w, h }
    }

    #[test]
    fn guard_key_area_rejects_missing_window_and_field_transitions() {
        let frame = box_rect(0.0, 0.0, 800.0, 600.0);
        let field = FocusField {
            id: Some("edit-1".into()),
            rect: box_rect(100.0, 100.0, 200.0, 40.0),
        };
        let with_field = FocusSnapshot {
            window: Some("w1".into()),
            frame: Some(frame),
            field: Some(field),
            writes: Some(true),
            one_line: true,
            menu: false,
        };
        let no_field = FocusSnapshot {
            field: None,
            writes: Some(false),
            ..with_field.clone()
        };
        let no_win = FocusSnapshot {
            window: None,
            ..no_field.clone()
        };

        assert_eq!(guard_key_area(&no_win, &no_win, false), KeyAreaResult::Unknown);
        assert_eq!(guard_key_area(&with_field, &no_win, false), KeyAreaResult::Unknown);
        assert_eq!(guard_key_area(&with_field, &no_field, false), KeyAreaResult::Changed);
        assert_eq!(guard_key_area(&no_field, &with_field, false), KeyAreaResult::Changed);
        assert_eq!(
            guard_key_area(&with_field, &with_field, false),
            KeyAreaResult::Area(box_rect(100.0, 100.0, 200.0, 40.0))
        );
    }
}
