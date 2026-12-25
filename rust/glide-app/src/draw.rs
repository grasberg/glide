//! Shapes for the overlay, painted into premultiplied BGRA pixels.
//!
//! Every shape is a smooth line in the accent color with a dark edge, so it
//! shows on both light and dark windows.

/// Left, top, right, bottom in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Area {
    pub fn new(left: f32, top: f32, width: f32, height: f32) -> Self {
        Self { left, top, right: left + width, bottom: top + height }
    }

    pub fn grow(self, by: f32) -> Self {
        Self {
            left: self.left - by,
            top: self.top - by,
            right: self.right + by,
            bottom: self.bottom + by,
        }
    }

    fn center(self) -> (f32, f32) {
        ((self.left + self.right) / 2.0, (self.top + self.bottom) / 2.0)
    }

    fn overlaps(self, other: Self) -> bool {
        self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }
}

pub struct Canvas<'a> {
    pub pixels: &'a mut [u8],
    pub width: usize,
    pub height: usize,
    /// How much larger than 96 DPI the screen is.
    pub scale: f32,
    pub ink: (u8, u8, u8),
    pub edge: (u8, u8, u8),
}

impl Canvas<'_> {
    /// Room between a mark and what it is drawn around.
    pub fn room(&self) -> f32 {
        6.0 * self.scale
    }

    pub fn circle(&mut self, around: Area) {
        let (cx, cy) = around.center();
        // The oval goes through the corners' surroundings, not through what it marks.
        let rx = ((around.right - around.left) * 0.58).max(10.0 * self.scale) + self.room();
        let ry = ((around.bottom - around.top) * 0.62).max(10.0 * self.scale) + self.room();
        self.stroke(Area::new(cx - rx, cy - ry, rx * 2.0, ry * 2.0), |x, y| {
            let (dx, dy) = ((x - cx) / rx, (y - cy) / ry);
            let far = dx.hypot(dy);
            if far < 0.01 {
                return rx.min(ry);
            }
            // The distance to an oval, close enough near the line.
            (far - 1.0) * far / (dx / rx).hypot(dy / ry).max(1e-6)
        });
    }

    pub fn boxed(&mut self, around: Area) {
        let area = around.grow(self.room());
        let (cx, cy) = area.center();
        let round = (6.0 * self.scale)
            .min((area.right - cx).max(0.0))
            .min((area.bottom - cy).max(0.0));
        let (hx, hy) = (area.right - cx - round, area.bottom - cy - round);
        self.stroke(area, |x, y| {
            let (qx, qy) = ((x - cx).abs() - hx, (y - cy).abs() - hy);
            qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - round
        });
    }

    pub fn arrow(&mut self, from: (f32, f32), to: (f32, f32)) {
        let long = (to.0 - from.0).hypot(to.1 - from.1);
        if long < 1.0 {
            return;
        }
        let head = (16.0 * self.scale).min(long * 0.6);
        let (ux, uy) = ((to.0 - from.0) / long, (to.1 - from.1) / long);
        let wing = |side: f32| {
            let (sin, cos) = (0.55f32 * side).sin_cos();
            (to.0 - head * (ux * cos - uy * sin), to.1 - head * (uy * cos + ux * sin))
        };
        let (a, b) = (wing(1.0), wing(-1.0));
        let area = Area {
            left: from.0.min(to.0).min(a.0).min(b.0),
            top: from.1.min(to.1).min(a.1).min(b.1),
            right: from.0.max(to.0).max(a.0).max(b.0),
            bottom: from.1.max(to.1).max(a.1).max(b.1),
        };
        self.stroke(area, |x, y| {
            to_segment((x, y), from, to)
                .min(to_segment((x, y), to, a))
                .min(to_segment((x, y), to, b))
        });
    }

    /// The background of a label.
    pub fn plate(&mut self, area: Area) {
        let (cx, cy) = area.center();
        let round = (4.0 * self.scale)
            .min((area.right - cx).max(0.0))
            .min((area.bottom - cy).max(0.0));
        let (hx, hy) = (area.right - cx - round, area.bottom - cy - round);
        let line = 1.5 * self.scale;
        let (ink, edge) = (self.ink, self.edge);
        self.each(area.grow(2.0), |x, y| {
            let (qx, qy) = ((x - cx).abs() - hx, (y - cy).abs() - hy);
            let far = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - round;
            [(edge, cover(-far)), (ink, cover(-far).min(cover(far + line)))]
        });
    }

    /// Paint along the places where `distance` is zero.
    fn stroke(&mut self, area: Area, distance: impl Fn(f32, f32) -> f32) {
        let half = 1.75 * self.scale;
        let rim = half + 1.5 * self.scale;
        let (ink, edge) = (self.ink, self.edge);
        self.each(area.grow(rim + 1.0), |x, y| {
            let far = distance(x, y).abs();
            [(edge, cover(rim - far) * 0.85), (ink, cover(half - far))]
        });
    }

    /// Put two layers of color on every pixel in `area`.
    fn each(&mut self, area: Area, layers: impl Fn(f32, f32) -> [((u8, u8, u8), f32); 2]) {
        let left = area.left.floor().max(0.0) as usize;
        let top = area.top.floor().max(0.0) as usize;
        let right = (area.right.ceil().max(0.0) as usize).min(self.width);
        let bottom = (area.bottom.ceil().max(0.0) as usize).min(self.height);
        for y in top..bottom {
            for x in left..right {
                for ((r, g, b), alpha) in layers(x as f32 + 0.5, y as f32 + 0.5) {
                    if alpha <= 0.0 {
                        continue;
                    }
                    let at = (y * self.width + x) * 4;
                    let pixel = &mut self.pixels[at..at + 4];
                    for (under, over) in pixel.iter_mut().zip([b, g, r, 255]) {
                        *under = (over as f32 * alpha + *under as f32 * (1.0 - alpha)).round() as u8;
                    }
                }
            }
        }
    }
}

/// How much of a pixel is covered this far inside an edge.
fn cover(inside: f32) -> f32 {
    (inside + 0.5).clamp(0.0, 1.0)
}

fn to_segment(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let along = ((p.0 - a.0) * dx + (p.1 - a.1) * dy) / (dx * dx + dy * dy).max(1e-6);
    let along = along.clamp(0.0, 1.0);
    (p.0 - a.0 - dx * along).hypot(p.1 - a.1 - dy * along)
}

/// Where a label goes: as close to `wanted` as it can be without covering
/// anything in `taken`, and always on the screen.
pub fn place_label(
    wanted: (f32, f32),
    (width, height): (f32, f32),
    taken: &[Area],
    (screen_w, screen_h): (f32, f32),
    gap: f32,
) -> Area {
    let put = |cx: f32, cy: f32| {
        let left = (cx - width / 2.0).clamp(gap, (screen_w - width - gap).max(gap));
        let top = (cy - height / 2.0).clamp(gap, (screen_h - height - gap).max(gap));
        Area::new(left, top, width, height)
    };
    let first = put(wanted.0, wanted.1);
    let free = |area: &Area| !taken.iter().any(|t| t.overlaps(*area));
    if free(&first) {
        return first;
    }
    taken
        .iter()
        .flat_map(|t| {
            let (cx, cy) = t.center();
            [
                put(cx, t.bottom + gap + height / 2.0),
                put(cx, t.top - gap - height / 2.0),
                put(t.right + gap + width / 2.0, cy),
                put(t.left - gap - width / 2.0, cy),
            ]
        })
        .filter(free)
        .min_by(|a, b| {
            let far = |area: &Area| {
                let (cx, cy) = area.center();
                (cx - wanted.0).hypot(cy - wanted.1)
            };
            far(a).total_cmp(&far(b))
        })
        .unwrap_or(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INK: (u8, u8, u8) = (245, 197, 24);

    fn paint(shape: impl Fn(&mut Canvas)) -> impl Fn(usize, usize) -> [u8; 4] {
        let mut pixels = vec![0u8; 200 * 200 * 4];
        shape(&mut Canvas {
            pixels: &mut pixels,
            width: 200,
            height: 200,
            scale: 1.0,
            ink: INK,
            edge: (16, 49, 61),
        });
        move |x, y| {
            let at = (y * 200 + x) * 4;
            [pixels[at + 2], pixels[at + 1], pixels[at], pixels[at + 3]]
        }
    }

    const YELLOW: [u8; 4] = [INK.0, INK.1, INK.2, 255];

    #[test]
    fn a_mark_goes_around_a_thing_without_covering_it() {
        let thing = Area::new(80.0, 90.0, 40.0, 20.0);
        let shapes: [fn(&mut Canvas); 2] = [
            |c| c.circle(Area::new(80.0, 90.0, 40.0, 20.0)),
            |c| c.boxed(Area::new(80.0, 90.0, 40.0, 20.0)),
        ];
        for shape in shapes {
            let at = paint(shape);
            let mut yellow = 0;
            for y in 0..200 {
                for x in 0..200 {
                    yellow += usize::from(at(x, y) == YELLOW);
                    let inside = (x as f32) >= thing.left
                        && (x as f32) < thing.right
                        && (y as f32) >= thing.top
                        && (y as f32) < thing.bottom;
                    // The corners of a wide thing may touch an oval's dark edge.
                    let corner = !(86..114).contains(&x) && !(93..107).contains(&y);
                    assert!(!inside || corner || at(x, y)[3] == 0, "covered at {x},{y}");
                }
            }
            assert!(yellow > 200, "{yellow}");
            assert_eq!(at(10, 10), [0; 4]);
        }
    }

    #[test]
    fn an_arrow_has_its_head_where_it_points() {
        let at = paint(|c| c.arrow((180.0, 180.0), (40.0, 60.0)));
        let near = |x: usize, y: usize| {
            (y - 14..y + 14)
                .flat_map(|py| (x - 14..x + 14).map(move |px| (px, py)))
                .filter(|&(px, py)| at(px, py) == YELLOW)
                .count()
        };
        assert_eq!(at(40, 60), YELLOW);
        assert!(near(40, 60) > near(180, 180) * 2, "{} and {}", near(40, 60), near(180, 180));
        // Nothing to point along.
        let none = paint(|c| c.arrow((5.0, 5.0), (5.0, 5.0)));
        assert_eq!(none(5, 5), [0; 4]);
    }

    #[test]
    fn shapes_past_the_edge_of_the_screen_are_cut_off() {
        let _ = paint(|c| c.circle(Area::new(-50.0, -50.0, 120.0, 120.0)));
        let _ = paint(|c| c.boxed(Area::new(150.0, 150.0, 200.0, 200.0)));
        let _ = paint(|c| c.arrow((-20.0, 400.0), (199.0, 0.0)));
    }

    #[test]
    fn a_label_moves_off_what_it_describes() {
        let screen = (1000.0, 600.0);
        let mark = Area::new(400.0, 300.0, 100.0, 50.0);
        let size = (120.0, 30.0);
        let free = place_label((100.0, 100.0), size, &[mark], screen, 8.0);
        assert_eq!(free, Area::new(40.0, 85.0, 120.0, 30.0));
        let moved = place_label((450.0, 330.0), size, &[mark], screen, 8.0);
        assert!(!moved.overlaps(mark), "{moved:?}");
        // At the bottom of the screen it goes above instead.
        let low = Area::new(400.0, 560.0, 100.0, 40.0);
        let above = place_label((450.0, 590.0), size, &[low], screen, 8.0);
        assert!(above.bottom <= low.top, "{above:?}");
        // With no room anywhere it's still on the screen.
        let all = Area::new(0.0, 0.0, 1000.0, 600.0);
        let kept = place_label((990.0, 590.0), size, &[all], screen, 8.0);
        assert!(kept.right <= 1000.0 && kept.bottom <= 600.0);
    }
}
