//! Tells when what someone waits for has come up on a screen, without knowing what it is.

use crate::look::{Glance, Spot};
use std::time::{Duration, Instant};

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// What has become of one cell of the screen.
#[derive(Clone, Copy)]
struct Past {
    /// How it looked when it last changed, and when that was.
    shade: u8,
    at: Option<Instant>,
    /// How it looked before that, and whether it had looked just so the time before, as where a cursor blinks.
    was: u8,
    blinks: bool,
    /// The darkest and the palest that it has been, and since when it isn't as it was in the beginning.
    looks: [u8; 2],
    first: Option<Instant>,
    /// When it last got a look that it hadn't had, and when it went back to one that it had had. The first is
    /// something that comes up, and the second something that moves in its own place.
    new: Option<Instant>,
    again: Option<Instant>,
    /// How many times it has changed, in how many looks at the screen.
    times: u32,
    from: u32,
    /// It was still for about a second before that, as a clock is.
    ticks: bool,
}

impl Past {
    fn new(shade: u8, from: u32) -> Self {
        Self { shade, at: None, was: shade, blinks: false, looks: [shade; 2], first: None, new: None, again: None, times: 0, from, ticks: false }
    }

    fn moved(&self, now: Instant, lately: Duration) -> bool {
        self.at.is_some_and(|at| now - at < lately)
    }

    /// Whether it goes on moving in its own place. What fades in or slides in is over sooner.
    fn is_restless(&self, now: Instant) -> bool {
        let began = self.first.zip(self.at).is_some_and(|(first, at)| at - first >= ms(600));
        began && self.again.is_some_and(|again| now - again < ms(2500))
    }
}

/// Something has just been done. A button lights up at once, and what it leads to comes later.
struct Echo {
    since: Instant,
    clicked: Option<Spot>,
    /// Since when what was clicked has looked the same, and how it looks when it has lit up. If it changes once more
    /// after that, it may say “Sparat”.
    same_since: Instant,
    lit: Option<Vec<u8>>,
}

impl Echo {
    /// For so long, something small says nothing.
    const LASTS: Duration = ms(900);
    /// What has looked the same for so long has lit up, and doesn't grow paler or darker any more.
    const HAS_LIT_UP: Duration = ms(200);
}

pub struct Arrival {
    before: Glance,
    last: Glance,
    past: Vec<Past>,
    looks: u32,
    echo: Option<Echo>,
}

/// Some cells that hang together.
struct Group {
    cells: Vec<usize>,
    /// The first and the last column, and the first and the last row.
    columns: (usize, usize),
    rows: (usize, usize),
}

impl Arrival {
    /// So long, all of it has to lie still.
    const STILL: Duration = ms(500);
    /// Something small may be a clock with seconds, a number that counts or a bar that fills up a little at a time. So
    /// may something without words be a page that only shows that it loads.
    const SURELY_STILL: Duration = ms(1200);
    /// Windows may draw one number just as dark as the one before it.
    const NO_CLOCK: Duration = ms(3000);
    const A_WORD: usize = 32;

    /// `before` is how it looked before anything was done.
    pub fn new(before: Glance) -> Self {
        let past = before.cells.iter().map(|shade| Past::new(*shade, 0)).collect();
        Self { last: before.clone(), before, past, looks: 0, echo: None }
    }

    /// Something was done just now, at `since`.
    pub fn after(self, clicked: Option<Spot>, since: Instant) -> Self {
        Self { echo: Some(Echo { since, clicked, same_since: since, lit: None }), ..self }
    }

    /// Whether the picture is of another screen than before, where everything is new.
    fn is_elsewhere(&self) -> bool {
        (self.before.columns, self.before.cells.len()) != (self.last.columns, self.last.cells.len())
    }

    pub fn look(&mut self, at: Glance, now: Instant) {
        if (at.columns, at.cells.len()) != (self.last.columns, self.last.cells.len()) {
            // Resolution or orientation changed: cell indices no longer align with `self.past`.
            self.last = at;
            return;
        }
        self.looks += 1;
        let looks = self.looks;
        for (past, shade) in self.past.iter_mut().zip(&at.cells).filter(|(past, shade)| shade.abs_diff(past.shade) >= Glance::DIFFERS) {
            let [darkest, palest] = past.looks;
            let far = darkest.saturating_sub(*shade).max(shade.saturating_sub(palest));
            if far < Glance::DIFFERS {
                past.again = Some(now);
            } else {
                // What went on moving here is over, and something else has come.
                if far > 25 && past.is_restless(now) {
                    *past = Past::new(*shade, looks);
                }
                past.looks = [past.looks[0].min(*shade), past.looks[1].max(*shade)];
                past.new = Some(now);
                past.first.get_or_insert(now);
            }
            past.ticks = past.at.is_some_and(|at| (ms(800)..ms(1400)).contains(&(now - at)));
            past.blinks = past.times > 0 && shade.abs_diff(past.was) < Glance::DIFFERS;
            (past.was, past.shade, past.at) = (past.shade, *shade, Some(now));
            past.times += 1;
        }
        let columns = at.columns;
        if let Some(echo) = self.echo.as_mut().filter(|echo| echo.lit.is_none()) {
            let is_clicked = |cell: (usize, usize)| echo.clicked.is_some_and(|it| it.has(cell));
            if self.last.changes(&at).any(is_clicked) {
                echo.same_since = now;
            }
            // From then on, what was clicked is like anything else.
            if now - echo.same_since >= Echo::HAS_LIT_UP || now - echo.since >= Echo::LASTS {
                for (i, past) in self.past.iter_mut().enumerate().filter(|(i, _)| is_clicked((i % columns, i / columns))) {
                    *past = Past::new(at.cells[i], looks);
                }
                echo.lit = Some(at.cells.clone());
            }
        }
        self.last = at;
    }

    fn was_clicked(&self, i: usize) -> bool {
        let cell = (i % self.last.columns, i / self.last.columns);
        self.echo.as_ref().and_then(|echo| echo.clicked).is_some_and(|it| it.has(cell))
    }

    /// Whether a cell is where something was clicked, and looks as it did when that had lit up.
    fn is_echo(&self, i: usize) -> bool {
        let lit = self.echo.as_ref().and_then(|echo| echo.lit.as_ref()?.get(i));
        self.was_clicked(i) && lit.is_none_or(|lit| lit.abs_diff(self.last.cells[i]) < Glance::DIFFERS)
    }

    /// The cells that look different than before anything was done.
    fn news(&self) -> Vec<bool> {
        let mut news = vec![false; self.last.cells.len()];
        for (c, r) in self.before.changes(&self.last) {
            news[r * self.last.columns + c] = true;
        }
        (0..news.len()).filter(|i| self.is_echo(*i)).for_each(|i| news[i] = false);
        news
    }

    /// Whether anything is new, also what hasn't been still for so long that anyone can be sure of it.
    pub fn has_news(&self) -> bool {
        self.is_elsewhere() || self.news().into_iter().filter(|new| *new).count() > 2
    }

    /// Whether what was clicked looks different than before that.
    pub fn looks_clicked(&self) -> bool {
        !self.is_elsewhere() && self.before.changes(&self.last).filter(|(c, r)| self.was_clicked(r * self.last.columns + c)).count() > 2
    }

    /// Whether anything still moves.
    pub fn still_moves(&self, now: Instant) -> bool {
        self.past.iter().any(|past| past.moved(now, Self::STILL))
    }

    /// Put what hangs together in groups, where there may be a cell or two between them.
    fn groups(&self, mut left: Vec<bool>) -> Vec<Group> {
        let (columns, rows) = (self.last.columns, self.last.rows);
        let mut groups = Vec::new();
        for first in 0..left.len() {
            if !std::mem::take(&mut left[first]) {
                continue;
            }
            let mut group = Group { cells: vec![first], columns: (first % columns, first % columns), rows: (first / columns, first / columns) };
            let mut next = 0;
            while let Some(i) = group.cells.get(next).copied() {
                next += 1;
                let (c, r) = (i % columns, i / columns);
                group.columns = (group.columns.0.min(c), group.columns.1.max(c));
                group.rows = (group.rows.0.min(r), group.rows.1.max(r));
                for r in r.saturating_sub(2)..(r + 3).min(rows) {
                    for c in c.saturating_sub(2)..(c + 3).min(columns) {
                        if std::mem::take(&mut left[r * columns + c]) {
                            group.cells.push(r * columns + c);
                        }
                    }
                }
            }
            groups.push(group);
        }
        groups
    }

    /// Whether it only goes on and off, as a cursor does.
    fn is_a_cursor(&self, group: &Group) -> bool {
        let first = &self.past[group.cells[0]];
        let blinks = |i: &usize| self.past[*i].at == first.at && self.past[*i].blinks;
        group.cells.len() <= 8 && group.columns.1 - group.columns.0 <= 1 && group.cells.iter().all(blinks)
    }

    /// Whether something in it can be read or seen. A page that only shows that it loads has grey boxes, and all of a box
    /// is as grey.
    fn has_words(&self, group: &Group) -> bool {
        let columns = self.last.columns;
        let mut its = vec![false; self.last.cells.len()];
        group.cells.iter().for_each(|i| its[*i] = true);
        let differs = |i: usize| i % columns + 1 < columns && its[i] && its[i + 1] && self.last.cells[i].abs_diff(self.last.cells[i + 1]) > Glance::DIFFERS;
        // The edges of boxes differ from the rest of them, too, but words are longer than that.
        let (long, least) = if group.cells.len() > Self::A_WORD { (5, 1) } else if group.cells.len() < 6 { (1, 1) } else { (1, 2) };
        group.cells.iter().filter(|i| (0..long).all(|n| differs(*i + n))).take(least).count() == least
    }

    /// Whether something has come up, and all of it is there and lies still. What goes on moving in its own place, such as
    /// a film, a spinner or a cursor, is let be. That by itself is nothing new.
    pub fn is_here(&self, now: Instant) -> bool {
        if self.is_elsewhere() {
            return true;
        }
        let (columns, cells) = (self.last.columns, self.last.cells.len());
        let mut news = self.news();
        let count = news.iter().filter(|new| **new).count();
        if self.echo.as_ref().is_some_and(|echo| now - echo.since < Echo::LASTS) && count <= cells / 25 {
            return false;
        }
        // What goes on moving in its own place now, and all of the part of the screen where it does.
        let restless = self.groups(self.past.iter().map(|past| past.is_restless(now)).collect());
        let restless: Vec<Group> = restless.into_iter().filter(|group| group.cells.iter().any(|i| self.past[*i].moved(now, ms(600)))).collect();
        let is_cursor: Vec<bool> = restless.iter().map(|group| self.is_a_cursor(group)).collect();
        let in_a_cursor = |i: &usize| restless.iter().zip(&is_cursor).any(|(group, is_cursor)| *is_cursor && group.cells.contains(i));
        let is_over = !(0..cells).any(|i| self.past[i].moved(now, Self::SURELY_STILL) && !in_a_cursor(&i));
        // It has come up and gone again, as “Sparar…” does, or a page that was loaded once more.
        if count <= 2 {
            return is_over && (0..cells).filter(|i| self.past[*i].at.is_some() && !self.was_clicked(*i) && !in_a_cursor(i)).count() > 2;
        }
        let mut is_theirs = vec![false; cells];
        for (group, is_cursor) in restless.iter().zip(&is_cursor) {
            let far = if *is_cursor { 0 } else { 2 };
            for r in group.rows.0.saturating_sub(far)..(group.rows.1 + far + 1).min(self.last.rows) {
                for c in group.columns.0.saturating_sub(far)..(group.columns.1 + far + 1).min(columns) {
                    is_theirs[r * columns + c] = true;
                }
            }
        }
        // More is coming.
        if (0..cells).filter(|i| !is_theirs[*i] && self.past[*i].moved(now, Self::STILL)).count() > 2 {
            return false;
        }
        news.iter_mut().zip(&is_theirs).for_each(|(new, theirs)| *new &= !theirs);
        // A ring that goes round tells that a page loads. Meanwhile, something small only says where that will come from.
        let goes_round = |(group, is_cursor): (&Group, &bool)| {
            let is_small = group.columns.1 - group.columns.0 < 8 && group.rows.1 - group.rows.0 < 8;
            let is_quick = |i: &usize| self.past[*i].times >= 4 && self.past[*i].times * 4 >= self.looks - self.past[*i].from;
            !is_cursor && is_small && group.cells.iter().any(is_quick)
        };
        let loads = restless.iter().zip(&is_cursor).any(goes_round);
        self.groups(news.clone()).iter().any(|group| {
            let is_still = |lately: Duration| !group.cells.iter().any(|i| self.past[*i].moved(now, lately));
            let is_small = group.cells.len() <= Self::A_WORD || group.rows.1 - group.rows.0 < 3;
            // A clock changes nothing but itself.
            let is_a_clock = is_small && count <= cells / 25 && group.cells.iter().any(|i| self.past[*i].ticks);
            let still = if is_a_clock { Self::NO_CLOCK } else if is_small { Self::SURELY_STILL } else { Self::STILL };
            // A light may go over grey boxes now and then.
            group.cells.len() > if loads { cells / 25 } else { 2 } && is_still(still) && (is_over || self.has_words(group))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A screen of 1920 x 1080 with these boxes on it: left, top, width, height and shade.
    fn boxes(boxes: &[[f64; 5]]) -> Glance {
        let (columns, rows) = (120, 67);
        let mut cells = vec![235.0; columns * rows];
        for [left, top, w, h, shade] in boxes {
            let covered = |cell: usize, from: f64, size: f64| {
                let at = (cell * Glance::CELL) as f64;
                ((from + size).min(at + 16.0) - from.max(at)).max(0.0) / 16.0
            };
            for row in (*top as usize / 16)..=((top + h) as usize / 16).min(rows - 1) {
                for column in (*left as usize / 16)..=((left + w) as usize / 16).min(columns - 1) {
                    let cell = &mut cells[row * columns + column];
                    *cell += (shade - *cell) * covered(column, *left, *w) * covered(row, *top, *h);
                }
            }
        }
        Glance { columns, rows, cells: cells.into_iter().map(|c| c as u8).collect() }
    }

    /// Lines of text: some cells are darker than others.
    fn text([left, top, w, h]: [f64; 4]) -> Vec<[f64; 5]> {
        let line = |row: usize| (0..(w / 16.0) as usize).map(move |n| [left + 16.0 * n as f64, top + 26.0 * row as f64, 16.0, 14.0, [120.0, 60.0, 150.0, 90.0, 40.0, 170.0, 110.0][(n * 5 + row * 3) % 7]]);
        (0..(h / 26.0).max(1.0) as usize).flat_map(line).collect()
    }

    /// When someone who waits hears that something has come up, in milliseconds. They look every 0.1 seconds
    /// for 10 seconds.
    fn comes_up(shows: impl Fn(f64) -> Vec<[f64; 5]>) -> Option<u64> {
        comes_up_within(10_000, shows)
    }

    fn comes_up_within(most: u64, shows: impl Fn(f64) -> Vec<[f64; 5]>) -> Option<u64> {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut arrival = Arrival::new(boxes(&shows(0.0)));
        (0..=most / 110).map(|n| 70 + n * 110).find(|ms| {
            arrival.look(boxes(&shows(*ms as f64)), at(*ms));
            arrival.is_here(at(*ms))
        })
    }

    /// A dot that goes round, with a tail after it. `turn` is how many milliseconds that takes.
    fn spinner(size: f64, turn: f64, tail: usize, t: f64) -> Vec<[f64; 5]> {
        let (dot, middle) = ((size / 6.0).max(3.0), (700.0, 400.0));
        let place = |n: usize| {
            let angle = std::f64::consts::TAU * (t / turn - n as f64 * 0.06);
            let radius = (size - dot) / 2.0;
            [middle.0 + radius * angle.cos() - dot / 2.0, middle.1 + radius * angle.sin() - dot / 2.0, dot, dot, 40.0 + 20.0 * n as f64]
        };
        (0..tail).map(place).collect()
    }

    /// Someone waits for a page or a download, without knowing what it will say.
    #[test]
    fn a_spinner_is_nothing_that_comes_up() {
        for size in [16.0, 24.0, 32.0, 48.0, 64.0, 96.0] {
            for turn in [700.0, 1000.0, 1800.0] {
                for (tail, from) in [(1, 0.0), (6, 0.0), (6, 430.0)] {
                    let which = format!("{size} px, {turn} ms, {tail}, from {from}");
                    let goes_round = |t: f64| if t >= from { spinner(size, turn, tail, t + 77.0) } else { vec![] };
                    assert_eq!(comes_up(goes_round), None, "{which}");
                    // The page is ready after three seconds, and then the spinner is gone. Or it goes on there.
                    let is_ready = |t: f64| if t < 3000.0 { goes_round(t) } else { text([300.0, 200.0, 1200.0, 700.0]) };
                    assert!(comes_up(is_ready).is_some_and(|ms| (3500..3900).contains(&ms)), "{which}: {:?}", comes_up(is_ready));
                    let only_stops = |t: f64| if t < 3000.0 { goes_round(t) } else { vec![] };
                    assert!(size < 24.0 || comes_up(only_stops).is_some_and(|ms| (3500..5000).contains(&ms)), "{which}: {:?}", comes_up(only_stops));
                    let goes_on = |what: [f64; 4]| move |t: f64| if t < 3000.0 { goes_round(t) } else { [goes_round(t), text(what)].concat() };
                    let page = goes_on([300.0, 600.0, 1200.0, 300.0]);
                    assert!(comes_up(page).is_some_and(|ms| (3500..4400).contains(&ms)), "{which}: {:?}", comes_up(page));
                    // While a page loads, something small only says where it will come from. One dot may be too little to
                    // be seen as a ring.
                    let address = goes_on([0.0, 1000.0, 300.0, 14.0]);
                    assert!(size < 24.0 || tail == 1 || comes_up(address).is_none(), "{which}: {:?}", comes_up(address));
                }
            }
        }
    }

    /// The same for a bar that says how far something has come, and for one that only goes back and forth.
    #[test]
    fn a_bar_that_fills_up_is_nothing_that_comes_up() {
        for wide in [240.0, 900.0, 1600.0] {
            for takes in [15_000.0, 60_000.0, 200_000.0] {
                let fills = |t: f64| vec![[160.0, 600.0, wide, 8.0, 200.0], [160.0, 600.0, wide * t / takes, 8.0, 30.0]];
                assert_eq!(comes_up(fills), None, "{wide} px in {takes} ms");
                let ready = |t: f64| if t < 4000.0 { fills(t) } else { vec![[160.0, 560.0, 300.0, 60.0, 30.0]] };
                assert!(comes_up(ready).is_some_and(|ms| (4500..5400).contains(&ms)), "{wide} px in {takes} ms: {:?}", comes_up(ready));
            }
            let back_and_forth = |t: f64| {
                let part = (t / 1300.0 + 0.3) % 2.0;
                vec![[160.0, 600.0, wide, 8.0, 200.0], [160.0 + (wide - 120.0) * part.min(2.0 - part), 600.0, 120.0, 8.0, 30.0]]
            };
            assert_eq!(comes_up(back_and_forth), None, "{wide} px");
        }
    }

    /// Many pages show grey boxes until they have something to show, and a light goes over them, or they
    /// grow lighter and darker.
    #[test]
    fn a_page_that_only_shows_that_it_loads_is_still_waited_for() {
        let ready: Vec<[f64; 5]> = (0..8).map(|row| [320.0, 220.0 + 80.0 * f64::from(row), 500.0 + 60.0 * f64::from(row % 4), 24.0, 90.0]).collect();
        for turn in [1200.0, 1600.0, 2000.0] {
            let empty = |shade: f64| (0..8).map(move |row| [320.0, 200.0 + 85.0 * f64::from(row), 1200.0, 60.0, shade]);
            // They may be there from the start, or come up first, and the light may be anywhere then.
            for (from, begun) in [(0.0, 0.4), (150.0, 0.4), (150.0, 0.0)] {
                let light = |t: f64| (0..8).map(move |row| [320.0 + 1040.0 * ((t / turn + begun) % 1.0), 200.0 + 85.0 * f64::from(row), 160.0, 60.0, 232.0]);
                let goes_over = |t: f64| if t < from { vec![] } else if t < 5000.0 { empty(205.0).chain(light(t)).collect() } else { ready.clone() };
                assert!(comes_up(goes_over).is_some_and(|ms| (5400..6400).contains(&ms)), "{turn} ms, from {from}, {begun}: {:?}", comes_up(goes_over));
            }
            let grows_darker = |t: f64| if t < 5000.0 { empty(215.0 + 15.0 * (std::f64::consts::TAU * t / turn).sin()).collect() } else { ready.clone() };
            assert!(comes_up(grows_darker).is_some_and(|ms| (5400..6400).contains(&ms)), "{turn} ms: {:?}", comes_up(grows_darker));
        }
    }

    #[test]
    fn what_comes_up_is_noticed_beside_all_kinds_of_things_that_move() {
        // Nothing else moves, and then nobody waits longer than before. But a word may be a clock.
        let after = |from: f64, what: [f64; 4]| move |t: f64| if t < from { vec![] } else { text(what) };
        let (page, message, word) = ([300.0, 200.0, 1200.0, 700.0], [1500.0, 900.0, 300.0, 70.0], [400.0, 300.0, 60.0, 14.0]);
        for (what, still) in [(page, 500), (message, 1200), (word, 1200)] {
            assert!(comes_up(after(2000.0, what)).is_some_and(|ms| (2000 + still..2300 + still).contains(&ms)), "{what:?}: {:?}", comes_up(after(2000.0, what)));
        }
        // A cursor blinks, a film plays, or the page itself has something in it that never stands still.
        let cursor = |t: f64| if t % 1060.0 < 530.0 { vec![[500.0, 500.0, 2.0, 20.0, 0.0]] } else { vec![] };
        let film = |at: [f64; 4], t: f64| vec![[at[0], at[1], at[2], at[3], (t * 7.3) % 200.0]];
        assert_eq!(comes_up(cursor), None);
        assert_eq!(comes_up(|t| film([1200.0, 100.0, 640.0, 360.0], t)), None);
        assert_eq!(comes_up(|t| film([1200.0, 100.0, 120.0, 60.0], t)), None);
        for what in [page, message] {
            let beside_a_cursor = |t: f64| [cursor(t), after(2000.0, what)(t)].concat();
            let beside_a_film = |t: f64| [film([20.0, 20.0, 240.0, 160.0], t), after(2000.0, what)(t)].concat();
            let with_a_film_in_it = |t: f64| [after(2000.0, what)(t), if t < 2000.0 { vec![] } else { film([what[0] + 40.0, what[1] + 20.0, 60.0, 30.0], t) }].concat();
            assert!(comes_up(beside_a_cursor).is_some_and(|ms| (2500..3400).contains(&ms)), "{what:?}: {:?}", comes_up(beside_a_cursor));
            assert!(comes_up(beside_a_film).is_some_and(|ms| (2500..3400).contains(&ms)), "{what:?}: {:?}", comes_up(beside_a_film));
            if what == page {
                assert!(comes_up(with_a_film_in_it).is_some_and(|ms| (2500..3400).contains(&ms)), "{:?}", comes_up(with_a_film_in_it));
            }
        }
        // “Spela upp den filmen.” Then half of the page moves.
        let plays = |t: f64| if t < 2000.0 { vec![] } else { [text([1450.0, 100.0, 440.0, 900.0]), film([100.0, 100.0, 1280.0, 720.0], t)].concat() };
        assert!(comes_up(plays).is_some_and(|ms| (2500..3400).contains(&ms)), "{:?}", comes_up(plays));
    }

    /// A page comes up a part at a time until 5 seconds have gone. A terminal writes a line every 0.2 seconds
    /// until 7 have.
    #[test]
    fn what_goes_on_coming_up_isnt_ready() {
        let page = |t: f64| (0..10).map(f64::from).filter(|n| t >= 2000.0 + 330.0 * n).map(|n| [300.0, 60.0 + 95.0 * n, 1200.0, 45.0, 60.0]).collect::<Vec<_>>();
        assert!(comes_up(page).is_some_and(|ms| (5400..6400).contains(&ms)), "a page: {:?}", comes_up(page));
        let lines = |t: f64| (0..30).map(f64::from).filter(|n| t >= 1000.0 + 200.0 * n).map(|n| [16.0, 40.0 + 20.0 * n, 250.0 + 14.0 * (n * 37.0 % 60.0), 13.0, 90.0]).collect::<Vec<_>>();
        assert!(comes_up(lines).is_some_and(|ms| (7200..8300).contains(&ms)), "a terminal: {:?}", comes_up(lines));
    }

    /// The cursor blinks in a small box that asks for a name. “Fel kod” comes up right below a box where it blinks.
    #[test]
    fn a_cursor_hides_nothing_that_comes_up_around_it() {
        for began in (0..530).step_by(97).map(f64::from) {
            let cursor = |t: f64| if (t + began) % 1060.0 < 530.0 { vec![[730.0, 460.0, 2.0, 20.0, 0.0]] } else { vec![] };
            let asks = |t: f64| if t < 2000.0 { vec![] } else { [vec![[700.0, 400.0, 380.0, 170.0, 60.0]], cursor(t)].concat() };
            assert!(comes_up(asks).is_some_and(|ms| (2500..3400).contains(&ms)), "{began}: {:?}", comes_up(asks));
            let says = |t: f64| [cursor(t), if t < 2000.0 { vec![] } else { vec![[724.0, 492.0, 200.0, 14.0, 120.0]] }].concat();
            assert!(comes_up(says).is_some_and(|ms| (2500..3900).contains(&ms)), "{began}: {:?}", comes_up(says));
        }
    }

    /// “Sparar…” comes up with something that goes round in it. After three seconds it's gone, and all looks as
    /// it did. Or a page is loaded again, and is white for a moment. But a cursor also goes and comes back.
    #[test]
    fn a_wait_is_over_when_what_came_up_has_gone() {
        let cursor = |t: f64| if t % 1060.0 < 530.0 { vec![[300.0, 460.0, 2.0, 20.0, 0.0]] } else { vec![] };
        let saves = |t: f64| match t {
            300.0..3300.0 => [vec![[600.0, 340.0, 300.0, 120.0, 180.0]], spinner(32.0, 900.0, 6, t)].concat(),
            _ => vec![],
        };
        assert!(comes_up(saves).is_some_and(|ms| (3300..5500).contains(&ms)), "{:?}", comes_up(saves));
        let beside_a_cursor = |t: f64| [cursor(t), saves(t)].concat();
        assert!(comes_up(beside_a_cursor).is_some_and(|ms| (3300..5500).contains(&ms)), "{:?}", comes_up(beside_a_cursor));
        let page: Vec<[f64; 5]> = (0..8).map(|row| [320.0, 220.0 + 80.0 * f64::from(row), 900.0, 24.0, 90.0]).collect();
        let loads = |t: f64| if (200.0..600.0).contains(&t) { vec![] } else { page.clone() };
        assert!(comes_up(loads).is_some_and(|ms| (1100..2500).contains(&ms)), "{:?}", comes_up(loads));
    }

    /// Grey boxes on a white page that grow paler and darker in 2 seconds, as in Tailwind and MUI. A thin line that
    /// fills up in a minute. And a clock with seconds.
    #[test]
    fn what_changes_softly_or_seldom_is_nothing_that_comes_up() {
        for (what, dark, pale, turn) in [("Tailwind", 231.5, 243.3, 2000.0), ("MUI", 227.0, 243.8, 2000.0), ("a slow one", 222.0, 232.0, 2400.0), ("a strong one", 215.0, 239.0, 2400.0)] {
            for begun in (0..12).map(|n| f64::from(n) * turn / 12.0) {
                // They may be there from the start, or come up first.
                for from in [0.0, 150.0] {
                    let pulses = |t: f64| {
                        let shade = dark + (pale - dark) * (1.0 - (std::f64::consts::TAU * (t + begun) / turn).cos()) / 2.0;
                        let boxes = (0..if t < from { 0 } else { 8 }).map(|row| [320.0, 200.0 + 85.0 * f64::from(row), 1200.0, 60.0, shade]);
                        std::iter::once([0.0, 0.0, 1920.0, 1072.0, 255.0]).chain(boxes).collect()
                    };
                    assert_eq!(comes_up_within(4_000, pulses), None, "{what}, {begun} into it, from {from}");
                }
            }
        }
        assert_eq!(comes_up(|t| vec![[160.0, 600.0, 300.0, 4.0, 200.0], [160.0, 600.0, 30.0 + t / 200.0, 4.0, 60.0]]), None, "a thin line");
        let clock = |t: f64| {
            let second = (t / 1000.0) as usize;
            vec![[1300.0, 400.0, 18.0, 30.0, [60.0, 120.0, 90.0, 150.0, 75.0][second % 5]], [1322.0, 400.0, 18.0, 30.0, [140.0, 80.0, 160.0, 100.0][second % 4]]]
        };
        assert_eq!(comes_up(clock), None, "a clock");
    }

    #[test]
    fn shrinking_resolution_mid_echo_does_not_panic() {
        let start = Instant::now();
        let big = Glance { columns: 8, rows: 4, cells: vec![100; 32] };
        let small = Glance { columns: 4, rows: 2, cells: vec![120; 8] };
        let mut arrival = Arrival::new(big).after(Some(Spot { at: (8, 8), thing: Some([0, 0, 16, 16]) }), start);
        arrival.look(small, start + ms(1000));
        assert!(arrival.has_news());
        assert!(arrival.is_here(start + ms(1500)));
        assert!(!arrival.looks_clicked());
    }
}
