//! Looking at the screen without an AI: whether it has stopped moving, whether a
//! click led to anything, and whether a place still looks as it did when the AI
//! saw it. Nothing here leaves the PC.

use crate::imgcodec::{patch_matches_rgb_region, DecodedRgb};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// A tiny grey picture of a screen, to notice that something on it changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Glance {
    pub(crate) columns: usize,
    pub(crate) rows: usize,
    pub(crate) cells: Vec<u8>,
}

/// How much a screen moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moves {
    /// At most a blinking cursor.
    No,
    /// Something small, such as a spinner or an animated picture.
    ALittle,
    /// A page that loads, a window that opens or a film.
    ALot,
}

impl Glance {
    /// The side of a cell, in pixels.
    pub(crate) const CELL: usize = 16;
    /// So much lighter or darker isn't noise.
    pub(crate) const DIFFERS: u8 = 3;

    pub fn of(bgra: &[u8], width: usize, height: usize) -> Option<Self> {
        let (columns, rows) = (width / Self::CELL, height / Self::CELL);
        if columns == 0 || rows == 0 || bgra.len() < width * height * 4 {
            return None;
        }
        let mut cells = Vec::with_capacity(columns * rows);
        for row in 0..rows {
            for column in 0..columns {
                let mut sum = 0u32;
                for y in (0..Self::CELL).step_by(2) {
                    let from = ((row * Self::CELL + y) * width + column * Self::CELL) * 4;
                    for pixel in bgra[from..from + Self::CELL * 4].as_chunks::<4>().0 {
                        sum += u32::from(pixel[0]) + 2 * u32::from(pixel[1]) + u32::from(pixel[2]);
                    }
                }
                cells.push((sum / (4 * (Self::CELL * Self::CELL / 2) as u32)) as u8);
            }
        }
        Some(Self { columns, rows, cells })
    }

    /// The cells that look different, as columns and rows.
    pub(crate) fn changes<'a>(&'a self, now: &'a Glance) -> impl Iterator<Item = (usize, usize)> + 'a {
        let same_screen = self.columns == now.columns && self.rows == now.rows;
        (0..self.cells.len())
            .filter(move |&i| !same_screen || self.cells[i].abs_diff(now.cells[i]) >= Self::DIFFERS)
            .map(|i| (i % self.columns, i / self.columns))
    }

    /// Not even a cursor has blinked.
    pub fn same(&self, now: &Glance) -> bool {
        self.changes(now).next().is_none()
    }

    pub fn moves(&self, now: &Glance) -> Moves {
        match self.changes(now).count() {
            0..=2 => Moves::No,
            n if n <= self.cells.len() / 100 => Moves::ALittle,
            _ => Moves::ALot,
        }
    }

    /// Whether something has come up since this, and not only gone on moving as it did
    /// between `earlier` and this, such as a film.
    pub fn came_up(&self, earlier: &Glance, now: &Glance) -> bool {
        let mut moved = vec![false; self.cells.len()];
        for (column, row) in earlier.changes(self) {
            for r in row.saturating_sub(2)..(row + 3).min(self.rows) {
                for c in column.saturating_sub(2)..(column + 3).min(self.columns) {
                    moved[r * self.columns + c] = true;
                }
            }
        }
        self.changes(now).filter(|(c, r)| !moved[r * self.columns + c]).count() > 2
    }

    /// This screen as it was in an older picture of it, as far as that tells: something else is where that
    /// differs from the one from `now`. They may be smaller than the screen.
    pub fn as_it_was(&self, was: &DecodedRgb, now: &DecodedRgb) -> Self {
        let mut older = self.clone();
        let (width, height) = (now.width, now.height);
        if (was.width, was.height) != (width, height) || width < self.columns || height < self.rows {
            return older;
        }
        let shade = |picture: &DecodedRgb, column: usize, row: usize| {
            let part = |at: usize, of: usize, size: usize| at * size / of..(at + 1) * size / of;
            let (across, down) = (part(column, self.columns, width), part(row, self.rows, height));
            let pixels = (across.len() * down.len()) as u32;
            let line = |y: usize| picture.rgb[(y * width + across.start) * 3..(y * width + across.end) * 3].as_chunks::<3>().0;
            let sum: u32 = down.flat_map(line).map(|[r, g, b]| u32::from(*r) + 2 * u32::from(*g) + u32::from(*b)).sum();
            (sum / (4 * pixels)) as u8
        };
        for (i, cell) in older.cells.iter_mut().enumerate() {
            let (column, row) = (i % self.columns, i / self.columns);
            if shade(was, column, row).abs_diff(shade(now, column, row)) >= Self::DIFFERS {
                *cell ^= 0x80;
            }
        }
        older
    }

    /// Whether a cell is right at a place, which is in pixels.
    fn is_at((column, row): (usize, usize), (x, y): (i32, i32)) -> bool {
        (column as i32 - x / Self::CELL as i32).abs() <= 5 && (row as i32 - y / Self::CELL as i32).abs() <= 2
    }

    /// Whether anything changed, apart from what was clicked: a button changes its looks just because
    /// the pointer is there.
    pub fn changed_beside(&self, now: &Glance, clicked: &Spot) -> bool {
        self.changes(now).filter(|cell| !clicked.has(*cell)).count() > 1
    }

    /// Whether anything changed beside a thing, in the rows that it lies in. It is left, top, width and height.
    pub fn row_changed(&self, now: &Glance, thing: [i32; 4]) -> bool {
        let [left, top, width, height] = thing;
        let (it, cell) = (Spot { at: (left + width / 2, top + height / 2), thing: Some(thing) }, Self::CELL as i32);
        let rows = top.div_euclid(cell)..=(top + height).div_euclid(cell);
        self.changes(now).filter(|cell| rows.contains(&(cell.1 as i32)) && !it.has(*cell)).count() > 2
    }

    /// Whether so much did, that it must be what the click or the keys led to. Something small may only be
    /// another row that isn't chosen any more, or a box that has lost the keyboard.
    pub fn changed_much(&self, now: &Glance, clicked: Option<&Spot>) -> bool {
        self.changes(now).filter(|cell| !clicked.is_some_and(|it| it.has(*cell))).count() > self.cells.len() / 25
    }

    /// The smallest box around all that looks different, in pixels: left, top, width and height.
    pub fn changed_in(&self, now: &Glance) -> Option<[i32; 4]> {
        let mut around: Option<[usize; 4]> = None;
        for (c, r) in self.changes(now) {
            let [left, top, right, bottom] = around.unwrap_or([c, r, c, r]);
            around = Some([left.min(c), top.min(r), right.max(c), bottom.max(r)]);
        }
        let cell = |n: usize| (n * Self::CELL) as i32;
        around.map(|[left, top, right, bottom]| [cell(left), cell(top), cell(right + 1 - left), cell(bottom + 1 - top)])
    }

    /// Whether more than a blinking cursor changed right there.
    pub fn changed_at(&self, now: &Glance, at: (i32, i32)) -> bool {
        self.changes(now).filter(|cell| Self::is_at(*cell, at)).count() > 2
    }
}

/// Where a click or some text ended up, in pixels on the screen.
#[derive(Debug, Clone, Copy)]
pub struct Spot {
    pub at: (i32, i32),
    /// All of the button or the box there, if that's known: left, top, width and height.
    pub thing: Option<[i32; 4]>,
}

impl Spot {
    pub(crate) fn has(&self, (column, row): (usize, usize)) -> bool {
        let cell = |pixel: i32| pixel.div_euclid(Glance::CELL as i32);
        let within = |at: usize, from: i32, size: i32| (cell(from) - 1..=cell(from + size) + 1).contains(&(at as i32));
        let is_on_it = |[left, top, width, height]: [i32; 4]| within(column, left, width) && within(row, top, height);
        Glance::is_at((column, row), self.at) || self.thing.is_some_and(is_on_it)
    }
}

/// Tells when a screen has come to rest after something was done. What goes on
/// moving in the same place, such as a film or a spinner, is let be after a while.
pub struct Stillness {
    before: Option<Glance>,
    last: Glance,
    /// Where something has moved.
    moving: Vec<bool>,
    /// Since when nothing at all has moved, and nothing new has.
    quiet: Instant,
    nothing_new: Instant,
    /// It doesn't look as it did before.
    pub changed: bool,
}

impl Stillness {
    /// How long something may go on moving in one place before it's let be.
    const LET_BE: Duration = Duration::from_millis(1000);

    /// `before` is how it looked before anything was done.
    pub fn new(before: Option<Glance>, first: Glance, now: Instant) -> Self {
        let changed = before.as_ref().is_some_and(|b| b.moves(&first) != Moves::No);
        Self { before, moving: vec![false; first.cells.len()], last: first, quiet: now, nothing_new: now, changed }
    }

    pub fn look(&mut self, at: Glance, now: Instant) {
        if self.last.moves(&at) != Moves::No {
            self.quiet = now;
            let columns = at.columns;
            let known = |moving: &[bool], (c, r): (usize, usize)| {
                (r.saturating_sub(1)..=r + 1)
                    .flat_map(|r| (c.saturating_sub(1)..=c + 1).map(move |c| (c, r)))
                    .any(|(c, r)| c < columns && moving.get(r * columns + c) == Some(&true))
            };
            let cells: Vec<(usize, usize)> = self.last.changes(&at).collect();
            if cells.iter().filter(|cell| !known(&self.moving, **cell)).count() > 2 {
                self.nothing_new = now;
            }
            for (c, r) in cells {
                if let Some(cell) = self.moving.get_mut(r * columns + c) {
                    *cell = true;
                }
            }
        }
        self.changed |= self.before.as_ref().is_some_and(|b| b.moves(&at) != Moves::No);
        self.last = at;
    }

    /// Whether it has been still for so long.
    pub fn rests(&self, now: Instant, still: Duration) -> bool {
        now - self.quiet >= still || now - self.nothing_new >= Self::LET_BE
    }

    /// Whether something still moves, for someone who waited for it to have been
    /// `still` for so long.
    pub fn still_moves(&self, now: Instant, still: Duration) -> bool {
        now - self.quiet < still
    }

    pub fn now(&self) -> &Glance {
        &self.last
    }
}

/// A small part of the screen, to see whether something is still where it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patch(pub Vec<u8>);

impl Patch {
    /// How many pixels look different.
    fn differs(&self, now: &Patch) -> usize {
        let (a, b) = (self.0.as_chunks::<4>().0, now.0.as_chunks::<4>().0);
        let differs = |(a, b): &(&[u8; 4], &[u8; 4])| (0..3).map(|i| u16::from(a[i].abs_diff(b[i]))).sum::<u16>() > 48;
        a.iter().zip(b).filter(differs).count() + a.len().abs_diff(b.len())
    }

    /// A cursor that blinks in it is fine.
    pub fn same(&self, now: &Patch) -> bool {
        self.differs(now) * 25 <= self.0.len() / 4
    }

    /// Something small in it is different, such as a box that has been ticked.
    pub fn changed(&self, now: &Patch) -> bool {
        self.differs(now) >= 25
    }
}

/// A narrow part of a screen from the top to the bottom, to see how far a list has scrolled. Every row
/// of pixels in it has a number for each column, and rows that look the same have the same one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Strip(Vec<[u64; Strip::COLUMNS]>);

/// How many pixels a list has gone down, and where on the screen it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scrolled {
    pub down: i32,
    pub top: i32,
    pub height: i32,
}

impl Strip {
    pub const WIDTH: usize = 320;
    const COLUMNS: usize = 4;

    /// Of one color all the way, there is nothing to tell a row by. The row under the pointer often
    /// has one of its own.
    const EMPTY: u64 = 0;

    pub fn of(bgra: &[u8], width: usize) -> Self {
        let number = |pixels: &[u8]| {
            let pixels = pixels.as_chunks::<4>().0;
            let color = |pixel: &[u8; 4]| u64::from(u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]));
            if pixels.windows(2).all(|two| color(&two[0]) == color(&two[1])) {
                return Self::EMPTY;
            }
            pixels.iter().fold(0xcbf2_9ce4_8422_2325, |all, pixel| (all ^ color(pixel)).wrapping_mul(0x0100_0000_01b3)) | 1
        };
        let column = (width / Self::COLUMNS).max(1) * 4;
        let row = |row: &[u8]| std::array::from_fn(|c| number(row.get(c * column..(c + 1) * column).unwrap_or_default()));
        Self(bgra.chunks_exact(width.max(1) * 4).map(row).collect())
    }

    /// How far what is here has gone by `now`. Nothing when it hasn't, or when nobody can tell: it has
    /// gone further than what shows, or one row looks like the next.
    pub fn scrolled_by(&self, now: &Strip) -> Option<Scrolled> {
        /// So many rows of pixels that aren't like any other have to say the same.
        const LEAST: f64 = 6.0;
        /// What is in more places than this says nothing about any of them.
        const OFTEN: usize = 30;
        /// How much it counts against a list that something has changed outside it, such as a line below
        /// that says which rows can be seen.
        const OUTSIDE: f64 = 0.5;
        if self.0.len() != now.0.len() {
            return None;
        }
        let differs = |y: &usize| self.0[*y] != now.0[*y];
        let (top, end) = ((0..now.0.len()).find(differs)?, (0..now.0.len()).rfind(differs)? + 1);
        let all = || (top..end).flat_map(|y| (0..Self::COLUMNS).map(move |c| (y, c)));
        // Where each number is, before and now. The fewer places, the more it says.
        let mut places: HashMap<(usize, u64), [Vec<usize>; 2]> = HashMap::new();
        for (n, strip) in [self, now].into_iter().enumerate() {
            for (y, c) in all().filter(|(y, c)| strip.0[*y][*c] != Self::EMPTY) {
                places.entry((c, strip.0[y][c])).or_default()[n].push(y);
            }
        }
        places.retain(|_, [before, now]| before.len().max(now.len()) <= OFTEN);
        let says = |[before, now]: &[Vec<usize>; 2]| 1.0 / before.len().max(now.len()) as f64;
        // How much there is that would have gone so far.
        let mut ways: HashMap<i32, f64> = HashMap::new();
        for at in places.values() {
            for (before, now) in at[0].iter().flat_map(|before| at[1].iter().map(move |now| (*before, *now))) {
                *ways.entry(before as i32 - now as i32).or_default() += says(at);
            }
        }
        ways.remove(&0);
        let most = ways.values().copied().fold(0.0, f64::max);
        let telling = |strip: &Strip| -> Vec<(usize, usize, f64)> {
            all().filter_map(|(y, c)| places.get(&(c, strip.0[y][c])).map(|at| (y, c, says(at)))).collect()
        };
        let (tells_before, tells_now) = (telling(self), telling(now));
        // The list is where nearly everything has gone that way, and as much that is new. Returns how well
        // that fits, how much says so, and the first and the last row of it.
        let fits = |down: i32| {
            // What shows both before and now is higher up in one of them.
            let (high, low, tells) = if down > 0 { (now, self, &tells_now) } else { (self, now, &tells_before) };
            let far = down.unsigned_abs() as usize;
            let whole: f64 = tells.iter().map(|(.., much)| much).sum();
            let (mut sum, mut same, mut so_far, mut within, mut next) = (0.0, 0.0, 0.0, 0.0, 0);
            let mut from = (f64::MAX, 0.0, top);
            let mut best = (f64::MIN, 0.0, top, top);
            for (y, c, much) in tells {
                let has_gone = low.0.get(y + far).is_some_and(|row| row[*c] == high.0[*y][*c]);
                if has_gone && sum < from.0 {
                    from = (sum, same, *y);
                }
                sum += if has_gone { much * (1.0 + OUTSIDE) } else { -much * (1.0 - OUTSIDE) };
                same += if has_gone { *much } else { 0.0 };
                so_far += much;
                while let Some((_, _, much)) = tells.get(next).filter(|(below, ..)| *below <= y + far) {
                    (within, next) = (within + much, next + 1);
                }
                let fits = sum - from.0 - OUTSIDE * (whole - (within - so_far));
                if has_gone && fits > best.0 {
                    best = (fits, same - from.1, from.2, *y);
                }
            }
            (down, best)
        };
        let all: Vec<_> = ways.iter().filter(|(_, much)| **much >= LEAST.max(0.3 * most)).map(|(down, _)| fits(*down)).collect();
        let (down, (best, same, first, last)) = *all.iter().max_by(|a, b| a.1.0.total_cmp(&b.1.0))?;
        // A picture in a row looks almost the same a pixel further down. But if it also fits somewhere
        // else, one row looks like the next.
        let elsewhere = || all.iter().any(|(other, (fits, ..))| (other - down).abs() > 4 && *fits >= best - 0.5 * same);
        if best < 0.0 || same < LEAST || elsewhere() {
            return None;
        }
        Some(Scrolled { down, top: first as i32, height: (last + 1 - first) as i32 + down.abs() })
    }
}

/// Part of a screen, in thousandths of it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub screen: usize,
    pub x: f64,
    pub y: f64,
    /// Both how wide and how high it is, since a thousandth is longer across.
    pub size: f64,
}

impl Area {
    /// So much of the screen is shown when something needs a closer look. An AI
    /// can point a tenth of the screen wrong in a picture of all of it.
    pub const CLOSER: f64 = 300.0;

    /// The part around a place, and never outside the screen.
    pub fn around(screen: usize, x: f64, y: f64) -> Self {
        let start = |middle: f64| (middle - Self::CLOSER / 2.0).clamp(0.0, 1000.0 - Self::CLOSER);
        Self { screen, x: start(x), y: start(y), size: Self::CLOSER }
    }

    /// A place in a picture of only this part, as a place on the screen.
    pub fn on_screen(&self, x: f64, y: f64) -> (f64, f64) {
        (self.x + x * self.size / 1000.0, self.y + y * self.size / 1000.0)
    }
}

/// The windows that matter when a picture is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Windows {
    /// The one in use, and the screen it's on.
    pub in_use: u64,
    pub on: Option<usize>,
    /// The one in front on the screen in the picture. What an AI writes is meant for that.
    pub in_front: u64,
}

/// A screen as the AI saw it.
#[derive(Clone)]
pub struct Seen {
    /// Which screen it was.
    pub screen: usize,
    pub windows: Windows,
    pub picture: DecodedRgb,
}

impl Seen {
    /// Whether it looks the same around a place, in thousandths of the screen.
    /// A cursor that blinks there or a new shade of a button doesn't count.
    pub fn same_at(&self, now: &Seen, x: f64, y: f64) -> bool {
        // About as large as a button with some room around it.
        self.same_around(now, x, y, 37.0)
    }

    /// The same, but only for the line of text there. A bar may fill up right above or below it.
    pub fn same_line_at(&self, now: &Seen, x: f64, y: f64) -> bool {
        self.same_around(now, x, y, 6.0)
    }

    fn same_around(&self, now: &Seen, x: f64, y: f64, far: f64) -> bool {
        let around = (x - 42.0, y - far, 84.0, 2.0 * far);
        self.screen == now.screen && patch_matches_rgb_region(&self.picture, &now.picture, true, x, y, Some(around))
    }

    /// Whether there is nothing new to show, apart from a blinking cursor and the clock. A row
    /// that is marked may be only a little darker, and a tick in a box is small.
    pub fn same(&self, now: &Seen) -> bool {
        /// So wide and high is a cursor, at the most.
        const CURSOR: (usize, usize) = (4, 60);
        let (a, b) = (&self.picture, &now.picture);
        if self.screen != now.screen || (a.width, a.height) != (b.width, b.height) {
            return false;
        }
        let by_the_clock = |x: usize, y: usize| 5 * x >= 4 * a.width && 100 * y >= 93 * a.height;
        let differs = |(a, b): (&[u8; 3], &[u8; 3])| a != b && a.iter().zip(b).map(|(a, b)| u16::from(a.abs_diff(*b))).sum::<u16>() > 24;
        let (mut left, mut right, mut top) = (usize::MAX, 0, None);
        for (at, pixels) in a.rgb.as_chunks::<3>().0.iter().zip(b.rgb.as_chunks::<3>().0).enumerate() {
            if differs(pixels) {
                let (x, y) = (at % a.width, at / a.width);
                if !by_the_clock(x, y) {
                    (left, right) = (left.min(x), right.max(x));
                    if right - left >= CURSOR.0 || y - *top.get_or_insert(y) >= CURSOR.1 {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Not a single pixel has changed.
    pub fn is_identical(&self, now: &Seen) -> bool {
        self.screen == now.screen && self.picture.width == now.picture.width && self.picture.rgb == now.picture.rgb
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 640;
    const H: usize = 320;

    /// A grey screen with a white box on it.
    fn screen(left: usize, top: usize, w: usize, h: usize) -> Vec<u8> {
        let mut bgra = vec![90u8; W * H * 4];
        for y in top..top + h {
            bgra[(y * W + left) * 4..(y * W + left + w) * 4].fill(255);
        }
        bgra
    }

    fn glance(bgra: &[u8]) -> Glance {
        Glance::of(bgra, W, H).unwrap()
    }

    /// A list below a heading. It has been scrolled so many pixels, and `says` tells which words stand on
    /// a row.
    fn list(scrolled: i32, pointer: Option<i32>, says: impl Fn(i32) -> i32) -> Strip {
        const ROW: i32 = 30;
        // Something that looks different in every row, as letters do.
        let ink = |words: i32, x: i32, y: i32| {
            let mixed = [(words, 0x9e37_79b1u32), (x / 5, 0x85eb_ca77), (y, 0xc2b2_ae3d)].iter().fold(0, |all, (n, by)| all ^ (*n as u32).wrapping_mul(*by));
            (mixed ^ (mixed >> 15)).wrapping_mul(0x2c1b_3c6d) >> 30 == 0
        };
        let mut bgra = vec![250u8; Strip::WIDTH * 700 * 4];
        let mut dot = |x: i32, y: i32, shade: u8| bgra[(y as usize * Strip::WIDTH + x as usize) * 4..][..3].fill(shade);
        for y in 0..700 {
            let (inside, row, line) = ((100..640).contains(&y), (y - 100 + scrolled) / ROW, (y - 100 + scrolled) % ROW);
            for x in 0..Strip::WIDTH as i32 {
                let written = if inside { (8..22).contains(&line) && ink(says(row), x, line) } else { (20..34).contains(&y) && ink(999, x, y) };
                if written {
                    dot(x, y, 40);
                } else if inside && pointer.is_some_and(|at| (at - 100 + scrolled) / ROW == row) {
                    dot(x, y, 220);
                }
            }
        }
        Strip::of(&bgra, Strip::WIDTH)
    }

    #[test]
    fn a_picture_tells_how_far_a_list_has_scrolled() {
        let own = |row: i32| row;
        let far = |from: i32, to: i32| list(from, None, own).scrolled_by(&list(to, None, own));
        for (from, to) in [(0, 72), (72, 0), (300, 720), (300, 301)] {
            let scrolled = far(from, to).unwrap();
            assert_eq!(scrolled.down, to - from);
            assert!(scrolled.top >= 100 && scrolled.top < 130 && scrolled.top + scrolled.height > 610, "{scrolled:?}");
        }
        assert_eq!(far(90, 90), None);
        assert_eq!(far(0, 900), None, "nothing of what was there can be seen");
        // The row under the pointer has another color, and that stays where the pointer is.
        let pointed = |scrolled| list(scrolled, Some(400), own);
        assert_eq!(pointed(0).scrolled_by(&pointed(150)).unwrap().down, 150);
        // One row looks like the next, or it's something else.
        let same = |scrolled| list(scrolled, None, |_| 17);
        assert_eq!(same(0).scrolled_by(&same(72)), None);
        assert_eq!(list(0, None, own).scrolled_by(&list(0, None, |row| 500 + row)), None);
    }

    /// A small list, such as one that opens under a field. The row under the pointer has another color
    /// all the way, and further down is a line that says which rows can be seen.
    #[test]
    fn only_what_has_moved_counts_as_the_list() {
        const TOP: i32 = 100;
        const ROW: i32 = 30;
        let list = |high: i32, scrolled: i32| {
            let mut picture = vec![255u8; Strip::WIDTH * 1000 * 4];
            let mut fill = |left: usize, y: i32, wide: usize, color: u8| picture[(y as usize * Strip::WIDTH + left) * 4..][..wide * 4].fill(color);
            for y in 0..high {
                let (row, down) = ((y + scrolled) / ROW, (y + scrolled) % ROW);
                if row == (high / 2 + scrolled) / ROW {
                    fill(0, TOP + y, Strip::WIDTH, 225);
                }
                if (8..22).contains(&down) {
                    // The names are short, and letters look different in each row of pixels.
                    fill(20, TOP + y, 20 + (row * 37 % 35) as usize, ((row as u32).wrapping_mul(0x9e37_79b1) ^ (down as u32).wrapping_mul(0x85eb_ca77)).to_be_bytes()[0]);
                }
            }
            for y in 0..14 {
                fill(20, 900 + y, 24 + (scrolled / ROW % 7) as usize * 4, 60 + y as u8);
            }
            Strip::of(&picture, Strip::WIDTH)
        };
        for high in [220, 240, 540] {
            for (from, part) in [(0, 0.25), (200, -0.25), (300, 0.5), (60, 0.6), (900, -0.6)] {
                let to = from + (f64::from(high) * part) as i32;
                let scrolled = list(high, from).scrolled_by(&list(high, to)).unwrap_or_else(|| panic!("{high} high, {from} to {to}"));
                assert_eq!(scrolled.down, to - from, "{high} high");
                let (is_within, is_most) = (scrolled.top >= TOP && scrolled.top + scrolled.height <= TOP + high, scrolled.height * 4 > high * 3);
                assert!(is_within && is_most, "{high} high, {from} to {to}: {scrolled:?}");
            }
        }
    }

    /// Names come again in a long list. When everything else is new, one of them says nothing about how far it
    /// has gone.
    #[test]
    fn a_name_that_comes_again_tells_nothing_by_itself() {
        let list = |names: [u32; 9]| {
            let mut picture = vec![255u8; Strip::WIDTH * 400 * 4];
            for (row, name) in names.iter().enumerate() {
                for y in 0..14u32 {
                    let shade = (name.wrapping_mul(0x9e37_79b1) ^ y.wrapping_mul(0x85eb_ca77)).to_be_bytes()[0];
                    let at = ((60 + 30 * row + y as usize) * Strip::WIDTH + 20) * 4;
                    picture[at..at + (20 + (name * 37 % 35) as usize) * 4].fill(shade);
                }
            }
            Strip::of(&picture, Strip::WIDTH)
        };
        let before = list([1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(before.scrolled_by(&list([5, 6, 7, 8, 9, 10, 11, 12, 13])).map(|gone| gone.down), Some(120));
        assert_eq!(before.scrolled_by(&list([14, 15, 16, 4, 17, 18, 19, 20, 21])), None);
        assert_eq!(before.scrolled_by(&list([14, 6, 16, 22, 17, 18, 19, 20, 21])), None);
    }

    #[test]
    fn a_blinking_cursor_is_not_a_page_that_loads() {
        let empty = glance(&screen(0, 0, 0, 0));
        assert_eq!(empty.moves(&empty), Moves::No);
        assert_eq!(empty.moves(&glance(&screen(100, 100, 2, 18))), Moves::No, "a cursor");
        assert_eq!(empty.moves(&glance(&screen(100, 100, 30, 30))), Moves::ALittle, "a spinner");
        assert_eq!(empty.moves(&glance(&screen(100, 100, 300, 200))), Moves::ALot, "a window");
        assert!(Glance::of(&[0; 16], W, H).is_none());
    }

    #[test]
    fn a_screen_has_come_to_rest_when_nothing_new_moves() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let still = Duration::from_millis(300);
        let empty = glance(&screen(0, 0, 0, 0));
        let menu = glance(&screen(200, 40, 160, 200));

        // A menu that opens after a while.
        let mut rest = Stillness::new(Some(empty.clone()), empty.clone(), at(0));
        rest.look(empty.clone(), at(100));
        assert!(!rest.changed);
        rest.look(menu.clone(), at(200));
        assert!(rest.changed && !rest.rests(at(200), still));
        rest.look(menu.clone(), at(400));
        assert!(!rest.rests(at(400), still));
        rest.look(menu.clone(), at(510));
        // Asked at the very moment that it counts as still.
        assert!(rest.rests(at(510), still) && !rest.still_moves(at(510), still));

        // A film that never ends, in one place.
        let mut rest = Stillness::new(None, empty.clone(), at(0));
        let mut ms = 0;
        while !rest.rests(at(ms), still) {
            ms += 100;
            rest.look(if ms % 200 == 0 { menu.clone() } else { empty.clone() }, at(ms));
            assert!(ms < 1500, "it's let be");
        }
        assert!(ms >= 1000 && rest.still_moves(at(ms), still));

        // A page that shows more and more is waited for.
        let mut rest = Stillness::new(None, empty, at(0));
        for n in 1..18 {
            rest.look(glance(&screen(n * 34 - 30, 40, 30, 200)), at(n as u64 * 100));
            assert!(!rest.rests(at(n as u64 * 100), still), "{n}");
        }
    }

    /// An older picture may be smaller than the screen.
    #[test]
    fn a_screen_is_different_where_the_older_picture_is() {
        let picture = |bgra: &[u8], smaller: usize| {
            let (width, height) = (W / smaller, H / smaller);
            let pixel = |x: usize, y: usize| &bgra[(y * smaller * W + x * smaller) * 4..][..3];
            let rgb = (0..height).flat_map(|y| (0..width).flat_map(move |x| [2, 1, 0].map(|c| pixel(x, y)[c]))).collect();
            DecodedRgb { width, height, rgb }
        };
        let (was, is) = (screen(200, 64, 160, 96), screen(200, 160, 160, 96));
        let now = glance(&is);
        for smaller in [1, 2, 4] {
            let older = now.as_it_was(&picture(&was, smaller), &picture(&is, smaller));
            let different: Vec<_> = older.changes(&now).collect();
            assert_eq!(different, glance(&was).changes(&now).collect::<Vec<_>>(), "{smaller} times smaller");
            assert!(now.as_it_was(&picture(&is, smaller), &picture(&is, smaller)).same(&now));
        }
        // Nobody can compare them.
        assert!(now.as_it_was(&picture(&was, 2), &picture(&is, 1)).same(&now));
    }

    /// Someone watches a film while Glide makes a new document.
    #[test]
    fn a_film_is_nothing_that_comes_up() {
        let film = |shade: u8, tab: bool| {
            let mut bgra = screen(0, 0, 0, 0);
            for y in 40..200 {
                bgra[(y * W + 20) * 4..(y * W + 260) * 4].fill(shade);
            }
            for y in 0..if tab { 30 } else { 0 } {
                bgra[(y * W + 400) * 4..(y * W + 520) * 4].fill(230);
            }
            glance(&bgra)
        };
        let (earlier, before) = (film(20, false), film(60, false));
        assert!(!before.came_up(&earlier, &film(140, false)));
        assert!(before.changed_at(&film(140, false), (120, 120)) && !before.changed_at(&film(140, false), (450, 120)));
        assert!(before.came_up(&earlier, &film(140, true)), "a new tab");
        let still = glance(&screen(0, 0, 0, 0));
        assert!(still.came_up(&still, &film(140, false)) && !still.came_up(&still, &still));
    }

    #[test]
    fn a_place_in_a_closer_look_is_the_same_place_on_the_screen() {
        let area = Area::around(1, 600.0, 400.0);
        assert_eq!((area.screen, area.x, area.y), (1, 450.0, 250.0));
        assert_eq!(area.on_screen(500.0, 500.0), (600.0, 400.0));
        // In a corner, the place isn't in the middle of the picture.
        let corner = Area::around(0, 995.0, 2.0);
        assert_eq!((corner.x, corner.y), (700.0, 0.0));
        assert_eq!(corner.on_screen(1000.0, 0.0), (1000.0, 0.0));
    }

    #[test]
    fn a_thing_that_moves_away_is_noticed_and_a_cursor_is_not() {
        let patch = |left: usize, w: usize| {
            let mut bgra = vec![90u8; 96 * 32 * 4];
            for y in 6..26 {
                bgra[(y * 96 + left) * 4..(y * 96 + left + w) * 4].fill(230);
            }
            Patch(bgra)
        };
        assert!(patch(10, 60).same(&patch(10, 60)));
        assert!(patch(10, 60).same(&patch(10, 62)), "a cursor");
        assert!(!patch(10, 60).same(&patch(30, 60)));
        assert!(!patch(10, 60).same(&Patch(Vec::new())));
    }

    /// On a screen at 100 %, a tick box is 13 pixels wide.
    #[test]
    fn a_box_that_is_ticked_is_noticed_wherever_it_is() {
        let patch = |left: usize, dot: usize| {
            let mut bgra = vec![250u8; 96 * 32 * 4];
            for y in 10..10 + dot {
                bgra[(y * 96 + left) * 4..(y * 96 + left + dot) * 4].fill(30);
            }
            Patch(bgra)
        };
        for left in 40..56 {
            assert!(patch(left, 0).changed(&patch(left, 11)), "ticked");
            assert!(patch(left, 0).changed(&patch(left, 5)), "the dot in a radio button");
            assert!(!patch(left, 3).changed(&patch(left, 3)));
        }
        // A letter or a cursor is no reason to say that nothing at all has happened.
        let empty = glance(&screen(0, 0, 0, 0));
        let typed = glance(&screen(100, 100, 7, 10));
        assert!(empty.moves(&typed) == Moves::No && !empty.same(&typed) && empty.same(&empty));
    }

    #[test]
    fn a_button_that_only_lights_up_has_done_nothing() {
        let before = glance(&screen(200, 100, 60, 24));
        // The same button, one shade darker.
        let mut lit = screen(200, 100, 60, 24);
        lit.iter_mut().filter(|c| **c == 255).for_each(|c| *c = 200);
        let at = |at: (i32, i32), thing: Option<[i32; 4]>| Spot { at, thing };
        assert!(!before.changed_beside(&glance(&lit), &at((230, 112), None)));
        // A menu below it.
        let mut menu = lit.clone();
        for y in 130..260 {
            menu[(y * W + 200) * 4..(y * W + 330) * 4].fill(20);
        }
        assert!(before.changed_beside(&glance(&menu), &at((230, 112), Some([200, 100, 60, 24]))));
        // A wide one, clicked at one end.
        let (wide, mut lit) = (glance(&screen(100, 100, 400, 32)), screen(100, 100, 400, 32));
        lit.iter_mut().filter(|c| **c == 255).for_each(|c| *c = 200);
        assert!(wide.changed_beside(&glance(&lit), &at((120, 112), None)));
        assert!(!wide.changed_beside(&glance(&lit), &at((120, 112), Some([100, 100, 400, 32]))));
    }

    #[test]
    fn a_place_that_has_moved_is_noticed() {
        let seen = |left: usize, top: usize| Seen {
            screen: 0,
            windows: Windows::default(),
            picture: DecodedRgb {
                width: W,
                height: H,
                rgb: screen(left, top, 60, 24).as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect(),
            },
        };
        let (x, y) = (230.0 * 1000.0 / W as f64, 112.0 * 1000.0 / H as f64);
        assert!(seen(200, 100).same_at(&seen(200, 100), x, y));
        assert!(!seen(200, 100).same_at(&seen(200, 130), x, y), "the page has moved");
        assert!(seen(200, 100).same_at(&seen(200, 130), 900.0, 900.0), "but not there");
        assert!(!seen(200, 100).same_at(&Seen { screen: 1, ..seen(200, 100) }, x, y), "another screen");
        assert!(seen(200, 100).same(&seen(200, 100)));
        assert!(!seen(200, 100).same(&seen(204, 100)));
    }

    /// Each picture is a lot for Google to take in, so one that says nothing new isn't sent.
    #[test]
    fn a_blinking_cursor_is_nothing_new_to_show_but_a_ticked_box_is() {
        let seen = |w: usize, h: usize| Seen {
            screen: 0,
            windows: Windows::default(),
            picture: DecodedRgb {
                width: W,
                height: H,
                rgb: screen(200, 100, w, h).as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect(),
            },
        };
        assert!(seen(0, 0).same(&seen(2, 26)), "a cursor");
        assert!(!seen(0, 0).same(&seen(11, 11)), "the inside of a small box");
        assert!(!seen(0, 0).same(&seen(9, 3)), "a digit, or a part of a tick");
        assert!(!seen(0, 0).is_identical(&seen(2, 26)) && seen(2, 26).is_identical(&seen(2, 26)));
        // A row that is marked, in the shade that Windows uses for that.
        let paint = |[left, top, w, h]: [usize; 4], to: [u8; 3]| {
            let mut white = seen(W - 200, H - 100);
            for y in top..top + h {
                white.picture.rgb[(y * W + left) * 3..(y * W + left + w) * 3].as_chunks_mut::<3>().0.fill(to);
            }
            white
        };
        let before = paint([0; 4], [0; 3]);
        assert!(!before.same(&paint([210, 150, 300, 20], [0xE5, 0xF3, 0xFF])));
        assert!(before.same(&paint([210, 150, 300, 20], [0xFC, 0xFC, 0xFC])), "nobody sees that");
        // The clock, all of it. The same anywhere else is something new.
        assert!(before.same(&paint([W - 60, H - 14, 50, 12], [0; 3])));
        assert!(!before.same(&paint([W - 300, H - 14, 50, 12], [0; 3])) && !before.same(&paint([W - 60, 150, 50, 12], [0; 3])));
    }
}
