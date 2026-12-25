//! Reading text in a picture of the screen, with what Windows has for it. Some
//! apps don't tell what is on their buttons, but anyone can read it. The picture
//! and the text never leave this process, apart from where the wanted words are.

use crate::names::{distance, plain, slips, whole, without_kind};
use std::collections::HashMap;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, SRCCOPY,
};

/// A word and where it is, in pixels on the screen.
#[derive(Debug, Clone)]
pub struct Word {
    pub text: String,
    pub rect: RECT,
}

/// What is right at a place.
#[derive(Default)]
pub struct There {
    /// What is written on the button, or whatever it is.
    pub lines: Vec<Vec<Word>>,
    /// Something is written or drawn there, also when nobody can read it.
    pub drawn: bool,
}

/// So far to each side of a place, and up and down, is looked at closely.
pub const WIDE: i32 = 160;
pub const HIGH: i32 = 22;

/// So many parts of a large picture are read at the same time. The middle of it, where an AI often
/// points, isn't between two of them.
const PARTS: usize = 3;

pub struct Reader {
    /// Each of them reads one picture at a time.
    engines: Vec<OcrEngine>,
}

impl Reader {
    pub fn new() -> Self {
        // Any language will do for the letters, if Windows can't read the person's own.
        let engine = || {
            OcrEngine::TryCreateFromUserProfileLanguages().ok().or_else(|| {
                let languages = OcrEngine::AvailableRecognizerLanguages().ok()?;
                OcrEngine::TryCreateFromLanguage(&languages.GetAt(0).ok()?).ok()
            })
        };
        Self { engines: (0..PARTS).map_while(|_| engine()).collect() }
    }

    pub fn can_read(&self) -> bool {
        !self.engines.is_empty() || cfg!(test)
    }

    /// The lines of text in a part of the screen. Most is read when it's a little `enlarged`: of
    /// small letters, up to ten times fewer words are missed, and of large ones not more.
    pub fn read_screen(&self, area: RECT, enlarged: bool) -> Vec<Vec<Word>> {
        #[cfg(test)]
        if let Some(lines) = crate::made_up_tree::written_in(&area, enlarged) {
            return lines;
        }
        let (w, h) = (area.right - area.left, area.bottom - area.top);
        if self.engines.is_empty() || w < 8 || h < 8 {
            return Vec::new();
        }
        let Some(bgra) = capture(area) else { return Vec::new() };
        let mut lines = self.read(&bgra, w as usize, h as usize, enlarged).unwrap_or_default();
        for word in lines.iter_mut().flatten() {
            let r = &mut word.rect;
            (r.left, r.right, r.top, r.bottom) =
                (r.left + area.left, r.right + area.left, r.top + area.top, r.bottom + area.top);
        }
        lines
    }

    /// What is written on the very thing at a place. Windows misses many short words on a button
    /// with a color of its own, such as black ones on yellow.
    pub fn read_at(&self, at: POINT) -> There {
        #[cfg(test)]
        if let Some(there) = crate::made_up_tree::written_at(at) {
            return there;
        }
        if self.engines.is_empty() {
            return There::default();
        }
        let area = RECT { left: at.x - WIDE, top: at.y - HIGH, right: at.x + WIDE, bottom: at.y + HIGH };
        let Some(bgra) = capture(area) else { return There::default() };
        let mut there = self.read_middle(&bgra);
        for word in there.lines.iter_mut().flatten() {
            word.rect = moved(&word.rect, at.x, at.y);
        }
        there
    }

    /// Whether the same picture is drawn in two places, whatever color is behind it. A pen isn't a bin.
    pub fn look_alike(&self, one: POINT, other: POINT, wide: i32, high: i32) -> bool {
        // Nothing is drawn in a made-up window. There, a sign in the name tells which picture it is.
        if cfg!(test) {
            return true;
        }
        let area = |at: POINT| RECT { left: at.x - wide / 2, top: at.y - high / 2, right: at.x - wide / 2 + wide, bottom: at.y - high / 2 + high };
        let drawn = |at: POINT| capture(area(at)).map(|bgra| drawn_on_it(&bgra));
        drawn(one).zip(drawn(other)).is_some_and(|(one, other)| are_alike(&one, &other, wide as usize))
    }

    /// The same for what is in the middle of a picture. Places are counted from there.
    fn read_middle(&self, bgra: &[u8]) -> There {
        /// So much white around it, and so many of it below each other. Windows often misses a word
        /// that is alone.
        const EDGE: i32 = 16;
        const TIMES: i32 = 4;
        let Some((part, drawn)) = its_part(bgra) else { return There { drawn: true, ..Default::default() } };
        let (wide, high) = (part.right - part.left, part.bottom - part.top);
        let (w, each) = (wide + 2 * EDGE, high + EDGE);
        let h = each * TIMES + EDGE;
        let mut sheet = vec![255u8; (w * h * 4) as usize];
        for y in 0..high * TIMES {
            let from = (y % high + part.top + HIGH) * 2 * WIDE + part.left + WIDE;
            let to = (y / high * each + y % high + EDGE) * w + EDGE;
            let row = |at: i32| (at * 4) as usize..((at + wide) * 4) as usize;
            sheet[row(to)].copy_from_slice(&bgra[row(from)]);
        }
        let (sheet, w, h) = half_as_large_again(&sheet, w as usize, h as usize);
        let mut lines = self.read(&sheet, w, h, false).unwrap_or_default();
        for word in lines.iter_mut().flatten() {
            let r = &word.rect;
            let r = RECT { left: r.left * 2 / 3 - EDGE, top: r.top * 2 / 3 - EDGE, right: r.right * 2 / 3 - EDGE, bottom: r.bottom * 2 / 3 - EDGE };
            word.rect = moved(&r, part.left, part.top - (r.top + r.bottom) / 2 / each * each);
        }
        // “Karin Ek” at the edge of the picture may be “Karin Ekström”. So it may where the color ends,
        // since what someone has searched for is often marked. On a button there is room around it.
        let is_cut = |r: &RECT| {
            let high = r.bottom - r.top;
            r.left - high < -WIDE || r.right + high > WIDE || r.left - high / 4 < part.left || r.right + high / 4 > part.right
        };
        lines.retain(|line| !line.iter().any(|word| is_cut(&word.rect)));
        There { lines, drawn }
    }

    /// All of a large screen takes a second or two, and a search looks at it many times. So it's read in parts
    /// at the same time.
    fn read(&self, bgra: &[u8], w: usize, h: usize, enlarged: bool) -> windows::core::Result<Vec<Vec<Word>>> {
        /// Fewer pixels than this are read in no time.
        const LARGE: usize = 1_000_000;
        // So much of the next part is read as well, or a line between them would be cut in two. When Windows
        // turns a picture that doesn't slant, it also loses some of the corners.
        let edge = (w / 40).max(48);
        let most = OcrEngine::MaxImageDimension()? as usize;
        let scale = if enlarged && w * 3 / 2 <= most && h * 3 / 2 <= most { 1.5 } else { 1.0 };
        let n = if w * h > LARGE && h > 4 * edge * PARTS { self.engines.len() } else { 1 };
        let mut parts = Vec::new();
        for (i, engine) in self.engines.iter().take(n).enumerate() {
            let (from, to) = (h * i / n, h * (i + 1) / n);
            let (top, end) = (from.saturating_sub(edge), (to + edge).min(h));
            let part = &bgra[top * w * 4..end * w * 4];
            let (picture, pw, ph) = if scale > 1.0 { half_as_large_again(part, w, end - top) } else { (part.to_vec(), w, end - top) };
            let buffer = CryptographicBuffer::CreateFromByteArray(&picture)?;
            let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
                &buffer,
                BitmapPixelFormat::Bgra8,
                pw as i32,
                ph as i32,
                BitmapAlphaMode::Ignore,
            )?;
            parts.push((engine.RecognizeAsync(&bitmap)?, (pw as f64, ph as f64), top as i32, from as i32..to as i32));
        }
        let mut lines = Vec::new();
        for (reading, (w, h), top, its) in parts {
            let read = reading.get()?;
            // Windows takes many a list for a picture that slants a few degrees. Then it turns the picture
            // around its middle, and tells where the words are after that.
            let (sin, cos) = read.TextAngle().and_then(|angle| angle.Value()).unwrap_or(0.0).to_radians().sin_cos();
            let turned_back = |r: windows::Foundation::Rect| {
                let (wide, high) = (f64::from(r.Width), f64::from(r.Height));
                let (x, y) = (f64::from(r.X) + (wide - w) / 2.0, f64::from(r.Y) + (high - h) / 2.0);
                let (x, y) = (w / 2.0 + x * cos - y * sin, h / 2.0 + x * sin + y * cos);
                let edge = |v: f64| (v / scale).round() as i32;
                RECT { left: edge(x - wide / 2.0), top: edge(y - high / 2.0) + top, right: edge(x + wide / 2.0), bottom: edge(y + high / 2.0) + top }
            };
            for line in read.Lines()? {
                let mut words = Vec::new();
                for word in line.Words()? {
                    words.push(Word { text: word.Text()?.to_string(), rect: turned_back(word.BoundingRect()?) });
                }
                // A line belongs to the part that its middle is in. One right between two may be in both.
                let middle = words.iter().map(|word| word.rect.top + word.rect.bottom).sum::<i32>() / (2 * words.len().max(1) as i32);
                if n == 1 || (its.start..its.end).contains(&middle) {
                    lines.push(words);
                }
            }
        }
        Ok(joined(lines))
    }
}

/// Rows such as “Faktura 1451” and “Faktura 1458” look like a table to Windows, and then it often reads
/// “Faktura” and “1451” as two lines. When there is only a space between them, they are one.
fn joined(mut lines: Vec<Vec<Word>>) -> Vec<Vec<Word>> {
    lines.retain(|line| !line.is_empty());
    lines.sort_by_key(|line| line[0].rect.left);
    let begins: Vec<i32> = lines.iter().map(|line| line[0].rect.left).collect();
    // A picture before a name is often read as a letter, such as “O”.
    let says_something = |line: &[Word]| line.iter().flat_map(|word| word.text.chars()).filter(|c| c.is_alphanumeric()).count() > 1;
    let goes_on = |a: &RECT, next: &Word| {
        let b = &next.rect;
        let (one, other) = (a.bottom - a.top, b.bottom - b.top);
        let (small, large) = (one.min(other), one.max(other).max(8));
        let level = a.bottom.min(b.bottom) - a.top.max(b.top);
        // “(2)” does, too.
        let a_word = next.text.starts_with(|c: char| c.is_alphanumeric() || c == '(');
        a_word && level * 2 >= small && small * 9 >= large * 4 && (b.left - a.right) * 5 <= large * 4
    };
    // From the right, so that the next one has got the rest already.
    for i in (0..lines.len()).rev() {
        let end = lines[i][lines[i].len() - 1].rect;
        let from = begins.partition_point(|left| *left < end.right - 2).max(i + 1);
        let mut near = (from..lines.len()).take_while(|j| begins[*j] <= end.right + 2 * (end.bottom - end.top));
        if let Some(j) = near.find(|j| says_something(&lines[i]) && lines[*j].first().is_some_and(|next| goes_on(&end, next))) {
            let rest = std::mem::take(&mut lines[j]);
            lines[i].extend(rest);
        }
    }
    lines.retain(|line| !line.is_empty());
    lines
}

fn moved(r: &RECT, x: i32, y: i32) -> RECT {
    RECT { left: r.left + x, top: r.top + y, right: r.right + x, bottom: r.bottom + y }
}

/// How far the thing in the middle of a picture goes on, such as a button, by its color. Counted from
/// there. And whether anything is written or drawn right in the middle. `None` when it has no color
/// of its own, such as a photo.
fn its_part(bgra: &[u8]) -> Option<(RECT, bool)> {
    let color = |x: i32, y: i32| -> [i32; 3] {
        let at = (((y + HIGH) * 2 * WIDE + x + WIDE) * 4) as usize;
        [0, 1, 2].map(|c| i32::from(bgra[at + c]))
    };
    // Letters only cover a small part of it.
    let mut colors: std::collections::HashMap<[i32; 3], (i32, [i32; 3])> = Default::default();
    for (x, y) in (-9..10).flat_map(|y| (-30..31).map(move |x| (x, y))) {
        let color = color(x, y);
        let (n, sum) = colors.entry(color.map(|c| c / 8)).or_default();
        *n += 1;
        (0..3).for_each(|c| sum[c] += color[c]);
    }
    let (n, sum) = colors.into_values().max_by_key(|(n, _)| *n)?;
    let own = sum.map(|c| c / n);
    let unlike = |x: i32, y: i32| (0..3).map(|c| (color(x, y)[c] - own[c]).abs()).max().unwrap_or(0);
    let is_own = |x: i32, y: i32| unlike(x, y) <= 24;
    // How far it goes on that way. A letter may be in between.
    let goes = |step: i32, most: i32, has: &dyn Fn(i32) -> bool| {
        let mut last = 0;
        for at in 0..most {
            if has(at * step) {
                last = at;
            } else if at - last > 8 {
                break;
            }
        }
        last * step
    };
    let column = |x: i32| (-6..7).filter(|y| is_own(x, *y)).count() >= 5;
    let (left, right) = (goes(-1, WIDE, &column), goes(1, WIDE, &column) + 1);
    let row = |y: i32| 3 * (left..right).filter(|x| is_own(*x, y)).count() as i32 >= right - left;
    let (top, bottom) = (goes(-1, HIGH, &row), goes(1, HIGH, &row) + 1);
    let drawn = (top.max(-10)..bottom.min(11)).any(|y| (left.max(-14)..right.min(15)).any(|x| unlike(x, y) >= 60));
    (right - left >= 12 && bottom - top >= 8).then_some((RECT { left, top, right, bottom }, drawn))
}

/// A picture 1.5 times as wide and high, with soft edges.
fn half_as_large_again(bgra: &[u8], w: usize, h: usize) -> (Vec<u8>, usize, usize) {
    let (pw, ph) = (w * 3 / 2, h * 3 / 2);
    // Which pixel on each side, and how many sixths the second one counts.
    let between = |at: usize, most: usize| {
        let sixths = (at * 4 + 2).saturating_sub(3);
        let first = (sixths / 6).min(most - 1);
        (first, (first + 1).min(most - 1), (sixths % 6) as u32)
    };
    let columns: Vec<_> = (0..pw).map(|x| between(x, w)).collect();
    let mut out = vec![255u8; pw * ph * 4];
    for y in 0..ph {
        let (top, bottom, down) = between(y, h);
        for (x, &(left, right, across)) in columns.iter().enumerate() {
            let to = (y * pw + x) * 4;
            for c in 0..3 {
                let p = |row: usize, column: usize| u32::from(bgra[(row * w + column) * 4 + c]);
                let upper = p(top, left) * (6 - across) + p(top, right) * across;
                let lower = p(bottom, left) * (6 - across) + p(bottom, right) * across;
                out[to + c] = ((upper * (6 - down) + lower * down + 18) / 36) as u8;
            }
        }
    }
    (out, pw, ph)
}

/// A part of the screen, without Glide's own windows.
fn capture(area: RECT) -> Option<Vec<u8>> {
    let (w, h) = (area.right - area.left, area.bottom - area.top);
    if w <= 0 || h <= 0 {
        return None;
    }
    let byte_len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let before = SelectObject(dc, bitmap);
        let copied = BitBlt(dc, 0, 0, w, h, screen, area.left, area.top, SRCCOPY).is_ok();
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; byte_len];
        let rows = GetDIBits(dc, bitmap, 0, h as u32, Some(bgra.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        SelectObject(dc, before);
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        (copied && rows == h).then_some(bgra)
    }
}

/// Which pixels have another color than the one that is behind everything.
fn drawn_on_it(bgra: &[u8]) -> Vec<bool> {
    let pixels = bgra.as_chunks::<4>().0;
    let mut colors: HashMap<[u8; 3], usize> = HashMap::new();
    for pixel in pixels {
        *colors.entry([pixel[0] / 16, pixel[1] / 16, pixel[2] / 16]).or_default() += 1;
    }
    let behind = colors.into_iter().max_by_key(|(_, n)| *n).map(|(color, _)| color.map(|c| i32::from(c) * 16 + 8)).unwrap_or_default();
    pixels.iter().map(|pixel| (0..3).map(|i| (i32::from(pixel[i]) - behind[i]).abs()).sum::<i32>() > 96).collect()
}

/// Whether two of these show the same picture. One may lie a pixel off, since a row often begins in the middle of one. Of 3000
/// pairs of the same icon on rows with different colors, 0.4% were missed. Of 3600 pairs of different ones, 0.7% were taken for
/// the same, and most of those were two crosses.
fn are_alike(one: &[bool], other: &[bool], wide: usize) -> bool {
    /// So much of each has to be drawn in the other one, too.
    const ENOUGH: f64 = 0.65;
    /// Fewer pixels than this are no picture.
    const LEAST: usize = 8;
    let count = |of: &[bool]| of.iter().filter(|drawn| **drawn).count();
    let most = count(one).max(count(other));
    if one.len() != other.len() || count(one).min(count(other)) < LEAST {
        return false;
    }
    let both = |dx: i32, dy: i32| {
        let drawn_there = |at: usize| {
            let (x, y) = ((at % wide) as i32 + dx, (at / wide) as i32 + dy);
            (0..wide as i32).contains(&x) && y >= 0 && other.get(y as usize * wide + x as usize).is_some_and(|drawn| *drawn)
        };
        (0..one.len()).filter(|at| one[*at] && drawn_there(*at)).count()
    };
    (-1..=1).any(|dy| (-1..=1).any(|dx| both(dx, dy) as f64 >= ENOUGH * most as f64))
}

/// Letters that are easy to mistake for each other look the same after this.
fn folded(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .map(|c| match c {
            'å' | 'ä' | 'á' | 'à' | 'â' => 'a',
            'ö' | 'ó' | 'ò' | 'ô' | '0' => 'o',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'ü' | 'ú' => 'u',
            'l' | '1' | 'í' => 'i',
            '5' => 's',
            '8' => 'b',
            c => c,
        })
        .collect()
}

/// From here on up the words are in the middle of a longer text.
pub const INSIDE: f64 = 0.25;

/// Everywhere in the text where the words are, and how unlike they are there.
/// Words in the middle of a longer text come after a button that has only those.
pub fn places(words: &str, lines: &[Vec<Word>]) -> Vec<(RECT, f64)> {
    // “Kopiera länk” is a name of its own, and so is “faktura (2)”. Only when they
    // are nowhere, “länk” may be what kind of thing it is.
    let (all, asked) = (whole(words), plain(words));
    let mut tried: Vec<&str> = Vec::new();
    for text in [all.as_str(), &asked, without_kind(&asked)] {
        if tried.contains(&text) {
            continue;
        }
        tried.push(text);
        let found = places_of(text, all != asked, lines);
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

/// How much of an area has nothing to read, in one piece. “Läser in…” on every row says nothing.
pub fn emptiest(area: &RECT, lines: &[Vec<Word>]) -> f64 {
    let says = |line: &Vec<Word>| line.iter().map(|w| plain(&w.text)).collect::<Vec<_>>().join(" ");
    let all: Vec<String> = lines.iter().map(says).collect();
    let mut rows: Vec<(i32, i32)> = Vec::new();
    for (line, text) in lines.iter().zip(&all) {
        let (top, bottom) = (line.iter().map(|w| w.rect.top).min(), line.iter().map(|w| w.rect.bottom).max());
        if all.iter().filter(|other| *other == text).count() < 3 {
            rows.extend(top.zip(bottom));
        }
    }
    rows.sort();
    let (mut to, mut most) = (area.top, 0);
    for (top, bottom) in rows.into_iter().chain([(area.bottom, area.bottom)]) {
        most = most.max(top - to);
        to = to.max(bottom);
    }
    f64::from(most) / f64::from((area.bottom - area.top).max(1))
}

/// The same for all of `text`. `numbered` when a number in brackets was asked for.
fn places_of(text: &str, numbered: bool, lines: &[Vec<Word>]) -> Vec<(RECT, f64)> {
    let wanted = folded(text);
    let count = text.split_whitespace().count();
    let len = wanted.chars().count();
    let mut found = Vec::new();
    if len == 0 {
        return found;
    }
    let digits = |text: &str| -> String { text.chars().filter(char::is_ascii_digit).collect() };
    for line in lines {
        let texts: Vec<String> = line.iter().map(|w| folded(&w.text.to_lowercase())).collect();
        let numbers: Vec<String> = line.iter().map(|w| digits(&w.text)).collect();
        // A letter may be read wrong, but 2024 is never 2025.
        // By itself, a letter has to be the right one: “A” and “Å” are two buttons.
        let is_that_letter = |first: usize| line[first].text.to_lowercase().chars().any(|c| text.contains(c));
        let a_letter = len == 1 && text.chars().any(char::is_alphabetic);
        let unlike = |first: usize, n: usize| {
            let wrong = distance(&texts[first..first + n].concat(), &wanted, slips(len)).filter(|_| !a_letter || is_that_letter(first))?;
            (wrong == 0 || numbers[first..first + n].concat() == digits(text)).then_some(wrong)
        };
        // Two words are sometimes read as one, and the other way round.
        let mut parts: Vec<(usize, usize, usize)> = (0..line.len())
            .flat_map(|first| (count.saturating_sub(1).max(1)..=count + 1).map(move |n| (first, n)))
            .filter(|(first, n)| first + n <= line.len())
            .filter_map(|(first, n)| Some((unlike(first, n)?, first, n)))
            .collect();
        parts.sort();
        // Two buttons beside each other are read as one line. Between words that
        // belong together there is less room than a letter is high.
        let high = line.iter().map(|w| w.rect.bottom - w.rect.top).max().unwrap_or(0);
        let gap = |a: &Word, b: &Word| b.rect.left - a.rect.right;
        let apart = |a: &Word, b: &Word| gap(a, b) * 5 > high.max(8) * 3;
        let mut used = vec![false; line.len()];
        for (wrong, first, n) in parts {
            // The same place with a word more or less.
            if used[first..first + n].iter().any(|u| *u) {
                continue;
            }
            let part = &line[first..first + n];
            if part.windows(2).any(|two| gap(&two[0], &two[1]) > 2 * high.max(8)) {
                continue;
            }
            used[first..first + n].fill(true);
            let rect = part.iter().skip(1).fold(part[0].rect, |all, w| RECT {
                left: all.left.min(w.rect.left),
                top: all.top.min(w.rect.top),
                right: all.right.max(w.rect.right),
                bottom: all.bottom.max(w.rect.bottom),
            });
            // “Inkorg (3)” is all of it, for someone who only said “Inkorg”. But “Rapport (2)” isn't
            // “Rapport” when there is one with just that name.
            let next = line.get(first + n);
            let counted = !numbered && next.is_some_and(|next| is_a_count(&next.text));
            let more = (first > 0 && !apart(&line[first - 1], &line[first]))
                || next.is_some_and(|next| !counted && !apart(&line[first + n - 1], next));
            found.push((rect, 0.05 * wrong as f64 + if more { INSIDE } else if counted { 0.12 } else { 0.0 }));
        }
    }
    found
}

/// A number in brackets.
fn is_a_count(text: &str) -> bool {
    text.strip_prefix('(').and_then(|t| t.strip_suffix(')')).is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(words: &[(&str, i32)]) -> Vec<Word> {
        words
            .iter()
            .map(|(text, left)| Word {
                text: text.to_string(),
                rect: RECT { left: *left, top: 10, right: left + 8 * text.chars().count() as i32, bottom: 24 },
            })
            .collect()
    }

    #[test]
    fn words_are_found_where_they_stand() {
        let page = [
            line(&[("Avbryt", 20), ("Spara", 200), ("ändringar", 246)]),
            line(&[("Tryck", 20), ("på", 66), ("Spara", 90), ("ändringar", 136), ("när", 214), ("du", 242)]),
        ];
        let found = places("Spara ändringar", &page);
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].0.left, found[0].0.right), (200, 318));
        assert!(found[0].1 < found[1].1, "the button comes before the text about it");
        assert_eq!(places("knappen Avbryt", &page).len(), 1);
        assert!(places("Skicka", &page).is_empty());
        assert!(places("…", &page).is_empty());
        // Two buttons that are read as one line.
        let row = [line(&[("Spara", 20), ("ändringar", 200)])];
        assert!(places("Spara ändringar", &row).is_empty());
        assert_eq!(places("Spara", &row)[0].1, 0.0);
    }

    /// A bin on a white row, and on one that is marked. A pen is as large, and drawn with the same lines.
    #[test]
    fn a_pen_isnt_a_bin() {
        const BIN: [&str; 12] = [
            "............", "....####....", ".##########.", "..#......#..", "..#.#..#.#..", "..#.#..#.#..", "..#.#..#.#..", "..#.#..#.#..", "..#......#..", "..########..", "............", "............",
        ];
        const PEN: [&str; 12] = [
            "............", "........##..", ".......#..#.", "......#..#..", ".....#..#...", "....#..#....", "...#..#.....", "..#..#......", ".#..#.......", ".###........", "............", "............",
        ];
        let draw = |picture: [&str; 12], down: usize, ink: [u8; 3], behind: [u8; 3]| -> Vec<bool> {
            let blank = std::iter::repeat_n("............", down);
            let lines = blank.chain(picture).take(12);
            let color = |c: char| if c == '#' { ink } else { behind };
            drawn_on_it(&lines.flat_map(|line| line.chars()).flat_map(|c| { let [b, g, r] = color(c); [b, g, r, 255] }).collect::<Vec<u8>>())
        };
        let (black, white, blue) = ([30, 30, 30], [255, 255, 255], [208, 87, 11]);
        let bin = draw(BIN, 0, black, white);
        assert!(are_alike(&bin, &draw(BIN, 0, black, [245, 245, 245]), 12) && are_alike(&bin, &draw(BIN, 0, white, blue), 12));
        assert!(are_alike(&bin, &draw(BIN, 1, black, white), 12), "a pixel further down");
        assert!(!are_alike(&bin, &draw(PEN, 0, black, white), 12) && !are_alike(&bin, &draw([BIN[0]; 12], 0, black, white), 12));
        assert!(!are_alike(&draw([BIN[0]; 12], 0, black, white), &draw([BIN[0]; 12], 0, black, white), 12), "nothing is drawn there");
    }

    /// “Å” and “A” are easy to mistake for each other in a word. By itself, each is another button.
    #[test]
    fn a_single_letter_has_to_be_that_very_letter() {
        let letters: Vec<Vec<Word>> = "A I L O Q Å Ä Ö".split(' ').enumerate().map(|(i, letter)| line(&[(letter, 30 * i as i32)])).collect();
        for (i, letter) in "A I L O Q Å Ä Ö".split(' ').enumerate() {
            let found: Vec<i32> = places(letter, &letters).iter().map(|(r, _)| r.left / 30).collect();
            assert_eq!(found, [i as i32], "{letter}");
        }
        assert_eq!(places("å", &letters).len(), 1, "a small letter is the same one");
        // But a word with it still is, and so is a number that is read as a letter.
        assert_eq!(places("Åre", &[line(&[("Are", 20)])]).len(), 1);
        assert_eq!(places("1", &[line(&[("l", 20)])]).len(), 1);
    }

    /// Rows that are still to get their words, or that only say that they will.
    #[test]
    fn what_has_nothing_to_read_is_known() {
        let row = |words: &str, top: i32| vec![Word { text: words.into(), rect: RECT { left: 20, top, right: 120, bottom: top + 20 } }];
        let area = RECT { left: 0, top: 100, right: 300, bottom: 300 };
        let empty = |rows: &[&str]| emptiest(&area, &rows.iter().enumerate().map(|(i, words)| row(words, 110 + 40 * i as i32)).collect::<Vec<_>>());
        for (rows, part) in [
            (&["Arboga", "Borås", "Falun", "Gävle", "Kalmar"][..], 0.1),
            // The last three are empty, and then all of them.
            (&["Arboga", "Borås"], 0.65),
            (&[], 1.0),
            (&["Arboga", "Läser in…", "Läser in…", "Läser in…", "Läser in…"], 0.85),
            // The same button may be on two rows.
            (&["Arboga", "Redigera", "Falun", "Redigera", "Kalmar"], 0.1),
        ] {
            assert!((empty(rows) - part).abs() < 0.001, "{rows:?}: {}", empty(rows));
        }
    }

    #[test]
    fn the_right_one_of_several_rows_is_read() {
        let row = |words: &[(&str, i32)], top: i32| {
            let mut row = line(words);
            for word in &mut row {
                (word.rect.top, word.rect.bottom) = (top, top + 14);
            }
            row
        };
        let at = |words: &str, page: &[Vec<Word>]| -> Vec<i32> {
            let mut tops: Vec<i32> = places(words, page).iter().map(|(r, _)| r.top).collect();
            tops.sort();
            tops
        };
        let menu = [row(&[("Kopiera", 20)], 10), row(&[("Kopiera", 20), ("länk", 82)], 40), row(&[("Klistra", 20), ("in", 80)], 70)];
        assert_eq!(at("Kopiera länk", &menu), [40]);
        assert_eq!(at("knappen Kopiera", &menu), [10, 40]);
        let files = [row(&[("faktura", 20)], 10), row(&[("faktura", 20), ("(1)", 80)], 40), row(&[("faktura", 20), ("(2)", 80)], 70)];
        assert_eq!(at("faktura (2)", &files), [70]);
        // Another number is only the same words in a longer text.
        assert!(places("faktura (3)", &files[1..]).iter().all(|(_, unlike)| *unlike >= INSIDE));
        let years = [row(&[("Årsredovisning", 20), ("2024", 136)], 10), row(&[("Årsredovisning", 20), ("2025", 136)], 40)];
        assert_eq!(at("Årsredovisning 2025", &years), [40]);
        assert!(at("Årsredovisning 2023", &years).is_empty());
        // How many there are says nothing about which one it is.
        // Only when there is no other: “Rapport (2)” isn't “Rapport”.
        let both = places("Inkorg", &[row(&[("Inkorg", 20), ("(3)", 74)], 10), row(&[("Inkorg", 20)], 40)]);
        assert!(both[0].1 < INSIDE && both[0].1 > both[1].1 + 0.1, "{both:?}");
    }

    #[test]
    fn a_picture_keeps_its_places_when_it_is_enlarged() {
        // Four white pixels in the middle of sixteen.
        let mut bgra = vec![0u8; 16 * 4];
        for at in [5, 6, 9, 10] {
            bgra[at * 4..at * 4 + 4].fill(255);
        }
        let (big, w, h) = half_as_large_again(&bgra, 4, 4);
        assert_eq!((w, h), (6, 6));
        let at = |x: usize, y: usize| big[(y * w + x) * 4];
        assert_eq!((at(0, 0), at(5, 0), at(0, 5), at(5, 5)), (0, 0, 0, 0));
        assert_eq!((at(2, 2), at(3, 3)), (255, 255), "{big:?}");
        assert_eq!(at(1, 2), at(4, 3), "the same on both sides");
    }

    #[test]
    fn letters_read_wrong_are_forgiven_but_not_other_words() {
        let page = [line(&[("Instaiiningar", 20), ("Overför", 300), ("Loggain", 500), ("Nej", 700), ("80", 800), ("ka", 822)])];
        for words in ["Inställningar", "Överför", "Logga in", "Nej", "Boka"] {
            assert_eq!(places(words, &page).len(), 1, "{words}");
        }
        for words in ["Ja", "Hej", "Överge", "Logga ut", "Installera"] {
            assert!(places(words, &page).is_empty(), "{words}");
        }
    }

    /// Reads with Windows itself, if it can read text here.
    fn windows_own() -> Option<Reader> {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let reader = Reader::new();
        if reader.engines.is_empty() {
            eprintln!("Windows can't read text here, so there is nothing to test.");
        }
        Some(reader).filter(|reader| !reader.engines.is_empty())
    }

    /// The page, the words on it, the buttons and the words on those: red, green and blue.
    type Colors = [[u32; 3]; 4];

    /// Texts at their places in a picture, with letters that are so many pixels high.
    fn drawn(texts: &[(&str, i32, i32)], w: i32, h: i32, high: i32) -> Vec<u8> {
        drawn_in([[255; 3], [32; 3], [255; 3], [32; 3]], texts, &[], w, h, high)
    }

    /// The same in other colors, and buttons with words in the middle of them.
    fn drawn_in(colors: Colors, texts: &[(&str, i32, i32)], buttons: &[(&str, RECT)], w: i32, h: i32, high: i32) -> Vec<u8> {
        use windows::core::w;
        use windows::Win32::Foundation::COLORREF;
        use windows::Win32::Graphics::Gdi::{
            CreateFontW, CreatePen, CreateSolidBrush, DrawTextW, FillRect, RoundRect, SetBkMode, SetTextColor, TextOutW, CLEARTYPE_QUALITY,
            DEFAULT_CHARSET, DT_CENTER, DT_SINGLELINE, DT_VCENTER, PS_SOLID, TRANSPARENT,
        };
        let [page, ink, button, letters] = colors.map(|[r, g, b]| COLORREF(r | g << 8 | b << 16));
        unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(screen);
            let bitmap = CreateCompatibleBitmap(screen, w, h);
            let before = SelectObject(dc, bitmap);
            let (page, edge, button) = (CreateSolidBrush(page), CreatePen(PS_SOLID, 1, button), CreateSolidBrush(button));
            FillRect(dc, &RECT { left: 0, top: 0, right: w, bottom: h }, page);
            let quality = CLEARTYPE_QUALITY.0 as u32;
            let font = CreateFontW(-high, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET.0 as u32, 0, 0, quality, 0, w!("Segoe UI"));
            let other = SelectObject(dc, font);
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, ink);
            for (text, x, y) in texts {
                let _ = TextOutW(dc, *x, *y, &text.encode_utf16().collect::<Vec<u16>>());
            }
            SetTextColor(dc, letters);
            let (no_edge, no_button) = (SelectObject(dc, edge), SelectObject(dc, button));
            for (text, r) in buttons {
                let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, 8, 8);
                DrawTextW(dc, &mut text.encode_utf16().collect::<Vec<u16>>(), &mut r.clone(), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER { biSize: 40, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() },
                ..Default::default()
            };
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            GetDIBits(dc, bitmap, 0, h as u32, Some(bgra.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
            for its_own in [before, other, no_edge, no_button] {
                SelectObject(dc, its_own);
            }
            let _ = (DeleteObject(bitmap), DeleteObject(font), DeleteObject(page), DeleteObject(edge), DeleteObject(button), DeleteDC(dc));
            ReleaseDC(None, screen);
            bgra
        }
    }

    /// How wide some words are, with letters that are so high.
    fn wide(words: &str, high: i32) -> i32 {
        let picture = drawn(&[(words, 0, 0)], 600, 2 * high, high);
        (0..600).rev().find(|x| (0..2 * high).any(|y| picture[((y * 600 + x) * 4) as usize] < 200)).unwrap() + 1
    }

    /// The part of a picture around a place that is looked at closely.
    fn close_to(bgra: &[u8], w: i32, h: i32, x: i32, y: i32) -> Vec<u8> {
        let pixel = |x: i32, y: i32| if (0..w).contains(&x) && (0..h).contains(&y) { &bgra[((y * w + x) * 4) as usize..][..4] } else { &[0; 4] };
        (y - HIGH..y + HIGH).flat_map(|y| (x - WIDE..x + WIDE).flat_map(move |x| pixel(x, y).to_vec())).collect()
    }

    /// Windows misses half of the short words on a yellow button, and on a blue one on a dark page.
    #[test]
    fn a_word_on_a_button_is_read_in_any_color() {
        let Some(reader) = windows_own() else { return };
        let names = ["Anna Lind", "Bo Strand", "Cecilia Falk", "Karin Ek", "Lars Nyman", "Omar Haddad"];
        let (light, dark) = ([[255; 3], [32; 3]], [[24; 3], [235; 3]]);
        let schemes: [Colors; 6] = [
            [light[0], light[1], [255, 193, 7], [20; 3]], [light[0], light[1], [40, 167, 69], [255; 3]], [light[0], light[1], [225; 3], [20; 3]],
            [dark[0], dark[1], [0, 95, 184], [255; 3]], [dark[0], dark[1], [60; 3], [235; 3]], [dark[0], dark[1], [255, 193, 7], [20; 3]],
        ];
        let (mut all, mut missed, mut wrong) = (0, Vec::new(), Vec::new());
        for (n, colors) in schemes.into_iter().enumerate() {
            for high in [12, 13, 15, 18, 24] {
                for word in ["Köp", "Boka", "Nej", "OK", "Redigera"] {
                    let row = high * 2 + 6;
                    let texts: Vec<_> = names.iter().enumerate().map(|(i, name)| (*name, 30, 20 + i as i32 * row)).collect();
                    let button = |i: i32| RECT { left: 300, top: 16 + i * row, right: 300 + 6 * high, bottom: 16 + i * row + 2 * high };
                    let buttons: Vec<_> = (0..6).map(|i| (word, button(i))).collect();
                    let (w, h) = (520, 40 + 6 * row);
                    let picture = drawn_in(colors, &texts, &buttons, w, h, high);
                    // An AI seldom points right in the middle.
                    for (i, (dx, dy)) in [(1, (0, 0)), (4, (8, -3))] {
                        let r = button(i);
                        let (x, y) = ((r.left + r.right) / 2 + dx, (r.top + r.bottom) / 2 + dy);
                        let there = reader.read_middle(&close_to(&picture, w, h, x, y));
                        let found = places(word, &there.lines);
                        all += 1;
                        assert!(there.drawn, "{word} {high} px in {n}");
                        // Counted from the middle.
                        if found.iter().any(|(f, _)| x + f.left < r.left || x + f.right > r.right || y + f.top < r.top || y + f.bottom > r.bottom) {
                            wrong.push(format!("{word} {high} px in {n}: {found:?}"));
                        }
                        if found.is_empty() {
                            missed.push(format!("{word} {high} px in {n}"));
                        }
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        assert!(missed.len() * 30 <= all, "{} of {all}: {missed:#?}", missed.len());
    }

    /// The letters that someone has searched for often have a color of their own, and so has text that
    /// is marked. A picture may also end in the middle of a name.
    #[test]
    fn a_part_of_a_name_isnt_read_as_all_of_it() {
        let Some(reader) = windows_own() else { return };
        let colors = [[255; 3], [32; 3], [255, 230, 90], [32; 3]];
        for high in [13, 15, 18, 24] {
            // “Karin Ek” on yellow and the rest right after it, or all of it on a button.
            let marked = RECT { left: 200, top: 100, right: 200 + wide("Karin Ek", high), bottom: 100 + high * 3 / 2 };
            let picture = drawn_in(colors, &[("ström", marked.right, 100)], &[("Karin Ek", marked)], 600, 200, high);
            let button = RECT { left: 190, right: marked.right + 10, ..marked };
            let on_a_button = drawn_in(colors, &[], &[("Karin Ek", button)], 600, 200, high);
            let reads = |words: &str, picture: &[u8], x: i32| !places(words, &reader.read_middle(&close_to(picture, 600, 200, x, 100 + high * 3 / 4)).lines).is_empty();
            assert!(!reads("Karin Ek", &picture, 200 + high * 2), "{high} px");
            assert!(reads("Karin Ek", &on_a_button, 200 + high * 2), "{high} px");
            // From so far away, only the first word of it can be seen.
            let all = drawn(&[("Rapport 2026", 200, 100)], 600, 200, high);
            let end = 200 + wide("Rapport", high);
            for x in (end..end + high * 2 / 3).step_by(3) {
                assert!(!reads("Rapport", &all, x - WIDE), "{high} px, seen to {x}");
            }
        }
    }

    #[test]
    fn nothing_is_drawn_on_an_empty_place() {
        let Some(reader) = windows_own() else { return };
        let picture = drawn(&[("Spara", 100, 100)], 600, 200, 15);
        let there = |x: i32, y: i32| reader.read_middle(&close_to(&picture, 600, 200, x, y));
        assert!(!there(300, 110).drawn && !there(120, 60).drawn);
        let reads = |there: &There| !places("Spara", &there.lines).is_empty();
        assert!(there(115, 110).drawn && reads(&there(115, 110)));
        assert!(!there(190, 110).drawn && reads(&there(190, 110)), "the word is beside the place");
    }

    /// Windows takes many a list for a picture that slants a few degrees, and tells where the words
    /// would be if it had been turned. In a real program, that was the row below the right one.
    #[test]
    fn a_list_that_seems_to_slant_is_read_where_it_is() {
        const NAMES: &str = "Alingsås Arboga Arvika Avesta Boden Bollnäs Borås Borgholm Borlänge Båstad Eksjö Emmaboda Enköping Eskilstuna Eslöv Fagersta \
            Falkenberg Falköping Falun Filipstad Flen Gislaved Gävle Göteborg Hagfors Halmstad Haparanda Hedemora Helsingborg Hudiksvall Härnösand Hässleholm";
        let Some(reader) = windows_own() else { return };
        let names: Vec<&str> = NAMES.split(' ').collect();
        let (mut wrong, mut read) = (Vec::new(), 0);
        for (w, h, high, row, columns) in [(1300, 900, 15, 30, 1), (1300, 900, 15, 30, 2), (900, 500, 14, 22, 2), (300, 500, 15, 28, 1), (1920, 1000, 16, 36, 1)] {
            for first in [0, 4, 8] {
                let at = |i: usize| (names[(first + i) % names.len()], 40 + (i as i32 % columns) * w / columns, 40 + i as i32 / columns * row);
                let texts: Vec<_> = (0..(names.len()).min(((h / row - 2) * columns) as usize)).map(at).collect();
                let picture = drawn(&texts, w, h, high);
                for enlarged in [false, true] {
                    let lines = reader.read(&picture, w as usize, h as usize, enlarged).unwrap();
                    for (text, x, y) in &texts {
                        let Some((r, _)) = places(text, &lines).into_iter().next() else { continue };
                        read += 1;
                        if (r.left - x).abs() > 5 || r.top < *y || r.bottom > y + 2 * high {
                            wrong.push(format!("{text} at {x},{y} in {w}x{h}: {r:?}"));
                        }
                    }
                }
            }
        }
        assert!(read > 500, "only {read} words were read");
        assert!(wrong.is_empty(), "{} of {read} words, such as {:#?}", wrong.len(), &wrong[..wrong.len().min(5)]);
    }

    /// A list of “Faktura 1451” and the like looks like a table to Windows.
    #[test]
    fn a_name_that_is_read_as_two_columns_is_one() {
        let word = |text: &str, left: i32, row: i32| {
            let rect = RECT { left, top: 100 + 30 * row, right: left + 7 * text.len() as i32, bottom: 112 + 30 * row };
            Word { text: text.into(), rect }
        };
        // The columns come one after the other. The number is 5 px from the name, and the button much more.
        let mut lines: Vec<Vec<Word>> = (0..4).map(|row| vec![word("Faktura", 40, row)]).collect();
        lines.extend((0..4).map(|row| vec![word(&(1451 + row).to_string(), 94, row), word("kr", 127, row)]));
        lines.extend((0..4).map(|row| vec![word("Visa", 155, row)]));
        // And a picture before one of them.
        lines.push(vec![Word { text: "O".into(), rect: RECT { left: 10, top: 122, right: 34, bottom: 146 } }]);
        let lines = joined(lines);
        let found = |words: &str| places(words, &lines).iter().map(|(r, unlike)| ((r.top - 100) / 30, *unlike < INSIDE)).collect::<Vec<_>>();
        assert_eq!(found("Faktura 1453 kr"), [(2, true)]);
        assert_eq!(found("Faktura 1453"), [(2, false)], "a part of it");
        assert_eq!(found("Faktura 1452 kr"), [(1, true)], "after a picture");
        assert_eq!(found("Visa").iter().filter(|(_, whole)| *whole).count(), 4, "a button of its own");
        assert_eq!(found("kr Visa"), []);
    }

    /// Rows from the top to the bottom of a screen, so that some of them lie right between two parts.
    #[test]
    fn no_line_is_lost_between_the_parts_of_a_large_picture() {
        let Some(reader) = windows_own() else { return };
        let (w, h, row) = (1920, 1100, 27);
        let (mut all, mut wrong) = (0, Vec::new());
        for first in (0..row).step_by(3) {
            let names: Vec<String> = (0..h / row - 2).map(|i| format!("Faktura {}", 1234 + 7 * i)).collect();
            let y = |i: usize| 20 + first + row * i as i32;
            let texts: Vec<_> = names.iter().enumerate().map(|(i, name)| (name.as_str(), 40, y(i))).collect();
            let paid = (0..names.len()).map(|i| (["Betald", "Förfallen"][i % 2], 900, y(i)));
            let picture = drawn(&texts.iter().copied().chain(paid).collect::<Vec<_>>(), w, h, 15);
            for enlarged in [false, true] {
                let lines = reader.read(&picture, w as usize, h as usize, enlarged).unwrap();
                for (text, x, y) in &texts {
                    all += 1;
                    let found = places(text, &lines);
                    if found.is_empty() || found.iter().any(|(r, _)| (r.left - x).abs() > 4 || r.top < *y || r.bottom > y + row) {
                        wrong.push(format!("{text} at {x},{y}, enlarged {enlarged}: {found:?}"));
                    }
                }
            }
        }
        assert!(wrong.len() * 50 <= all, "{} of {all}: {wrong:#?}", wrong.len());
    }

    /// Made-up buttons, drawn in memory and read by Windows itself.
    #[test]
    fn windows_reads_small_letters() {
        let Some(reader) = windows_own() else { return };
        let texts = [("Skicka", 20, 20), ("Settings", 300, 20), ("Avbryt", 20, 120), ("Logga in", 300, 120)];
        let (w, h) = (480, 180);
        let bgra = drawn(&texts, w, h, 12);
        let lines = reader.read(&bgra, w as usize, h as usize, true).unwrap();
        for (text, x, y) in texts {
            let found = places(text, &lines);
            assert_eq!(found.len(), 1, "{text} in {lines:?}");
            let r = found[0].0;
            assert!((r.left - x).abs() <= 4 && r.top >= y && r.bottom <= y + 20, "{text}: {r:?}");
        }
    }
}
