//! Finding what someone means by a place and a few words, so that a click lands
//! on the thing and not beside it. An AI reads better than it measures, but it
//! rarely points far away. So what is at the place comes first, then things with
//! the whole name nearby, then text that anyone can read there. A part of a name
//! only counts right beside the place.

use crate::names::{about_a_box, beside, goes_on, has_no_words, icon_names, named_after, numbers_in, plain, says_all_of, says_nothing, telling_word, telling_words, unlike, without_kind, ALMOST, EXACT, SAME};
use crate::read::{emptiest, places, Reader, Word, INSIDE};
use crate::{compare_elements, owner_of, runtime_id_identity, variant_bool, variant_i32};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use windows::core::{BSTR, VARIANT};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition, IUIAutomationElement, IUIAutomationItemContainerPattern,
    IUIAutomationScrollItemPattern, IUIAutomationVirtualizedItemPattern,
    PropertyConditionFlags, PropertyConditionFlags_IgnoreCase, PropertyConditionFlags_MatchSubstring,
    ToggleState, ToggleState_Off, ToggleState_On, TreeScope_Descendants, UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId,
    UIA_ComboBoxControlTypeId, UIA_ControlTypePropertyId, UIA_DataItemControlTypeId, UIA_DocumentControlTypeId,
    UIA_EditControlTypeId, UIA_HeaderItemControlTypeId, UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId,
    UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId, UIA_ItemContainerPatternId, UIA_ListItemControlTypeId, UIA_MenuItemControlTypeId,
    UIA_NamePropertyId, UIA_RadioButtonControlTypeId, UIA_ScrollItemPatternId, UIA_ScrollVerticalScrollPercentPropertyId,
    UIA_ScrollVerticalViewSizePropertyId, UIA_ScrollVerticallyScrollablePropertyId, UIA_SelectionItemIsSelectedPropertyId, UIA_SliderControlTypeId, UIA_SpinnerControlTypeId,
    UIA_SplitButtonControlTypeId, UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_ToggleToggleStatePropertyId, UIA_TreeItemControlTypeId,
    UIA_VirtualizedItemPatternId, UIA_CONTROLTYPE_ID,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetAncestor, GetClassNameW, GetClientRect, GetForegroundWindow, GetWindowRect, IsIconic,
    IsWindowVisible, RealGetWindowClassW, SendMessageTimeoutW, WindowFromPoint, GA_ROOT, LB_FINDSTRINGEXACT, LB_GETITEMHEIGHT,
    LB_SETTOPINDEX, SMTO_ABORTIFHUNG, WM_GETOBJECT,
};

/// What to look for.
#[derive(Deserialize)]
pub struct Wanted {
    /// The words on it. Empty for something without words.
    pub find: String,
    /// When several have the same words: what stands beside the one that is meant, such as
    /// the name on its row or the heading on its card.
    #[serde(default)]
    pub beside: String,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    /// How many pixels away it may be.
    #[serde(default)]
    pub reach: f64,
    /// How large things are on that screen, compared with 96 dots per inch.
    #[serde(default = "one")]
    pub scale: f64,
    /// Nobody said where it is, or the screen has changed since. Then only the
    /// whole name counts, and there may only be one of it.
    #[serde(default)]
    pub anywhere: bool,
    /// The place has been looked at closely. Of several with the same name, the
    /// nearest one is meant. To `scroll`, the words are surely on it, and don't only say what
    /// a picture looks like.
    #[serde(default)]
    pub exact: bool,
    /// It will be dragged. In a list of files, that only works by the name.
    #[serde(default)]
    pub drag: bool,
    /// Without a place, the window here counts as well as the app in front.
    #[serde(default)]
    pub elsewhere: Option<(i32, i32)>,
    /// Nobody clicks on it yet. Someone only wants to know whether it can be seen in the window
    /// at the place.
    #[serde(default)]
    pub seen: bool,
    /// It can't be seen. The app may have it further down or up, and is asked to scroll there.
    #[serde(default)]
    pub scroll: bool,
    /// For both of these, only the list at the place counts.
    #[serde(default)]
    pub list: bool,
    /// The app is too slow to tell what is in it. Then only what can be read counts, and what is
    /// right at the place.
    #[serde(default)]
    pub only_read: bool,
    /// Nobody has looked where it is, and someone may still be saying what it's called. Then it has to be the only
    /// one in the app in front with exactly that name, and nothing else there may begin with it.
    #[serde(default)]
    pub alone: bool,
    /// The window that is in use, when Glide's own may be in front of it.
    #[serde(default)]
    pub window: isize,
}

impl Wanted {
    /// Which window to look in first.
    fn first(&self) -> Option<POINT> {
        let place = if self.anywhere { self.elsewhere } else { Some((self.x, self.y)) };
        place.map(|(x, y)| POINT { x, y })
    }

    fn in_use(&self) -> HWND {
        if self.window == 0 {
            return in_front();
        }
        let h = HWND(self.window as *mut _);
        #[cfg(not(test))]
        unsafe {
            let root = GetAncestor(h, GA_ROOT);
            if !root.0.is_null() && IsWindowVisible(root).as_bool() && !IsIconic(root).as_bool() {
                root
            } else {
                in_front()
            }
        }
        #[cfg(test)]
        h
    }
}

fn one() -> f64 {
    1.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum How {
    /// It has the name that was asked for.
    Name,
    /// The words can be read there.
    Text,
    /// Its name is only something like the words.
    Like,
    /// It can be clicked and is at the place, and there are no words to go by. For a
    /// field, the words are often only beside it.
    Here,
    /// It has no name. But it's what they point at, and in the row that they told.
    Beside,
    /// It can be clicked and is at the place, but it's called something else, or
    /// nothing at all.
    Other,
}

/// Where to click, and the thing itself, in pixels.
#[derive(Debug, Serialize)]
pub struct Found {
    pub how: How,
    pub name: String,
    /// It's in a menu, which often brings up a dialog.
    pub menu: bool,
    /// It's called something `Other` than that, and is one of several in a list.
    pub row: bool,
    /// The app shows it in grey, and a click on it does nothing.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub grey: bool,
    /// Whether it's on, if it's a box to tick, a switch or one of several to choose.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on: Option<bool>,
    pub x: i32,
    pub y: i32,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

/// What scrolls up and down at a place, such as a list or a page.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Pane {
    /// The same for as long as it's there, also when it gets more room.
    pub id: u64,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    /// How much of it there is above and below, counted in how much of it that shows.
    pub above: f64,
    pub below: f64,
}

/// What came of the search.
#[derive(Debug, Default, Serialize)]
pub struct Answer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub found: Option<Found>,
    /// So many things have the name, and nobody can tell which one is meant.
    #[serde(skip_serializing_if = "is_zero")]
    pub several: usize,
    /// The words are only in the middle of longer texts, in these places.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub in_a_text: Vec<(i32, i32)>,
    /// The words say that it's this one, but the place is somewhere else. When something is `found` that nobody can
    /// tell what it is, this is the same place on the row that they tell.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub near: Option<(i32, i32)>,
    /// Where the words are that tell which one it is, when that is clear.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mark: Option<(i32, i32)>,
    /// The list that someone asked about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane: Option<Pane>,
    /// The words can't be seen there, and so much of it has nothing to read, in one piece.
    pub empty: f64,
    /// The app has scrolled to something outside the list at the place.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub elsewhere: bool,
    /// Only what can be read counts, and Windows can't read here.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub blind: bool,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// Something on the screen with a name, and what kind of thing it is.
#[derive(Debug, Clone)]
struct Named {
    name: String,
    kind: UIA_CONTROLTYPE_ID,
    rect: RECT,
}

impl Named {
    fn clickable(&self) -> bool {
        is_clickable(self.kind)
    }

    /// Something that people write in or set. Its name often stands beside it, and
    /// a button may have the same one.
    fn field(&self) -> bool {
        [UIA_EditControlTypeId, UIA_ComboBoxControlTypeId, UIA_SliderControlTypeId, UIA_SpinnerControlTypeId].contains(&self.kind)
    }

    fn in_a_menu(&self) -> bool {
        self.kind == UIA_MenuItemControlTypeId
    }

    /// A tick box or the like, which often has its words beside it.
    fn ticks(&self) -> bool {
        self.kind == UIA_CheckBoxControlTypeId || self.kind == UIA_RadioButtonControlTypeId
    }

    /// A button or a link, which does something by itself.
    fn presses(&self) -> bool {
        [UIA_ButtonControlTypeId, UIA_HyperlinkControlTypeId, UIA_SplitButtonControlTypeId].contains(&self.kind)
    }

    fn is_a_row(&self) -> bool {
        is_row(self.kind)
    }
}

/// A place in a list, a table or a menu, with other things in it.
fn is_row(kind: UIA_CONTROLTYPE_ID) -> bool {
    [
        UIA_ListItemControlTypeId,
        UIA_DataItemControlTypeId,
        UIA_TreeItemControlTypeId,
        UIA_HeaderItemControlTypeId,
        UIA_TabItemControlTypeId,
        UIA_MenuItemControlTypeId,
    ]
    .contains(&kind)
}

fn size(r: &RECT) -> i64 {
    (r.right - r.left) as i64 * (r.bottom - r.top) as i64
}

fn holds(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// How far it is from a place to the nearest edge of something, across and down.
fn gap(r: &RECT, x: i32, y: i32) -> (f64, f64) {
    ((r.left - x).max(x - r.right + 1).max(0) as f64, (r.top - y).max(y - r.bottom + 1).max(0) as f64)
}

/// How much a step to the side counts. An AI hits the right row far better than the
/// right column.
const ACROSS: f64 = 0.4;

/// The same as one number, 0 inside it.
fn away(r: &RECT, x: i32, y: i32) -> f64 {
    let (across, down) = gap(r, x, y);
    across * ACROSS + down
}

/// Whether something is as near as it has to be.
fn within(r: &RECT, x: i32, y: i32, reach: f64) -> bool {
    let (across, down) = gap(r, x, y);
    across <= reach && down <= reach / 2.0
}

fn middle(r: &RECT) -> POINT {
    POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 }
}

/// The same place on a thing, only not on its very edge.
fn off_the_edge(r: &RECT, at: POINT, scale: f64) -> POINT {
    let inside = |at: i32, from: i32, to: i32| {
        let edge = ((3.0 * scale) as i32).min((to - from) / 4).max(0);
        at.max(from + edge).min(to - 1 - edge)
    };
    POINT { x: inside(at.x, r.left, r.right), y: inside(at.y, r.top, r.bottom) }
}

/// When one thing is only so much nearer the place than another, either of them may
/// be meant.
const AS_NEAR: f64 = 12.0;

/// The same for two in one row, as a part of how far away they may be. An AI often
/// points a little too far to the side.
const IN_A_ROW: f64 = 0.2;

/// A browser guesses what is at a place when someone asks, and knows it so much later.
const KNOWS: Duration = Duration::from_millis(40);

/// A name that is only like the words, or a part of a longer text, counts so close
/// to the place.
const BESIDE: f64 = 48.0;

/// Words that are only read count so close to the place, when they may be on something else.
const CLOSE: f64 = 100.0;

/// Which of several places is meant.
#[derive(Debug, PartialEq)]
enum Pick {
    None,
    One(usize),
    Several(usize),
    /// The words say that it's this one, and the place is at another.
    Elsewhere(usize),
}

/// Choose by how near they are. Their size settles it between one that lies on
/// top of the other.
fn nearest(rects: &[RECT], x: i32, y: i32, reach: f64, scale: f64) -> Pick {
    let mut near: Vec<(f64, i64, usize)> = rects
        .iter()
        .enumerate()
        .filter(|(_, r)| r.right > r.left && r.bottom > r.top && within(r, x, y, reach))
        .map(|(i, r)| (away(r, x, y), size(r), i))
        .collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let Some(&(first, _, i)) = near.first() else { return Pick::None };
    // Someone who points between two rows of a list with the same button in each
    // may mean either of them. “Läs mer” may be on every card in a row, and then only one
    // that they point right at is surely the one.
    let right_at_it = scale == 0.0 || is_beside(&rects[i], x, y, scale);
    let as_near = |(away, _, other): &&(f64, i64, usize)| {
        let (one, other) = (&rects[i], &rects[*other]);
        let in_a_row = in_a_row(one, other);
        let room = if in_a_row { reach * IN_A_ROW * ACROSS } else { AS_NEAR };
        !overlaps(one, other) && (*away - first < room * scale || (in_a_row && !right_at_it))
    };
    let as_near = near.iter().filter(as_near).count();
    if first > 0.0 && as_near > 0 { Pick::Several(as_near + 1) } else { Pick::One(i) }
}

/// The one of these that the AI points right at, or no further beside than it may miss with.
fn pointed_at(rects: &[RECT], at: Option<POINT>, scale: f64) -> Option<usize> {
    let at = at?;
    let near = |i: &usize| away(&rects[*i], at.x, at.y);
    (0..rects.len())
        .filter(|i| size(&rects[*i]) > 0 && near(i) <= 2.0 * AS_NEAR * scale)
        .min_by(|a, b| near(a).total_cmp(&near(b)).then(size(&rects[*a]).cmp(&size(&rects[*b]))))
}

/// What the words beside it tell about which of several is meant.
enum Told {
    Nothing,
    One(usize),
    /// They may just as well be about the one that the AI points right at.
    Perhaps,
}

/// How much further from some words the next one has to be, when they tell which one is meant.
const CLEARLY: f64 = 40.0;

/// How far something is from the words that may tell what it's for.
fn from_words(t: &RECT, mark: &RECT, scale: f64) -> f64 {
    let across = (t.left - mark.right).max(mark.left - t.right).max(0) as f64;
    let down = (t.top - mark.bottom).max(mark.top - t.bottom).max(0) as f64;
    // What comes before some words is most likely about what is before them.
    let before = if t.right <= mark.left + A_LITTLE { 2.0 * across + CLEARLY * scale } else { 0.0 };
    let above = if t.bottom <= mark.top + A_LITTLE { down / 2.0 + CLEARLY * scale } else { 0.0 };
    across + down / 2.0 + before + above
}

/// How well the words beside a thing fit it.
#[derive(Clone, Copy)]
struct Fit {
    unlike: f64,
    /// They are in the same row, but no box says that they belong together.
    only_the_row: bool,
    mark: Option<usize>,
}

impl Fit {
    fn is_better_than(self, other: Option<Fit>) -> bool {
        other.is_none_or(|other| (self.unlike, self.only_the_row) < (other.unlike, other.only_the_row))
    }
}

/// Which of several with the same words is meant, by what stands beside it. `marks` is where
/// those words are, and how unlike them the text there is.
fn one_beside(rects: &[RECT], marks: &[(RECT, f64)], at: Option<POINT>, scale: f64) -> Pick {
    let far = |t: &RECT, mark: &RECT| from_words(t, mark, scale);
    let least = |t: &RECT, which: &dyn Fn(&(RECT, f64)) -> bool| {
        marks.iter().filter(|mark| which(mark)).map(|(mark, _)| far(t, mark)).min_by(f64::total_cmp)
    };
    // In a list, the row tells. “faktura (2)” only counts when there is no “faktura”.
    let row_of = |t: &RECT| marks.iter().filter(|(mark, _)| in_a_row(mark, t)).map(|(_, unlike)| *unlike).min_by(f64::total_cmp);
    let best = rects.iter().filter_map(row_of).min_by(f64::total_cmp);
    let down = |t: &RECT| at.map_or(0.0, |at| gap(t, at.x, at.y).1);
    // A heart may lie on the picture above its words, and then the one on the card below is
    // nearer to them. So one that the AI points right at is never passed over for that.
    let elsewhere = |i: usize| match pointed_at(rects, at, scale) {
        Some(another) if !overlaps(&rects[another], &rects[i]) => Pick::Several(2),
        _ => Pick::Elsewhere(i),
    };
    let those: Vec<(f64, usize)> = match best {
        Some(best) => {
            let its = |t: &RECT| least(t, &|(mark, unlike)| in_a_row(mark, t) && *unlike <= best);
            let mut rows: Vec<(f64, usize)> = rects.iter().enumerate().filter_map(|(i, t)| Some((its(t)?, i))).collect();
            // When the words are in several rows, it's the one at the height of the place.
            let nearest = rows.iter().map(|(_, i)| down(&rects[*i])).fold(f64::MAX, f64::min);
            rows.retain(|(_, i)| down(&rects[*i]) < nearest + AS_NEAR * scale);
            // And of several in one row, such as one for each day, it's the one right above or below
            // the place, or beside it.
            if at.is_some() && rows.iter().any(|(_, i)| !overlaps(&rects[*i], &rects[rows[0].1])) {
                let across = |i: usize| at.map_or(0.0, |at| gap(&rects[i], at.x, at.y).0);
                let one = rows.iter().map(|(_, i)| *i).min_by(|a, b| across(*a).total_cmp(&across(*b))).unwrap_or(rows[0].1);
                let as_near = |i: usize| !overlaps(&rects[i], &rects[one]) && across(i) <= across(one) + BESIDE * scale;
                if across(one) > BESIDE * scale || rows.iter().any(|(_, i)| as_near(*i)) {
                    return Pick::Several(rows.len());
                }
                rows.retain(|(_, i)| overlaps(&rects[*i], &rects[one]));
            }
            rows
        }
        // On a card they stand above it or below. An AI is seldom wrong about how high up it is,
        // but it may be a whole card. Then another one is clearly nearer to the words.
        None => {
            let all: Vec<(f64, usize)> = rects.iter().enumerate().filter_map(|(i, t)| Some((least(t, &|_| true)?, i))).collect();
            let level: Vec<(f64, usize)> = all.iter().copied().filter(|(_, i)| at.is_some() && down(&rects[*i]) <= BESIDE * scale).collect();
            let first = |those: &[(f64, usize)]| those.iter().copied().min_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((nearest, i)) = first(&all).filter(|_| at.is_some()) {
                if first(&level).is_none_or(|(far, _)| far - nearest > CLEARLY * scale) {
                    return elsewhere(i);
                }
            }
            level
        }
    };
    let size = |i: usize| size(&rects[i]);
    let Some(&(first, _)) = those.iter().min_by(|a, b| a.0.total_cmp(&b.0)) else { return Pick::None };
    let alike = || those.iter().filter(|(far, _)| far - first < CLEARLY * scale).map(|(_, i)| *i);
    // A cell and the button in it are one.
    let Some(one) = alike().min_by_key(|i| size(*i)) else { return Pick::None };
    let others: Vec<usize> = alike().filter(|i| !overlaps(&rects[*i], &rects[one])).collect();
    // It may point a little beside it.
    let away = |i: usize| at.map(|at| gap(&rects[i], at.x, at.y)).map_or(f64::MAX, |(across, down)| across.max(down));
    let pointed = those.iter().map(|(_, i)| *i).filter(|i| away(*i) <= AS_NEAR * scale).min_by(|a, b| away(*a).total_cmp(&away(*b)).then(size(*a).cmp(&size(*b))));
    match pointed {
        Some(at_it) if others.contains(&at_it) => Pick::One(at_it),
        Some(at_it) if !overlaps(&rects[at_it], &rects[one]) => elsewhere(one),
        None if !others.is_empty() => Pick::Several(others.len() + 1),
        _ => Pick::One(one),
    }
}

/// The only one there is, when nobody has said where. A thing and what lies on
/// top of it, such as a link in a row, count as one.
fn only(rects: &[RECT]) -> Pick {
    let Some(i) = (0..rects.len()).filter(|i| size(&rects[*i]) > 0).min_by_key(|i| size(&rects[*i])) else {
        return Pick::None;
    };
    let others = rects.iter().filter(|r| size(r) > 0 && !overlaps(&rects[i], r)).count();
    if others > 0 { Pick::Several(others + 1) } else { Pick::One(i) }
}

/// Whether two things stand beside each other. In a list, each row may lie a little over the
/// next, so half of the lower one has to.
fn in_a_row(a: &RECT, b: &RECT) -> bool {
    let both = a.bottom.min(b.bottom) - a.top.max(b.top);
    both > 0 && 2 * both >= (a.bottom - a.top).min(b.bottom - b.top)
}

/// Whether a place is no further to the side of something than right beside it.
fn is_beside(r: &RECT, x: i32, y: i32, scale: f64) -> bool {
    gap(r, x, y).0 <= BESIDE * scale
}

/// Whether words belong to a small box: in the same row, right beside it.
fn stands_beside(words: &RECT, small: &RECT, scale: f64) -> bool {
    let between = (words.left - small.right).max(small.left - words.right).max(0) as f64;
    in_a_row(words, small) && between <= 40.0 * scale
}

/// Whether words say what a field is for: in it, right above it or to the left.
/// Those below it or to the right are most likely about the next one.
fn is_label_of(words: &RECT, field: &RECT, scale: f64) -> bool {
    let above = (field.top - words.bottom) as f64;
    let left = (field.left - words.right) as f64;
    let over_it = words.left < field.right && field.left < words.right;
    overlaps(words, field) || (over_it && (0.0..=40.0 * scale).contains(&above)) || (in_a_row(words, field) && (0.0..=160.0 * scale).contains(&left))
}

/// Where the words that tell which one it is stand, if anyone can say, and whether they are level with a place. They may be on
/// several rows, and then it's the one that the thing in `told` is on.
fn where_they_stand(marks: &[(RECT, f64)], at: (i32, i32), told: Option<(i32, i32)>) -> Option<(RECT, bool)> {
    let least = marks.iter().map(|(_, unlike)| *unlike).fold(f64::MAX, f64::min);
    let level = |r: &RECT, at: (i32, i32)| (r.top..r.bottom).contains(&at.1);
    let best = || marks.iter().filter(|(_, unlike)| *unlike <= least).map(|(r, _)| r);
    let theirs = told.and_then(|told| best().find(|r| level(r, told)));
    let one = theirs.or(best().next())?;
    // “Karin Ek (du)” where it points may be her, just as well as “Karin Ek” on another row.
    let another = |(r, unlike): &(RECT, f64)| !in_a_row(r, one) && (*unlike <= least || level(r, at));
    if theirs.is_none() && marks.iter().any(another) {
        return None;
    }
    let words = best().filter(|r| in_a_row(r, one)).min_by_key(|r| size(r))?;
    // A name in a cell that is as high as three rows is for all of them.
    Some((*words, best().any(|r| in_a_row(r, one) && level(r, at) && !holds(r, at.0, at.1))))
}

/// Whether two of these, by where their tops are, belong to a list with rows of the same height.
fn in_even_rows(tops: &[i32], one: i32, other: i32) -> bool {
    let place = |top: i32| tops.iter().position(|t| *t == top);
    let Some((a, b)) = place(one.min(other)).zip(place(one.max(other))).filter(|(a, b)| a < b) else { return false };
    let is_even = |i: usize| i + 1 < tops.len() && (tops[i + 1] - tops[i] - (tops[a + 1] - tops[a])).abs() <= A_LITTLE;
    // With only two, nobody can tell.
    (a..b).all(is_even) && (b - a > 1 || is_even(b) || (a > 0 && is_even(a - 1)))
}

fn is_inside(a: &RECT, b: &RECT) -> bool {
    a.left >= b.left && a.right <= b.right && a.top >= b.top && a.bottom <= b.bottom
}

/// Cells in a table may lie a pixel over each other when Windows enlarges everything by 125%, and
/// are still beside each other.
const A_LITTLE: i32 = 2;

/// Whether one lies on the other.
fn overlaps(a: &RECT, b: &RECT) -> bool {
    let across = a.right.min(b.right) - a.left.max(b.left);
    let down = a.bottom.min(b.bottom) - a.top.max(b.top);
    let on_it = |small: &RECT, large: &RECT| is_inside(small, large) && small.right > small.left && small.bottom > small.top;
    (across > A_LITTLE && down > A_LITTLE) || on_it(a, b) || on_it(b, a)
}

/// Things with the whole name, and at most so unlike the words. A text only counts
/// when nothing that can be clicked has it.
fn with_whole_name(found: &[Named], words: &str, texts_too: bool, most: f64) -> Vec<usize> {
    let whole = |clickable: bool| -> Vec<usize> {
        let same = |t: &Named| t.clickable() == clickable && unlike(words, &t.name).is_some_and(|u| u <= most);
        (0..found.len()).filter(|i| same(&found[*i])).collect()
    };
    let things = whole(true);
    if things.is_empty() && texts_too { whole(false) } else { things }
}

/// Words right at the place that are only text. Many buttons and rows have no name of
/// their own, only words in them. Not when they are about something with that name.
fn words_there(found: &[Named], named: &[usize], &Search { words, at, scale, .. }: &Search, most: f64) -> Vec<usize> {
    let Some(at) = at else { return Vec::new() };
    let far = |t: &Named| away(&t.rect, at.x, at.y);
    // Windows calls a switch a button, and its words may stand on any side of it. A link in a
    // menu beside a list, where a row has the same words, is something else.
    let switch = |t: &Named| t.ticks() || t.kind == UIA_ButtonControlTypeId;
    let about = |text: &Named, t: &Named| {
        far(t) <= far(text) + AS_NEAR * scale
            || ((t.field() || switch(t)) && is_label_of(&text.rect, &t.rect, scale))
            || (switch(t) && stands_beside(&text.rect, &t.rect, scale))
            // A switch often stands to the right of its own words, and far from them.
            || (in_a_row(&text.rect, &t.rect) && t.rect.left >= text.rect.right)
    };
    let says = |t: &Named| !t.clickable() && far(t) <= BESIDE * scale && unlike(words, &t.name).is_some_and(|u| u <= most);
    (0..found.len()).filter(|i| says(&found[*i]) && !named.iter().any(|n| about(&found[*i], &found[*n]))).collect()
}

/// A picture of a cross that closes something. A button with “Stäng” on it is wider, and a
/// calculator has one that multiplies.
fn is_cross(t: &Named) -> bool {
    let name = plain(&t.name);
    let closes = matches!(name.as_str(), "stäng" | "close" | "x" | "×" | "✕") || goes_on("stäng", &name) || goes_on("close", &name);
    closes && is_as_high_as_wide(&t.rect)
}

/// Whether it's a picture, rather than a button with words on it.
fn is_as_high_as_wide(r: &RECT) -> bool {
    (r.right - r.left) as f64 <= 1.7 * (r.bottom - r.top) as f64
}

/// The cross that Windows itself puts in the corner. It's twice as wide as it's high when
/// the window fills the screen.
fn closes_the_window(t: &Named, window: HWND, scale: f64) -> bool {
    let mut w = RECT::default();
    let near = |a: i32, b: i32| f64::from((a - b).abs()) <= 16.0 * scale;
    let in_the_corner = unsafe { GetWindowRect(window, &mut w) }.is_ok() && near(t.rect.right, w.right) && near(t.rect.top, w.top);
    in_the_corner
        && (t.name.trim() == "×"
            || matches!(
                plain(&t.name).as_str(),
                "stäng" | "close" | "close window" | "stäng fönster"
            ))
}

/// Something that can be clicked with a name like the words, right beside the
/// place. Never by a letter or two that many names have in them.
fn with_name_like(found: &[Named], words: &str, x: i32, y: i32, scale: f64) -> Option<usize> {
    if words.chars().filter(|c| c.is_alphanumeric()).count() < 3 {
        return None;
    }
    found
        .iter()
        .enumerate()
        .filter(|(_, t)| t.clickable())
        .filter_map(|(i, t)| {
            let away = away(&t.rect, x, y);
            let unlike = unlike(words, &t.name).filter(|u| *u <= ALMOST)?;
            (away <= BESIDE * scale).then_some((away + unlike * BESIDE * scale, i))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, i)| i)
}

/// What anyone would click on.
fn is_clickable(ct: UIA_CONTROLTYPE_ID) -> bool {
    [
        UIA_ButtonControlTypeId,
        UIA_HyperlinkControlTypeId,
        UIA_CheckBoxControlTypeId,
        UIA_TabItemControlTypeId,
        UIA_RadioButtonControlTypeId,
        UIA_MenuItemControlTypeId,
        UIA_EditControlTypeId,
        UIA_ComboBoxControlTypeId,
        UIA_ListItemControlTypeId,
        UIA_TreeItemControlTypeId,
        UIA_DataItemControlTypeId,
        UIA_HeaderItemControlTypeId,
        UIA_SplitButtonControlTypeId,
        UIA_SliderControlTypeId,
        UIA_SpinnerControlTypeId,
    ]
    .contains(&ct)
}

/// What people press or pick, and never write in.
pub fn is_pressed(kind: UIA_CONTROLTYPE_ID) -> bool {
    [
        UIA_ButtonControlTypeId,
        UIA_HyperlinkControlTypeId,
        UIA_CheckBoxControlTypeId,
        UIA_TabItemControlTypeId,
        UIA_RadioButtonControlTypeId,
        UIA_MenuItemControlTypeId,
        UIA_ListItemControlTypeId,
        UIA_TreeItemControlTypeId,
        UIA_HeaderItemControlTypeId,
        UIA_SplitButtonControlTypeId,
        UIA_ImageControlTypeId,
    ]
    .contains(&kind)
}

/// Whether an app says that something can't be used now. Windows says so about everything in an app that
/// says nothing.
fn is_grey(el: &IUIAutomationElement) -> bool {
    let told = unsafe { el.GetCurrentPropertyValueEx(UIA_IsEnabledPropertyId, true) };
    told.ok().and_then(|told| variant_bool(&told)) == Some(false)
}

/// Whether a box is ticked, a switch is on or one of several is chosen. `None` for everything else.
fn is_on(el: &IUIAutomationElement, kind: UIA_CONTROLTYPE_ID) -> Option<bool> {
    let property = if kind == UIA_RadioButtonControlTypeId { UIA_SelectionItemIsSelectedPropertyId } else { UIA_ToggleToggleStatePropertyId };
    let told = unsafe { el.GetCurrentPropertyValueEx(property, true) }.ok()?;
    if kind == UIA_RadioButtonControlTypeId {
        return variant_bool(&told);
    }
    let state = ToggleState(variant_i32(&told)?);
    // Some boxes are neither, such as one for a folder where only some of the files are chosen.
    [ToggleState_On, ToggleState_Off].contains(&state).then_some(state == ToggleState_On)
}

fn class_of(window: HWND) -> String {
    let mut class = [0u16; 64];
    let len = unsafe { GetClassNameW(window, &mut class) }.max(0) as usize;
    String::from_utf16_lossy(&class[..len])
}

/// A program whose pages tell their names only when someone asks, and a moment later.
fn is_browser(window: HWND) -> bool {
    let class = class_of(window);
    class.starts_with("Chrome_WidgetWin") || class == "MozillaWindowClass"
}

/// The window in front. The desktop with the made-up windows has none, so a test says.
fn in_front() -> HWND {
    #[cfg(test)]
    if let front @ 1.. = crate::made_up_tree::IN_FRONT.load(std::sync::atomic::Ordering::SeqCst) {
        return HWND(front as *mut _);
    }
    unsafe { GetForegroundWindow() }
}

/// The windows to look in: the one pointed at, then the other windows of the app
/// in front, such as an open menu, and the app itself.
fn windows_to_search(self_pid: u32, at: Option<POINT>) -> Vec<HWND> {
    windows_with(self_pid, at, in_front())
}

/// The same when the app in front is the one with this window.
fn windows_with(self_pid: u32, at: Option<POINT>, front: HWND) -> Vec<HWND> {
    unsafe extern "system" fn collect(window: HWND, list: LPARAM) -> BOOL {
        let list = &mut *(list.0 as *mut Vec<HWND>);
        if IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool() {
            list.push(window);
        }
        true.into()
    }
    let mut out: Vec<HWND> = Vec::new();
    unsafe {
        let pointed = at.map(|at| GetAncestor(WindowFromPoint(at), GA_ROOT));
        let app = owner_of(front);
        let mut all: Vec<HWND> = Vec::new();
        let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut Vec<HWND> as isize));
        let same_app = all.into_iter().filter(|w| app != 0 && owner_of(*w) == app).take(4);
        for window in pointed.into_iter().chain(same_app).chain([front]) {
            let pid = owner_of(window);
            if !window.0.is_null() && pid != 0 && pid != self_pid && !out.contains(&window) {
                out.push(window);
            }
        }
    }
    out
}

/// The rows in Windows' own list box, which older programs have, don't know how to get anywhere. But
/// there is a message that brings one of them to the top, and two others may stay above it.
fn scroll_list_box(list: HWND, row: &str) -> Option<()> {
    let mut class = [0u16; 16];
    let length = unsafe { RealGetWindowClassW(list, &mut class) } as usize;
    if !["ListBox", "ComboLBox"].contains(&String::from_utf16_lossy(&class[..length]).as_str()) {
        return None;
    }
    let ask = |message: u32, wparam: usize, lparam: isize| {
        let mut said = 0usize;
        let told = unsafe { SendMessageTimeoutW(list, message, WPARAM(wparam), LPARAM(lparam), SMTO_ABORTIFHUNG, 300, Some(&mut said)) };
        // Less than zero says that it couldn't.
        usize::try_from(said as i32).ok().filter(|_| told.0 != 0)
    };
    let name: Vec<u16> = row.encode_utf16().chain([0]).collect();
    let from_the_top = usize::MAX;
    let row = ask(LB_FINDSTRINGEXACT, from_the_top, name.as_ptr() as isize)?;
    // With two rows above it, if there is room for that.
    let mut r = RECT::default();
    let high = unsafe { GetClientRect(list, &mut r) }.map_or(0, |_| r.bottom as usize);
    let above = ask(LB_GETITEMHEIGHT, row, 0).filter(|each| *each > 0).map_or(0, |each| (high / each).saturating_sub(1).min(2));
    // It glides there, and may answer after that.
    let _ = ask(LB_SETTOPINDEX, row.saturating_sub(above), 0);
    Some(())
}

/// Further out than so many boxes around some words, it's the whole page.
const STEPS: usize = 10;

/// Words that are in more places than so many say nothing about where something is.
const MANY: usize = 12;

/// The part of the screen to read text in: around a place, or all of a window. What stands
/// beside something in a row may be far away in it, and then all of the row is read.
fn area_to_read(at: Option<POINT>, reach: f64, all_of_the_row: bool, window: HWND) -> Option<RECT> {
    let area = match at {
        Some(at) => {
            let (dx, dy) = (if all_of_the_row { 10_000 } else { reach as i32 + 60 }, (reach * 0.6) as i32 + 40);
            RECT { left: at.x - dx, top: at.y - dy, right: at.x + dx, bottom: at.y + dy }
        }
        None => {
            let mut r = RECT::default();
            unsafe { GetWindowRect(window, &mut r) }.ok()?;
            r
        }
    };
    both(&area, &screen_at(at.unwrap_or(middle(&area)))?)
}

fn screen_at(at: POINT) -> Option<RECT> {
    let mut screen = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut screen) }.as_bool().then_some(screen.rcMonitor)
}

/// The part that lies in both.
fn both(a: &RECT, b: &RECT) -> Option<RECT> {
    let r = RECT { left: a.left.max(b.left), top: a.top.max(b.top), right: a.right.min(b.right), bottom: a.bottom.min(b.bottom) };
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

/// What each window has told, and what it was asked.
type Answers = HashMap<(isize, String), Vec<(Named, IUIAutomationElement)>>;

/// Looks for things in the windows on the screen.
pub struct Finder {
    uia: IUIAutomation,
    reader: Reader,
    /// The reader has read something already.
    reads: Cell<bool>,
    /// The app is too slow to tell what is in it.
    only_read: Cell<bool>,
    /// Where the words are that tell which one is meant, and how unlike them the text there is.
    beside: RefCell<Vec<(RECT, f64)>>,
    /// What has been asked during this search, and what the window told. On a large page, each question takes a
    /// third of a second.
    told: RefCell<Answers>,
}

/// What someone looks for, and where they point.
struct Search<'a> {
    self_pid: u32,
    words: &'a str,
    /// What stands beside the one that is meant.
    beside: &'a str,
    at: Option<POINT>,
    /// What can be clicked at the place.
    here: Option<Named>,
    scale: f64,
    /// Pointed at closely, the nearest one is meant, however near the others are.
    exact: bool,
    drag: bool,
    /// What apps call a button with that picture on it.
    icons: &'static [&'static str],
    /// Where the words are that tell which one of several it is, and how unlike them the
    /// text there is.
    marks: Vec<(RECT, f64)>,
    /// The same things in the window.
    marked: Vec<IUIAutomationElement>,
    /// The boxes around each of them, as far up as anyone has asked, and the outermost of those.
    around: RefCell<HashMap<usize, (Vec<RECT>, IUIAutomationElement)>>,
    /// An app that is slow to tell isn't asked for longer than this about what lies around them.
    until: OnceCell<Instant>,
    /// And then only one beside those is meant.
    only_beside: bool,
}

impl Search<'_> {
    fn has_time(&self) -> bool {
        Instant::now() < *self.until.get_or_init(|| Instant::now() + Duration::from_millis(400))
    }

    /// Every window and every tab has a cross of its own, and the wrong one closes all that
    /// is in it. So a cross only counts right beside the place.
    fn is_another_cross(&self, t: &Named, window: HWND) -> bool {
        // The window's own is only meant by someone who points at it, and at nothing below it.
        let own = closes_the_window(t, window, self.scale);
        let at_another = own && self.here.as_ref().is_some_and(|here| !in_a_row(&here.rect, &t.rect));
        let room = if own { 20.0 } else { BESIDE };
        let beside = |at: POINT| !at_another && within(&t.rect, at.x, at.y, room * self.scale);
        self.icons.contains(&"stäng") && t.clickable() && (own || is_cross(t)) && !self.at.is_some_and(beside)
    }

    /// The same before anyone has looked at what stands beside it. That may tell which tab to
    /// close, but the window's own cross is only for someone who points at it.
    fn may_be_meant(&self, t: &Named, window: HWND) -> bool {
        !self.is_another_cross(t, window) || (!self.marks.is_empty() && !closes_the_window(t, window, self.scale))
    }

    /// “Ta bort Budget 2027”, for someone who says “trash can”.
    fn is_that_icon(&self, t: &Named) -> bool {
        self.icons.iter().any(|icon| goes_on(icon, &t.name))
    }

    /// The same for someone who says “Ta bort” and which one: each may be called what its row is.
    fn says_more(&self, t: &Named) -> bool {
        !self.beside.is_empty() && t.presses() && (goes_on(self.words, &t.name) || self.is_that_icon(t))
    }

    /// “Ta bort Karin Ek”, for someone who says “Ta bort” and “Karin Ek”, and how unlike it is.
    fn theirs(&self, t: &Named) -> Option<f64> {
        let words = self.icons.iter().chain([&self.words]).filter(|_| self.says_more(t));
        words.filter_map(|word| named_after(&t.name, word, self.beside)).min_by(f64::total_cmp)
    }

    fn is_theirs(&self, t: &Named) -> bool {
        self.theirs(t).is_some()
    }

    /// Whether something nearer than `thing` may be what is meant.
    fn has_one_nearer(&self, found: &[Named], thing: &Named, at: POINT) -> bool {
        let far = |t: &Named| away(&t.rect, at.x, at.y);
        let may_be = |t: &Named| self.says_more(t) || (t.clickable() && self.is_that_icon(t));
        far(thing) > 0.0 && found.iter().any(|t| far(t) < far(thing) && !overlaps(&t.rect, &thing.rect) && may_be(t))
    }
}

fn one_is(how: How, name: &str, r: RECT, p: POINT, menu: bool) -> Answer {
    let (width, height) = (r.right - r.left, r.bottom - r.top);
    let found = Found { how, name: name.to_string(), menu, row: false, grey: false, on: None, x: p.x, y: p.y, left: r.left, top: r.top, width, height };
    Answer { found: Some(found), ..Default::default() }
}

fn one_of(several: usize) -> Answer {
    Answer { several, ..Default::default() }
}

/// It's surely this one, but the AI points so far from it that it has to look first.
fn far_away(r: &RECT) -> Answer {
    let POINT { x, y } = middle(r);
    Answer { near: Some((x, y)), ..one_of(2) }
}

impl Finder {
    pub fn new(uia: IUIAutomation) -> Self {
        Self { uia, reader: Reader::new(), reads: Default::default(), only_read: Default::default(), beside: Default::default(), told: Default::default() }
    }

    /// Browsers and apps built on them tell what is on a page only after someone
    /// has asked, and a moment later. Ask early, so that the names are there when
    /// something is clicked.
    pub fn wake(&self, self_pid: u32) {
        // The first text takes the longest to read, so let that be a tiny one.
        if !self.reads.replace(true) {
            self.reader.read_screen(RECT { left: 0, top: 0, right: 64, bottom: 64 }, false);
        }
        let front = unsafe { GetForegroundWindow() };
        if !front.0.is_null() && owner_of(front) != self_pid && self.shows_a_page(front, None) {
            self.wake_window(front);
        }
    }

    /// Whether it's a browser, or an app with a page in it, such as Teams.
    fn shows_a_page(&self, window: HWND, at: Option<POINT>) -> bool {
        let inside = || unsafe {
            let el = at.map_or_else(|| self.uia.GetFocusedElement(), |at| self.uia.ElementFromPoint(at));
            el.and_then(|el| el.CurrentFrameworkId()).is_ok_and(|id| id == "Chrome")
        };
        is_browser(window) || inside()
    }

    /// Returns whether a page in the window tells what is on it.
    fn wake_window(&self, window: HWND) -> bool {
        unsafe extern "system" fn pages(child: HWND, list: LPARAM) -> BOOL {
            if class_of(child).starts_with("Chrome_RenderWidgetHostHWND") {
                (*(list.0 as *mut Vec<HWND>)).push(child);
            }
            true.into()
        }
        let mut inside: Vec<HWND> = Vec::new();
        unsafe {
            let _ = EnumChildWindows(window, Some(pages), LPARAM(&mut inside as *mut Vec<HWND> as isize));
            for page in &inside {
                // Chromium's own sign that someone wants to read its pages.
                let _ = SendMessageTimeoutW(*page, WM_GETOBJECT, WPARAM(0), LPARAM(1), SMTO_ABORTIFHUNG, 200, None);
            }
            let Ok(walker) = self.uia.RawViewWalker() else { return true };
            // Its name and place are what makes the page answer. Nothing is kept.
            let asked = |el: &IUIAutomationElement| {
                let _ = (el.CurrentName(), el.CurrentControlType(), el.CurrentIsOffscreen(), el.CurrentBoundingRectangle());
            };
            let mut awake = inside.is_empty();
            for page in inside {
                let Ok(host) = self.uia.ElementFromHandle(page) else { continue };
                asked(&host);
                let Ok(document) = walker.GetFirstChildElement(&host) else { continue };
                asked(&document);
                awake |= walker.GetFirstChildElement(&document).is_ok_and(|first| {
                    asked(&first);
                    true
                });
            }
            awake
        }
    }

    /// Where to click for what someone wants, and whether that can be clicked now.
    pub fn find(&self, self_pid: u32, wanted: &Wanted) -> Answer {
        /// An app that has needed longer than this is asked nothing more. Glide only waits 2.5 seconds.
        const MOST: Duration = Duration::from_millis(1500);
        let began = Instant::now();
        let mut answer = self.search(self_pid, wanted);
        let clicks = !(wanted.seen || wanted.scroll || wanted.drag || wanted.only_read) && began.elapsed() < MOST;
        if let Some(found) = answer.found.as_mut().filter(|_| clicks) {
            let at = POINT { x: found.x, y: found.y };
            // Nobody has asked a browser about that place before, when the words were only read.
            if found.how == How::Text {
                let _ = unsafe { self.uia.ElementFromPoint(at) };
                std::thread::sleep(KNOWS);
            }
            if let Some((el, thing)) = self.clicked_at(self_pid, at) {
                found.grey = is_grey(&el);
                found.on = is_on(&el, thing.kind);
            }
        }
        answer
    }

    /// The same, and where the words are that tell which one is meant.
    fn search(&self, self_pid: u32, wanted: &Wanted) -> Answer {
        self.beside.take();
        self.told.take();
        let began = Instant::now();
        let answer = self.find_it(self_pid, wanted);
        let is_sure = answer.near.is_none() && answer.found.as_ref().is_some_and(|found| matches!(found.how, How::Name | How::Text | How::Beside));
        let marks = self.beside.take();
        if is_sure || wanted.anywhere || marks.is_empty() {
            return answer;
        }
        let at = (wanted.x, wanted.y);
        // Unless they are level with what it points at, they may be in another list. Then nothing stands beside it as they do.
        let is_near = |mark: &RECT| {
            let one_row = marks.iter().all(|(r, _)| in_a_row(r, mark));
            let has_time = began.elapsed() < Duration::from_millis(900);
            one_row && has_time && self.has_a_name_like(self_pid, mark, at.1 - middle(mark).y, wanted.beside.trim())
        };
        let mark = where_they_stand(&marks, at, answer.near).filter(|(mark, is_level)| *is_level || answer.near.is_some() || is_near(mark));
        Answer { mark: mark.map(|(mark, is_level)| (middle(&mark).x, if is_level { at.1 } else { middle(&mark).y })), ..answer }
    }

    fn find_it(&self, self_pid: u32, wanted: &Wanted) -> Answer {
        if self_pid == 0 {
            return Answer::default();
        }
        let words = wanted.find.trim();
        let at = (!wanted.anywhere).then_some(POINT { x: wanted.x, y: wanted.y });
        let began = Instant::now();
        self.only_read.set(wanted.only_read);
        if wanted.only_read && !self.reader.can_read() {
            return Answer { blind: true, ..Default::default() };
        }
        let page = windows_with(self_pid, wanted.first(), wanted.in_use()).into_iter().next().filter(|w| self.shows_a_page(*w, at));
        while let Some(page) = page.filter(|_| !wanted.only_read) {
            if self.wake_window(page) || began.elapsed() > Duration::from_millis(600) {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        if let (Some(_), Some(at)) = (page, at) {
            let _ = unsafe { self.uia.ElementFromPoint(at) };
            std::thread::sleep(KNOWS);
        }
        if let Some(at) = at.filter(|_| wanted.seen) {
            return self.can_be_seen(self_pid, wanted, words, at);
        }
        if wanted.scroll {
            return self.scroll_to(self_pid, wanted, words, at, began);
        }
        if wanted.alone {
            return self.the_only_one(self_pid, words, wanted.in_use(), wanted.scale).unwrap_or_default();
        }
        let beside = wanted.beside.trim();
        let answer = if !wanted.exact || beside.is_empty() {
            self.look(self_pid, wanted, words, beside, false, at)
        } else {
            // Which row it is can be read, and that is surer than any place. If nobody can tell,
            // it's where the AI points after a closer look.
            let told = self.look(self_pid, wanted, words, beside, true, at);
            match told.near.is_some() || told.found.as_ref().is_some_and(|f| f.how == How::Name) {
                true => told,
                false => self.look(self_pid, wanted, words, "", false, at),
            }
        };
        let Some(at) = at.filter(|_| !words.is_empty() && !wanted.drag && !wanted.only_read) else { return answer };
        // The words are at the place itself.
        let is_there = |found: &Found| holds(&RECT { left: found.left, top: found.top, right: found.left + found.width, bottom: found.top + found.height }, at.x, at.y);
        let has_no_name = |found: &Found| found.how == How::Other && has_no_words(&found.name);
        if answer.near.is_none() && answer.found.as_ref().is_some_and(|found| found.how == How::Name && is_there(found)) {
            return answer;
        }
        // A busy app only gets a few questions. What it takes for one tells how many there is time for.
        let has_time = |most: u64| {
            let asked = Instant::now();
            let _ = unsafe { self.uia.ElementFromPoint(at) };
            began.elapsed() + 10 * asked.elapsed() < Duration::from_millis(most)
        };
        let theirs = if has_time(1400) { self.whose_picture(self_pid, wanted, words, at) } else { None };
        if theirs.as_ref().is_some_and(|theirs| theirs.found.is_some()) {
            return theirs.unwrap_or_default();
        }
        // Something else may have those words, or be sure where it is.
        let nobody_knows = answer.near.is_none() && answer.found.as_ref().map_or(answer.several == 0 || beside.is_empty(), has_no_name);
        let mut near = answer.near.or(theirs.filter(|_| nobody_knows).and_then(|theirs| theirs.near));
        // It may have taken one row for another. But only the AI can know that, so it gets to look once more.
        let clicked = answer.found.as_ref().filter(|found| found.how != How::Name).map(|found| POINT { x: found.x, y: found.y });
        if let Some(clicked) = clicked.filter(|_| near.is_none() && !beside.is_empty() && has_time(1800)) {
            near = self.same_on_their_row(self_pid, beside, clicked, wanted.scale).map(|at| (at.x, at.y));
        }
        Answer { near, ..answer }
    }

    /// What has these words as its whole name, if that can't be anything else. A “Spara” isn't it when there is a
    /// “Spara som” as well, since that may be what someone is about to say.
    fn the_only_one(&self, self_pid: u32, words: &str, front: HWND, scale: f64) -> Option<Answer> {
        /// So many have the word in their name that Windows may have left some out.
        const TOO_MANY: usize = 200;
        /// The same name, only written in another way or with “knappen” after it.
        const THAT_NAME: f64 = 0.03;
        let word = telling_word(words)?;
        let (mut things, mut elements) = (Vec::new(), Vec::new());
        for window in windows_with(self_pid, None, front) {
            // One that doesn't tell may have another one.
            if !self.collect(window, &[&word], &mut things, &mut elements) {
                return None;
            }
        }
        let called = |t: &Named| unlike(words, &t.name).is_some_and(|u| u <= THAT_NAME);
        let plain_words = plain(words);
        let core = without_kind(&plain_words);
        let more = |t: &Named| t.clickable() && !called(t) && (goes_on(words, &t.name) || goes_on(core, &t.name));
        if things.len() >= TOO_MANY || things.iter().any(more) {
            return None;
        }
        let those: Vec<usize> = (0..things.len()).filter(|i| things[*i].clickable() && called(&things[*i])).collect();
        let rects: Vec<RECT> = those.iter().map(|i| things[*i].rect).collect();
        let Pick::One(one) = only(&rects) else { return None };
        let (thing, (el, window)) = (&things[those[one]], &elements[those[one]]);
        // A field has its name beside it, and a box may be ticked already.
        if thing.field() || thing.ticks() || is_cross(thing) || closes_the_window(thing, *window, scale) {
            return None;
        }
        let at = self.place_on(el, &thing.rect, *window, self_pid, Instant::now() + Duration::from_millis(300))?;
        Some(one_is(How::Name, &thing.name, thing.rect, at, thing.in_a_menu()))
    }

    /// A button with only a picture on it may have no name at all. Then the place tells which picture is meant, and the
    /// words beside it tell whether it's on the right row or card. When both say the same, that is enough. If it's surely
    /// a row off, `near` is the same picture on the right one. Glide never takes that one by itself: a row may have two
    /// pictures, and the words may be about both.
    fn whose_picture(&self, self_pid: u32, wanted: &Wanted, words: &str, at: POINT) -> Option<Answer> {
        /// A picture that is smaller than this is easy to miss.
        const SMALL: f64 = 20.0;
        let here = self.here(self_pid, at).filter(|here| here.presses() && has_no_words(&here.name))?;
        let r = here.rect;
        let (wide, high) = (r.right - r.left, r.bottom - r.top);
        let windows = windows_to_search(self_pid, wanted.first());
        let search = |beside, (marks, marked)| Search {
            self_pid, words, beside, at: Some(at), here: None, scale: wanted.scale, exact: false, drag: false, icons: &[], marks, marked,
            around: Default::default(), until: Default::default(), only_beside: true,
        };
        // Both may be in the words, as in “papperskorg Budget 2027”.
        let both = if wanted.beside.trim().is_empty() { Some(self.in_two(&windows, &search("", Default::default()))?) } else { None };
        if let Some((what, _)) = &both {
            let mut things = Vec::new();
            self.ask_once(*windows.first()?, &[&telling_word(what)?], &mut things, &mut Vec::new());
            if things.iter().any(|t| t.presses() && unlike(what, &t.name).is_some_and(|u| u <= SAME)) {
                return None;
            }
        }
        let beside = both.as_ref().map_or(wanted.beside.trim(), |(_, beside)| beside);
        let search = search(beside, self.marks(&windows, beside).filter(|(marks, _)| !marks.is_empty())?);
        // The same picture on other rows has the same size.
        let same = |a: i32, b: i32| (a - b).abs() <= A_LITTLE;
        let alike = |t: &Named| has_no_words(&t.name) && same(t.rect.right - t.rect.left, wide) && same(t.rect.bottom - t.rect.top, high);
        let shown = self.shown(&windows, &[here.kind]).into_iter().filter(|(t, ..)| alike(t));
        let (things, elements): (Vec<Named>, Vec<_>) = shown.map(|(t, el, window)| (t, (el, window))).unzip();
        let all: Vec<usize> = (0..things.len()).collect();
        if let Told::One(i) = self.told(&all, &things, &elements, &search) {
            if things[i].rect == r && !self.has_the_words_beside_it(&windows, &r, &search) {
                // It may point a little beside the one that it means, and then that is the next one.
                let on_it = 4 * (at.x - middle(&r).x).abs() <= wide && 4 * (at.y - middle(&r).y).abs() <= high && wide.min(high) as f64 >= SMALL * wanted.scale;
                // And the same name may be on another row, or in a menu that is level with this one.
                let one_row = where_they_stand(&search.marks, (at.x, at.y), None).is_some();
                let (el, window) = &elements[i];
                let place = off_the_edge(&r, at, wanted.scale);
                let is_sure = (wanted.exact || on_it) && one_row && self.stand_together(i, &things, &search);
                return (is_sure && self.surely_reached(el, *window, place, self_pid)).then(|| one_is(How::Beside, "", r, place, false));
            }
        }
        // Many pages don't tell that they have rows. But a list has the same picture at even distances.
        let mark = self.mark_on_another_row(at)?;
        let mut tops: Vec<i32> = things.iter().map(|t| t.rect).filter(|t| same(t.left, r.left)).map(|t| t.top).collect();
        tops.sort_unstable();
        tops.dedup();
        let i = things.iter().position(|t| same(t.rect.left, r.left) && in_a_row(&mark, &t.rect))?;
        let theirs = things[i].rect;
        // The name may be in another list beside this one.
        let in_one_list = || self.stand_together(i, &things, &search) && self.may_be_in_one_list(&mark, &theirs);
        let is_a_row_off = in_even_rows(&tops, r.top, theirs.top) && in_one_list() && self.has_a_name_like(search.self_pid, &mark, r.top - theirs.top, beside);
        (is_a_row_off && self.is_same_picture((&here, middle(&r)), (&things[i], middle(&theirs)), wide, high)).then(|| far_away(&theirs))
    }

    /// Whether something with the words stands on the row of a picture without a name. That is what someone means who says them,
    /// unless it's in a menu beside the list.
    fn has_the_words_beside_it(&self, windows: &[HWND], picture: &RECT, search: &Search) -> bool {
        let (icons, mut things, mut elements) = (icon_names(search.words), Vec::new(), Vec::new());
        for window in windows {
            if let Some(telling) = telling_word(search.words) {
                self.ask_once(*window, &[&telling], &mut things, &mut elements);
            }
            if !icons.is_empty() {
                self.ask_once(*window, icons, &mut things, &mut elements);
            }
        }
        let has_them = |t: &Named| t.clickable() && (unlike(search.words, &t.name).is_some_and(|u| u <= SAME) || icons.contains(&plain(&t.name).as_str()));
        let level: Vec<RECT> = things.iter().filter(|t| has_them(t)).map(|t| t.rect).filter(|r| in_a_row(r, picture)).collect();
        if level.is_empty() {
            return false;
        }
        let at = middle(picture);
        let rows = self.rows_around(at);
        let mark = search.marks.iter().filter(|(_, unlike)| *unlike <= SAME).map(|(r, _)| middle(r).x).min_by_key(|x| (x - at.x).abs());
        level.iter().map(middle).any(|it| {
            let its = self.rows_around(it);
            match its.is_empty() && rows.is_empty() {
                // On a page that doesn't tell about its rows, a menu is on the other side of the name.
                true => mark.is_none_or(|mark| (it.x < mark) == (at.x < mark)),
                false => its.iter().any(|row| holds(row, at.x, at.y)),
            }
        })
    }

    /// Whether nothing says that some words and a thing level with them are in two lists beside each other.
    fn may_be_in_one_list(&self, words: &RECT, it: &RECT) -> bool {
        let is_with = |one: &RECT, other: &RECT| {
            let (rows, other) = (self.rows_around(middle(one)), middle(other));
            rows.is_empty() || rows.iter().any(|row| holds(row, other.x, other.y))
        };
        is_with(words, it) && is_with(it, words)
    }

    /// Whether two things in a list are the same button on two rows, such as a bin on each. A pen on the next line isn't.
    fn is_same_picture(&self, (one, at): (&Named, POINT), (other, there): (&Named, POINT), wide: i32, high: i32) -> bool {
        /// Nothing larger than this is only a picture.
        const LARGE: (i32, i32) = (96, 64);
        // A sign in a font with pictures tells which one it is, and so does a name.
        let nameless = has_no_words(&one.name) && has_no_words(&other.name);
        match one.name == other.name {
            true if !nameless => true,
            false if nameless => false,
            _ => self.reader.look_alike(at, there, wide.min(LARGE.0), high.min(LARGE.1)),
        }
    }

    /// Whether nothing speaks against that a picture is about the words beside it. Cards in a row have one each, so with a gap
    /// between two of them, another name may stand there. One before the words, or a little to the side below them, may be the
    /// last thing on the card before, unless the app tells that this is a row or a card.
    fn stand_together(&self, one: usize, things: &[Named], search: &Search) -> bool {
        let (r, rects) = (&things[one].rect, things.iter().map(|t| t.rect).collect::<Vec<_>>());
        let least = search.marks.iter().map(|(_, unlike)| *unlike).fold(f64::MAX, f64::min);
        let those = || (0..search.marks.len()).filter(|m| search.marks[*m].1 <= least.max(SAME));
        let Some(m) = those().find(|m| in_a_row(&search.marks[*m].0, r)) else {
            let is_below = |mark: &RECT| mark.left < r.right && r.left < mark.right;
            return those().any(|m| is_below(&search.marks[m].0) || self.in_their_box(search, m, &rects).contains(&one));
        };
        let mark = middle(&search.marks[m].0);
        // When a page tells where a card ends, only what is on it counts.
        let its = Some(self.in_their_box(search, m, &rects)).filter(|its| its.contains(&one)).unwrap_or_else(|| (0..rects.len()).collect());
        let is_after = |r: &RECT| middle(r).x > mark.x;
        let level = its.iter().map(|i| &rects[*i]).filter(|other| in_a_row(other, r));
        let (mut beside_it, others): (Vec<&RECT>, Vec<&RECT>) = level.partition(|other| is_after(other) == is_after(r));
        beside_it.sort_by_key(|r| r.left);
        let is_a_row = || self.rows_around(mark).iter().any(|row| holds(row, middle(r).x, middle(r).y));
        beside_it.windows(2).all(|two| two[1].left - two[0].right <= 2 * (r.right - r.left)) && (others.is_empty() || is_a_row())
    }

    /// The words that tell which one it is, on the nearest row that has them, when that isn't the one at a place.
    fn mark_on_another_row(&self, at: POINT) -> Option<RECT> {
        let all = self.beside.borrow();
        let marks: Vec<RECT> = all.iter().filter(|(_, unlike)| *unlike <= SAME).map(|(r, _)| *r).collect();
        let far = |mark: &&RECT| (middle(mark).y - at.y).abs();
        let nearest = marks.iter().min_by_key(far)?;
        // Two rows may have that name, and “Karin Ek (vikarie)” where it points may be her.
        let another = |mark: &RECT| !in_a_row(mark, nearest) && 2 * far(&mark) < 3 * far(&nearest);
        if marks.iter().any(another) || all.iter().any(|(mark, _)| (mark.top..mark.bottom).contains(&at.y)) {
            return None;
        }
        marks.iter().filter(|mark| in_a_row(mark, nearest)).min_by_key(|mark| size(mark)).copied()
    }

    /// Whether another name stands just as far down as this, in the same place on its row. An order without a name belongs to
    /// the customer above it, and “Karin Ek (du)” may be her, too.
    fn has_a_name_like(&self, self_pid: u32, mark: &RECT, down: i32, beside: &str) -> bool {
        let same = |a: i32, b: i32| (a - b).abs() <= A_LITTLE;
        // An app that is too slow to tell isn't asked. Then it's what can be read there.
        if self.only_read.get() {
            let there = RECT { top: mark.top + down, bottom: mark.bottom + down, ..*mark };
            let high = mark.bottom - mark.top;
            // A long name may go on far to the right.
            let area = RECT { left: there.left - 2 * high, top: there.top - high, right: there.right + 20 * high, bottom: there.bottom + high };
            return self.reader.read_screen(area, true).iter().any(|line| {
                let Some(first) = line.first() else { return false };
                let own = line.iter().map(|word| word.text.as_str()).collect::<Vec<_>>().join(" ");
                // No two letters begin just as far to the left.
                let begins_there = 4 * (first.rect.left - there.left).abs() <= high && in_a_row(&first.rect, &there);
                begins_there && !has_no_words(&own) && !says_all_of(&own, beside)
            });
        }
        self.very_thing_at(self_pid, POINT { x: mark.left + 6, y: middle(mark).y + down }).is_some_and(|own| {
            let is_another = !has_no_words(&own.name) && !says_all_of(&own.name, beside);
            is_another && same(own.rect.left, mark.left) && same(own.rect.bottom - own.rect.top, mark.bottom - mark.top)
        })
    }

    /// The same place on the row that has those words, when the AI points at another row in the same list.
    fn same_on_their_row(&self, self_pid: u32, beside: &str, at: POINT, scale: f64) -> Option<POINT> {
        /// About as large as a picture on a button.
        const PICTURE: f64 = 28.0;
        let mark = self.mark_on_another_row(at)?;
        let its = self.rows_around(at).last().copied()?;
        let one = self.very_thing_at(self_pid, at)?;
        // The title of a column is about all that is below it. A row may be called what is written on it.
        if mark.left < one.rect.right && one.rect.left < mark.right && mark.right - mark.left < (its.right - its.left) / 2 {
            return None;
        }
        // And a name in a cell that is as high as three rows is for all of them.
        let around = self.rows_around(middle(&mark));
        let row = around.last().copied().filter(|_| !around.iter().any(|r| in_a_row(r, &its)))?;
        let same = |a: i32, b: i32| (a - b).abs() <= A_LITTLE;
        let alike = |a: &RECT, b: &RECT| same(a.left, b.left) && same(a.right, b.right) && same(a.bottom - a.top, b.bottom - b.top);
        let down = row.top - its.top;
        if overlaps(&mark, &its) || !alike(&its, &row) || !self.has_a_name_like(self_pid, &mark, -down, beside) {
            return None;
        }
        // The name of a day in the same list has nothing like it there.
        let there = POINT { x: at.x, y: at.y + down };
        let other = self.very_thing_at(self_pid, there)?;
        let picture = (PICTURE * scale) as i32;
        let is_the_same = one.kind == other.kind && one.rect != its && alike(&one.rect, &other.rect);
        (is_the_same && self.is_same_picture((&one, at), (&other, there), picture, picture)).then_some(there)
    }

    /// The innermost thing at a place, excluding Glide's own windows and password fields.
    fn very_thing_at(&self, self_pid: u32, at: POINT) -> Option<Named> {
        unsafe {
            let root = GetAncestor(WindowFromPoint(at), GA_ROOT);
            if root.0.is_null() || owner_of(root) == self_pid {
                return None;
            }
            // A browser only guesses at first.
            let _ = self.uia.ElementFromPoint(at);
            std::thread::sleep(KNOWS);
            let el = self.uia.ElementFromPoint(at).ok()?;
            if el.CurrentProcessId().ok().is_none_or(|p| p <= 0 || p == self_pid as i32) {
                return None;
            }
            if el.CurrentIsPassword().map(|p| p.as_bool()).unwrap_or(true) {
                return None;
            }
            let name = el.CurrentName().map(|name| name.to_string()).unwrap_or_default();
            Some(Named { name, kind: el.CurrentControlType().ok()?, rect: el.CurrentBoundingRectangle().ok()? })
        }
    }

    fn look(&self, self_pid: u32, wanted: &Wanted, words: &str, beside: &str, only_beside: bool, at: Option<POINT>) -> Answer {
        let windows = windows_to_search(self_pid, wanted.first());
        let beside = if words.is_empty() { "" } else { beside };
        let marks = if beside.is_empty() { Some(Default::default()) } else { self.marks(&windows, beside) };
        // Nobody can tell which one it is in an app that is too slow to say what is in it.
        let Some((marks, marked)) = marks else { return one_of(2) };
        if only_beside && marks.is_empty() {
            return Answer::default();
        }
        let here = at.and_then(|at| self.here(self_pid, at));
        let icons = icon_names(words);
        let search = Search { self_pid, words, beside, at, here, scale: wanted.scale, exact: wanted.exact, drag: wanted.drag, icons, marks, marked, around: Default::default(), until: Default::default(), only_beside };
        let alike = search.here.as_ref().and_then(|here| unlike(words, &here.name));
        let there = |how: How| {
            let (here, at) = search.here.as_ref().zip(at)?;
            let place = self.handle(&search, &here.rect).unwrap_or(off_the_edge(&here.rect, at, wanted.scale));
            Some(one_is(how, &here.name, here.rect, place, here.in_a_menu()))
        };
        // The words on a field are often only what stands in it or beside it.
        let a_field = search.here.as_ref().is_some_and(|here| here.field() && (alike.is_some() || here.name.trim().is_empty()));
        // A slow app doesn't tell whose the one at the place is. That has to be read.
        let is_theirs = beside.is_empty() || !wanted.only_read;
        if let Some(here) = search.here.as_ref().filter(|_| search.marks.is_empty() && is_theirs) {
            let how = match alike {
                // A link in it may have the same name.
                Some(unlike) if unlike <= SAME && here.is_a_row() => None,
                // After a closer look, the thing is where the AI points.
                Some(unlike) if unlike <= EXACT || (wanted.exact && unlike <= SAME) => Some(How::Name),
                Some(unlike) if wanted.exact && unlike <= ALMOST => Some(How::Like),
                // “Redigera Karin Ek”, right at a button that says “Redigera”.
                _ if wanted.exact && here.presses() && self::beside(words, &here.name).is_some() => Some(How::Name),
                _ if words.is_empty() || (wanted.exact && a_field) => Some(How::Here),
                // “Inställningar”, for someone who says “gear icon”.
                _ if icons.contains(&plain(&here.name).as_str()) => Some(How::Name),
                _ => None,
            };
            if let Some(answer) = how.and_then(there) {
                return answer;
            }
        }
        let mut things: Vec<Named> = Vec::new();
        let mut elements: Vec<(IUIAutomationElement, HWND)> = Vec::new();
        if !words.is_empty() {
            let telling = telling_word(words).unwrap_or_else(|| words.to_string());
            let beside_them = !search.marks.is_empty();
            let mut told = true;
            for window in &windows {
                told &= self.ask_once(*window, &[&telling], &mut things, &mut elements);
                if !with_whole_name(&things, words, false, SAME).is_empty() {
                    break;
                }
            }
            if beside_them && !told && things.is_empty() {
                return one_of(2);
            }
            // Something with the whole name. “Kopiera länk” comes before “Kopiera”, also
            // when the AI points at that one.
            let named = |things: &[Named], elements: &[(IUIAutomationElement, HWND)], most: f64| {
                let mut named = with_whole_name(things, words, search.here.is_none() || beside_them, most);
                named.retain(|i| search.may_be_meant(&things[*i], elements[*i].1));
                named
            };
            // One of several with the same name is known by its row.
            let by_its_row = beside_them && alike.is_some_and(|u| u <= SAME);
            if a_field && !only_beside && !by_its_row {
                // Unless something else that can be clicked has the very name. A field with a
                // name of its own is surely meant when that isn't a button right beside it.
                let is_it = |here: &Named, t: &Named| {
                    let beside = t.presses() && in_a_row(&here.rect, &t.rect);
                    t.clickable() && !t.field() && (beside || alike.is_none()) && unlike(words, &t.name).is_some_and(|u| u <= SAME)
                };
                let near = |t: &Named| at.is_some_and(|at| within(&t.rect, at.x, at.y, wanted.reach));
                let another = search.here.as_ref().is_some_and(|here| things.iter().any(|t| near(t) && is_it(here, t)));
                // Or the AI points at the row above or below the one it means.
                let level = |r: &RECT| at.is_some_and(|at| gap(r, at.x, at.y).1 <= BESIDE * wanted.scale);
                let its_row = |r: &RECT| search.here.as_ref().is_some_and(|here| in_a_row(r, &here.rect));
                let row_off = search.marks.iter().any(|(r, _)| level(r)) && !search.marks.iter().any(|(r, _)| its_row(r));
                return if another || row_off { one_of(2) } else { there(How::Here).unwrap_or_default() };
            }
            if let Some(answer) = self.box_to_tick(&windows, &things, &search, wanted.reach) {
                return answer;
            }
            // A slow app only tells about a box that the AI points right at.
            if wanted.only_read && !wanted.exact && about_a_box(words).is_some() && !search.here.as_ref().is_some_and(Named::ticks) {
                return one_of(2);
            }
            // “Ta bort Karin Ek”, or “Ta bort 1042” on her row, comes before the button that
            // is for all that are chosen.
            let which = |things: &[Named], elements: &[(IUIAutomationElement, HWND)], fits: &dyn Fn(&Named) -> bool| -> Vec<usize> {
                (0..things.len()).filter(|i| things[*i].clickable() && search.may_be_meant(&things[*i], elements[*i].1) && fits(&things[*i])).collect()
            };
            let by_more = |things: &[Named], elements: &[(IUIAutomationElement, HWND)], just_that: &dyn Fn(&Named) -> bool| -> Option<Answer> {
                if !things.iter().any(|t| search.says_more(t)) {
                    return None;
                }
                let told = |fits: &dyn Fn(&Named) -> bool| self.told(&which(things, elements, fits), things, elements, &search);
                // “Redigera bild” may stand nearer to her name than “Redigera” does. But when it's on
                // every row, on the same one or alone, it says nothing about whose it is.
                let (just, only_more) = match told(just_that) {
                    Told::One(n) => (Some(&things[n]), false),
                    Told::Perhaps => (None, false),
                    Told::Nothing => (None, true),
                };
                let on_another = |t: &Named| things.iter().any(|other| other.name == t.name && !overlaps(&other.rect, &t.rect));
                let alone = things.iter().filter(|t| search.says_more(t) && !on_another(t)).count() < 2;
                let on_the_same = |t: &Named| just.is_some_and(|just| in_a_row(&just.rect, &t.rect));
                let for_something_else = |t: &Named| !only_more && !search.is_theirs(t) && (alone || on_another(t) || on_the_same(t));
                // Unless the AI points right at it. It only sees a picture there, and may say “Kopiera”
                // about “Kopiera länk”.
                let is_there = |t: &Named| at.is_some_and(|at| holds(&t.rect, at.x, at.y));
                let it_only = |t: &Named| is_there(t) && search.says_more(t) && for_something_else(t) && !things.iter().any(|t| is_there(t) && just_that(t));
                if let Some(at_it) = which(things, elements, &it_only).into_iter().next() {
                    return if wanted.exact { self.end_on(vec![at_it], true, true, things, elements, &search, wanted.reach) } else { Some(one_of(2)) };
                }
                match told(&|t| just_that(t) || (search.says_more(t) && !for_something_else(t))) {
                    Told::One(n) => {
                        let far = |t: &Named| at.map_or(0.0, |at| away(&t.rect, at.x, at.y));
                        if !search.is_theirs(&things[n]) && just.is_some_and(|just| far(just) < far(&things[n])) {
                            return (!wanted.exact).then(|| one_of(2));
                        }
                        self.end_on(vec![n], true, true, things, elements, &search, wanted.reach)
                    }
                    Told::Perhaps if !wanted.exact => Some(one_of(2)),
                    _ => None,
                }
            };
            if let Some(answer) = by_more(&things, &elements, &|t| unlike(words, &t.name).is_some_and(|u| u <= SAME)) {
                return answer;
            }
            for most in [EXACT, SAME] {
                if let Some(answer) = there(How::Name).filter(|_| most == SAME && is_theirs && !only_beside && alike.is_some_and(|u| u <= SAME)) {
                    return answer;
                }
                let whole = named(&things, &elements, most);
                let texts = if beside_them { Vec::new() } else { words_there(&things, &whole, &search, most) };
                // A heading has the same words as the link to its page.
                let near = |i: &usize| at.is_some_and(|at| within(&things[*i].rect, at.x, at.y, wanted.reach));
                let not_at_it = |i: &usize| at.is_some_and(|at| away(&things[*i].rect, at.x, at.y) > AS_NEAR * wanted.scale);
                if !wanted.exact && !texts.is_empty() && texts.iter().all(not_at_it) && whole.iter().any(near) {
                    return one_of(2);
                }
                for (which, reach) in [(texts, BESIDE * wanted.scale), (whole, wanted.reach)] {
                    if let Some(answer) = self.choose(which, &things, &elements, &search, reach) {
                        return answer;
                    }
                }
            }
            // The AI may have a word of its own for an icon. When it points at
            // something, the same word further away is something else. But when only what can be read
            // counts, it may well be what the next row is called.
            let points_at_it = !beside_them && search.here.as_ref().is_some_and(|here| !wanted.only_read || !here.is_a_row());
            let close = if points_at_it { wanted.reach.min(CLOSE * wanted.scale) } else { wanted.reach };
            // Without a place, nobody can tell whether the only such icon is the right one.
            if let Some(at) = at.filter(|_| !icons.is_empty() && named(&things, &elements, SAME).is_empty()) {
                // “Kalender” may be written right there, and then nobody means a picture of one.
                let a_word = words.chars().filter(|c| c.is_alphanumeric()).count() >= 3;
                let written = if beside.is_empty() && a_word { self.read(&windows, &search, BESIDE * wanted.scale, BESIDE * wanted.scale) } else { None };
                if let Some(answer) = written.filter(|read| read.found.as_ref().is_some_and(|found| found.how == How::Text)) {
                    return answer;
                }
                // Then something with a usual name for that icon.
                for window in &windows {
                    self.ask_once(*window, icons, &mut things, &mut elements);
                }
                // A heart may be called “Spara”. But a button with that word on it, beside a heart
                // that is called something else, isn't the heart.
                let at_it = |t: &Named| search.here.as_ref().is_some_and(|here| here.rect == t.rect);
                let only_the_word = |t: &Named| ["spara", "save"].contains(&plain(&t.name).as_str()) && !is_as_high_as_wide(&t.rect) && !at_it(t);
                let is_usual = |t: &Named| icons.contains(&plain(&t.name).as_str()) && !only_the_word(t);
                if let Some(answer) = by_more(&things, &elements, &is_usual) {
                    return answer;
                }
                if let Some(answer) = self.choose(which(&things, &elements, &is_usual), &things, &elements, &search, close) {
                    return answer;
                }
                if only_beside {
                    return Answer::default();
                }
                // Or one whose name says more, right beside the place.
                let more = which(&things, &elements, &|t| search.is_that_icon(t));
                match nearest(&more.iter().map(|i| things[*i].rect).collect::<Vec<_>>(), at.x, at.y, BESIDE * wanted.scale, wanted.scale) {
                    Pick::One(n) => {
                        let (thing, (el, window)) = (&things[more[n]], &elements[more[n]]);
                        if let Some(place) = self.place_on(el, &thing.rect, *window, self_pid, Instant::now() + 3 * KNOWS) {
                            return one_is(How::Like, &thing.name, thing.rect, place, thing.in_a_menu());
                        }
                    }
                    Pick::Several(n) => return one_of(n),
                    Pick::None | Pick::Elsewhere(_) => {}
                }
            }
            if only_beside {
                return Answer::default();
            }
            // “Redigera Karin Ek”, where every row has a button that says “Redigera”.
            let two = self.in_two(&windows, &search).map(|(words, beside)| self.look(self_pid, wanted, &words, &beside, true, at));
            if two.as_ref().is_some_and(|two| two.found.is_some()) {
                return two.unwrap_or_default();
            }
            // It's only a guess that the words are about two things. All of them may stand where
            // the AI points, or there is a picture without a name.
            let two = two.filter(|two| two.several > 0);
            let read = self.read(&windows, &search, wanted.reach, close);
            if let Some(answer) = read.filter(|read| two.is_none() || read.found.as_ref().is_some_and(|found| found.how == How::Text)) {
                return answer;
            }
            if let Some(two) = two {
                let a_picture = search.here.as_ref().is_some_and(|here| here.name.trim().is_empty());
                return if a_picture { one_of(2) } else { two };
            }
        }
        let Some(at) = at else { return Answer::default() };
        // Nothing has the whole name. Then something with a name like it, and last
        // whatever can be clicked at the place.
        let almost = alike.is_some_and(|unlike| unlike <= ALMOST);
        if !almost {
            let like = with_name_like(&things, words, at.x, at.y, wanted.scale);
            if let Some(i) = like.filter(|i| !search.is_another_cross(&things[*i], elements[*i].1)) {
                let until = Instant::now() + 3 * KNOWS;
                if let Some(place) = self.place_on(&elements[i].0, &things[i].rect, elements[i].1, self_pid, until) {
                    return one_is(How::Like, &things[i].name, things[i].rect, place, things[i].in_a_menu());
                }
            }
        }
        let mut last = there(if almost { How::Like } else { How::Other }).unwrap_or_default();
        if let Some(found) = last.found.as_mut().filter(|found| found.how == How::Other) {
            found.row = search.here.as_ref().is_some_and(|here| self.is_in_a_list(here, at));
        }
        last
    }

    /// Whether this is one of several in a list: a row, or a link in one.
    fn is_in_a_list(&self, here: &Named, at: POINT) -> bool {
        here.is_a_row() || (here.kind == UIA_HyperlinkControlTypeId && self.row_around(at).is_some())
    }

    /// Where the row is that the thing at a place is in.
    fn row_around(&self, at: POINT) -> Option<RECT> {
        self.rows_around(at).first().copied()
    }

    /// The same, or the cell in it, and what that is in: the row, and an open folder around it.
    fn rows_around(&self, at: POINT) -> Vec<RECT> {
        let mut rows = Vec::new();
        let mut look = || unsafe {
            let walker = self.uia.ControlViewWalker().ok()?;
            let mut el = self.uia.ElementFromPoint(at).ok()?;
            let mut left = 4;
            for _ in 0..32 {
                if left == 0 {
                    break;
                }
                match is_row(el.CurrentControlType().ok()?) {
                    true => rows.push(el.CurrentBoundingRectangle().ok()?),
                    false if rows.is_empty() => left -= 1,
                    false => return None,
                }
                el = walker.GetParentElement(&el).ok()?;
            }
            None::<()>
        };
        look();
        rows
    }

    /// Where some words stand in the first window that has them, and the things there. `None`
    /// when a window is too slow to tell.
    #[allow(clippy::type_complexity)]
    fn marks(&self, windows: &[HWND], words: &str) -> Option<(Vec<(RECT, f64)>, Vec<IUIAutomationElement>)> {
        /// In the middle of a longer text, such as “Nytt från Luleå” for “Luleå”.
        const IN_A_TEXT: f64 = 0.5;
        let Some(telling) = telling_word(words).filter(|_| !self.only_read.get()) else { return Some(Default::default()) };
        // “Faktura” isn't “Faktura 1024”.
        let numbers = numbers_in(words);
        let is_it = |name: &str| unlike(words, name).filter(|u| *u <= IN_A_TEXT && numbers.iter().all(|n| numbers_in(name).contains(n)));
        let mut told = true;
        for window in windows {
            let (mut things, mut elements) = (Vec::new(), Vec::new());
            told &= self.ask_once(*window, &[&telling], &mut things, &mut elements);
            let marks = things.iter().zip(elements).filter_map(|(t, (el, _))| Some(((t.rect, is_it(&t.name)?), el)));
            let (marks, marked): (Vec<_>, Vec<_>) = marks.unzip();
            if !marks.is_empty() {
                self.beside.replace(marks.clone());
                return Some((marks, marked));
            }
        }
        told.then(Default::default)
    }

    /// Which of these lie in the smallest box around some words that has any of them, such as
    /// their row, their card or their part of the page. Empty when that says nothing.
    fn in_their_box(&self, search: &Search, mark: usize, rects: &[RECT]) -> Vec<usize> {
        let mut around = search.around.borrow_mut();
        let (boxes, last) = around.entry(mark).or_insert_with(|| (vec![search.marks[mark].0], search.marked[mark].clone()));
        for step in 0..STEPS {
            if step == boxes.len() {
                let Some((next, r)) = search.has_time().then(|| self.around(last).ok()).flatten() else { break };
                *last = next;
                boxes.push(r);
            }
            let inside: Vec<usize> = (0..rects.len()).filter(|i| holds(&boxes[step], middle(&rects[*i]).x, middle(&rects[*i]).y)).collect();
            if !inside.is_empty() {
                return if inside.len() < rects.len() { inside } else { Vec::new() };
            }
        }
        Vec::new()
    }

    /// The box that something is in.
    fn around(&self, el: &IUIAutomationElement) -> windows::core::Result<(IUIAutomationElement, RECT)> {
        unsafe {
            let (walker, cache) = (self.uia.RawViewWalker()?, self.uia.CreateCacheRequest()?);
            cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
            let outer = walker.GetParentElementBuildCache(el, &cache)?;
            let r = outer.CachedBoundingRectangle()?;
            Ok((outer, r))
        }
    }

    /// How many boxes there are around something, up to one that has these words in it, too.
    fn steps_to(&self, el: &IUIAutomationElement, words: &RECT, search: &Search) -> usize {
        let mut at = el.clone();
        for step in 1..STEPS {
            let Some((next, r)) = search.has_time().then(|| self.around(&at).ok()).flatten() else { break };
            if is_inside(words, &r) {
                return step;
            }
            at = next;
        }
        STEPS
    }

    /// Whether something else is written where the words of `one` would stand, if they did so in
    /// the same way as `mark` does beside `other`.
    fn has_its_own_words(&self, one: &RECT, other: &RECT, mark: &RECT, window: HWND, search: &Search) -> bool {
        let (from, to) = (middle(other), middle(one));
        let (dx, dy, y) = (to.x - from.x, to.y - from.y, (mark.top + mark.bottom) / 2);
        // Names are of different lengths.
        let places = [mark.left + 5, (mark.left + mark.right) / 2, mark.right - 6].map(|x| POINT { x: x + dx, y: y + dy });
        let self_pid = search.self_pid;
        let says_at = |at: &POINT| unsafe {
            let root = GetAncestor(WindowFromPoint(*at), GA_ROOT);
            if root.0.is_null() || owner_of(root) == self_pid {
                return None;
            }
            let it = self.uia.ElementFromPoint(*at).ok()?;
            if it.CurrentProcessId().ok().is_none_or(|p| p <= 0 || p == self_pid as i32) {
                return None;
            }
            if it.CurrentIsPassword().map(|p| p.as_bool()).unwrap_or(true) {
                return None;
            }
            let named = it.CurrentControlType().is_ok_and(|kind| is_clickable(kind) || kind == UIA_TextControlTypeId || kind == UIA_ImageControlTypeId);
            let name = it.CurrentName().ok().filter(|name| named && !name.is_empty())?.to_string();
            let r = it.CurrentBoundingRectangle().ok()?;
            holds(&r, at.x, at.y).then_some((name, r))
        };
        // What goes on over both of them is about both.
        let says = |at: &POINT| says_at(at).filter(|(_, r)| !overlaps(r, other)).map(|(name, _)| name);
        if is_browser(window) {
            places.iter().filter(|_| search.has_time()).for_each(|at| drop(unsafe { self.uia.ElementFromPoint(*at) }));
            std::thread::sleep(KNOWS);
        }
        // A row may be called what is written on it. At the end of it are the buttons that are on every row, and they say nothing.
        let is_on_both = |at: &POINT, name: &str| says_at(&POINT { x: at.x - dx, y: at.y - dy }).is_some_and(|(there, _)| there == name);
        places.iter().filter(|_| search.has_time()).any(|at| {
            says(at).is_some_and(|name| unlike(search.beside, &name).is_none_or(|u| u > SAME) && !is_on_both(at, &name))
        })
    }

    /// How well the words that tell which one it is fit each of these, by what stands beside it,
    /// and the words that belong to none of them, such as a heading.
    fn fits(&self, rects: &[RECT], search: &Search) -> (Vec<Option<Fit>>, Vec<RECT>) {
        // A link around all of a card is called everything that is written on it. So when nothing
        // is called just that, something that says more counts.
        let least = search.marks.iter().map(|(_, unlike)| *unlike).fold(f64::MAX, f64::min);
        let enough = if search.exact { SAME } else { least.max(SAME) };
        let same: Vec<usize> = (0..search.marks.len()).filter(|m| search.marks[*m].1 <= enough).collect();
        let few = same.len() <= MANY;
        let (mut fits, mut free) = (vec![None; rects.len()], Vec::new());
        for m in same {
            let (mark, unlike) = search.marks[m];
            let row: Vec<usize> = (0..rects.len()).filter(|i| in_a_row(&mark, &rects[*i])).collect();
            let its = if few && rects.len() > 1 { self.in_their_box(search, m, rects) } else { Vec::new() };
            // A name in a cell that is as high as three rows is for all of them, and not only for
            // the one that the cell belongs to. Tabs beside each other have a name each.
            let another_row = |i: &usize| its.iter().all(|it| !in_a_row(&rects[*it], &rects[*i]));
            let spans = its.iter().any(|i| row.contains(i)) && row.iter().any(another_row);
            let fit = Fit { unlike, only_the_row: its.is_empty() || spans, mark: Some(m) };
            if its.is_empty() && row.is_empty() {
                free.push(mark);
            }
            // The box may be a part of the page with several rows.
            let both: Vec<usize> = its.iter().copied().filter(|i| row.contains(i)).collect();
            for i in if fit.only_the_row { row } else if both.is_empty() { its } else { both } {
                if fit.is_better_than(fits[i]) {
                    fits[i] = Some(fit);
                }
            }
        }
        (fits, free)
    }

    /// Which of these is told by what stands beside it: in its row, in the same box or in its
    /// own name. An AI reads a name well, also when it points several rows wrong. But the same
    /// words may stand somewhere else on a page, too.
    fn told(&self, which: &[usize], things: &[Named], elements: &[(IUIAutomationElement, HWND)], search: &Search) -> Told {
        let rects: Vec<RECT> = which.iter().map(|i| things[*i].rect).collect();
        let (mut fits, free) = self.fits(&rects, search);
        for (fit, i) in fits.iter_mut().zip(which) {
            let theirs = search.theirs(&things[*i]).map(|unlike| Fit { unlike, only_the_row: false, mark: fit.and_then(|fit| fit.mark) });
            *fit = theirs.filter(|theirs| theirs.is_better_than(*fit)).or(*fit).filter(|_| size(&things[*i].rect) > 0);
        }
        let pointed = pointed_at(&rects, search.at, search.scale);
        // It may point a little beside it, if that isn't between two that the words fit as well.
        let away = |i: usize| search.at.map_or(0.0, |at| away(&rects[i], at.x, at.y));
        let clearly = |i: &usize, others: &[usize]| {
            let as_near = |other: &usize| !overlaps(&rects[*i], &rects[*other]) && away(*other) < away(*i) + 2.0 * AS_NEAR * search.scale;
            away(*i) == 0.0 || !others.iter().any(as_near)
        };
        // How far some words are from one of these, and from the nearest one.
        let from = |mark: &RECT, i: usize| {
            let far = |r: &RECT| from_words(r, mark, search.scale);
            (far(&rects[i]), rects.iter().filter(|r| size(r) > 0).map(far).fold(f64::MAX, f64::min))
        };
        let is_nearest = |mark: &RECT, i: usize| {
            let (far, least) = from(mark, i);
            far <= least
        };
        let is_above = |mark: &RECT, it: &RECT| mark.bottom <= it.top && !rects.iter().any(|r| r.top >= mark.bottom && r.bottom <= it.top);
        // “Karin Ek (du)” on the row where it points is her, too. But “Ta bort Karin Ek” on another
        // button in the same row is only about that one.
        let perhaps_hers = |at_it: usize| {
            let is_her = |m: &usize| {
                let (mark, unlike) = search.marks[*m];
                let name = || unsafe { search.marked[*m].CachedName() }.map(|name| name.to_string()).unwrap_or_default();
                unlike > SAME && !(0..rects.len()).any(|i| i != at_it && is_inside(&mark, &rects[i])) && says_all_of(&name(), search.beside)
            };
            let hers: Vec<usize> = (0..search.marks.len()).filter(is_her).collect();
            let by_it = |mark: &RECT| in_a_row(mark, &rects[at_it]) || is_nearest(mark, at_it);
            hers.iter().any(|m| by_it(&search.marks[*m].0)) || hers.iter().take(MANY).any(|m| self.in_their_box(search, *m, &rects).contains(&at_it))
        };
        let Some(best) = fits.iter().flatten().copied().reduce(|best, fit| if fit.is_better_than(Some(best)) { fit } else { best }) else {
            // Just “Karin Ek” may stand where there is none of these, such as in a menu. Or it's the
            // heading of the one that it points at: right above it, or further up on the same card.
            let is_heading = |mark: &RECT, it: &RECT| {
                let on_a_card = mark.left + A_LITTLE < it.right && it.left + A_LITTLE < mark.right;
                let most = if on_a_card { 200.0 } else { BESIDE } * search.scale;
                (0.0..=most).contains(&((it.top - mark.bottom) as f64))
            };
            let is_told = |i: &usize| perhaps_hers(*i) || free.iter().any(|mark| is_heading(mark, &rects[*i]) && is_nearest(mark, *i));
            let all: Vec<usize> = (0..rects.len()).filter(|i| size(&rects[*i]) > 0).collect();
            return pointed.filter(|i| clearly(i, &all) && is_told(i)).map_or(Told::Nothing, |i| Told::One(which[i]));
        };
        let those: Vec<usize> = (0..rects.len()).filter(|i| fits[*i].is_some_and(|fit| !best.is_better_than(Some(fit)))).collect();
        // A cell and the button in it are one.
        let Some(one) = those.iter().copied().min_by_key(|i| size(&rects[*i])) else { return Told::Nothing };
        if let Some(at_it) = pointed.filter(|i| clearly(i, &those) && fits[*i].is_some_and(|fit| fit.unlike <= best.unlike)) {
            // The box around a comment has the answers to it in it, too. So one that lies deeper in
            // it than the first one may belong to somebody else.
            let in_its_box = |i: usize| fits[i].filter(|fit| !fit.only_the_row).and_then(|fit| fit.mark);
            let is_deeper = in_its_box(at_it).is_some_and(|m| {
                let mark = search.marks[m].0;
                let steps = |i: usize| self.steps_to(&elements[which[i]].0, &mark, search);
                let first = (0..rects.len()).filter(|i| in_its_box(*i) == Some(m)).min_by_key(|i| (middle(&rects[*i]).y - mark.top).abs());
                first.is_some_and(|first| !in_a_row(&rects[first], &rects[at_it]) && steps(first) < steps(at_it))
            });
            // On a page that doesn't tell where a card ends, a row of them has the same button on each. One before the words belongs to
            // the card before then, if there is one after them, too. And another name stands before the next one, just as these
            // words do before the first one after them.
            let is_on_another_card = || {
                let fit = fits[at_it].filter(|fit| fit.only_the_row)?;
                let (mark, r) = (search.marks[fit.mark?].0, rects[at_it]);
                let words = search.marks.iter().map(|(words, _)| *words).filter(|words| in_a_row(words, &mark)).min_by_key(size)?;
                let from = |r: &RECT| middle(r).x - middle(&words).x;
                let level = those.iter().map(|i| rects[*i]).filter(|other| in_a_row(other, &r));
                let (same_side, others): (Vec<RECT>, Vec<RECT>) = level.partition(|other| (from(other) > 0) == (from(&r) > 0));
                if from(&r) < 0 && !others.is_empty() {
                    return Some(!self.rows_around(middle(&words)).iter().any(|row| holds(row, middle(&r).x, middle(&r).y)));
                }
                let first = same_side.into_iter().min_by_key(|other| from(other).abs()).filter(|first| !overlaps(first, &r))?;
                Some(self.has_its_own_words(&r, &first, &words, elements[which[at_it]].1, search))
            };
            return if is_deeper || is_on_another_card().unwrap_or(false) { Told::Perhaps } else { Told::One(which[at_it]) };
        }
        let one_of_them = if those.iter().any(|i| !overlaps(&rects[*i], &rects[one])) { Told::Nothing } else { Told::One(which[one]) };
        let Some(at_it) = pointed.filter(|i| !those.iter().any(|one| overlaps(&rects[*i], &rects[*one]))) else { return one_of_them };
        // It points right at another one. “Ta bort Omar Haddad” surely isn't hers, when there is a
        // “Ta bort Karin Ek”. But “Ta bort 1042” may be anyone's.
        let theirs = search.is_theirs(&things[which[one]]);
        if theirs && fits[at_it].is_none() && search.says_more(&things[which[at_it]]) {
            return one_of_them;
        }
        // The words may be about the one that it points at, too: they are only a little unlike what
        // is beside it, or stand above it. When only a row tells of another one, they may also stand
        // a bit to the side below it, as under a picture with a button in its corner.
        let is_close = |mark: &RECT| {
            let (it, (far, least)) = (&rects[at_it], from(mark, at_it));
            let across = (it.left - mark.right).max(mark.left - it.right) as f64;
            best.only_the_row && across <= 200.0 * search.scale && far <= 2.0 * least + CLEARLY * search.scale
        };
        let heading = free.iter().any(|mark| is_above(mark, &rects[at_it]) || is_close(mark));
        // And when nothing else is written where its own name would be, the AI hasn't taken one name
        // for another.
        let has_another_name = || {
            let (it, window) = (&things[which[at_it]], elements[which[at_it]].1);
            // Of several in the row that it's about, the one in the same column.
            let like = those.iter().copied().min_by_key(|i| (middle(&rects[*i]).x - middle(&it.rect).x).abs()).unwrap_or(one);
            let mark = fits[like].and_then(|fit| fit.mark).map(|mark| search.marks[mark].0);
            mark.is_some_and(|mark| self.has_its_own_words(&it.rect, &rects[like], &mark, window, search))
        };
        let sure = theirs || search.marks.iter().any(|(_, unlike)| *unlike <= SAME);
        if fits[at_it].is_some() || heading || !sure || perhaps_hers(at_it) || !has_another_name() { Told::Perhaps } else { one_of_them }
    }

    /// What a thing is called and what stands beside it, when the words are both.
    fn in_two(&self, windows: &[HWND], search: &Search) -> Option<(String, String)> {
        let telling = telling_words(search.words);
        if telling.is_empty() || search.at.is_none() || search.exact || !search.marks.is_empty() {
            return None;
        }
        let any: Vec<&str> = telling.iter().map(String::as_str).collect();
        let mut things = Vec::new();
        self.ask_once(*windows.first()?, &any, &mut things, &mut Vec::new());
        let its_name = |t: &Named| Some((plain(&t.name), beside(search.words, &t.name)?));
        let icon = |t: &Named| {
            let icon = beside(search.words, &t.name).filter(|icon| !t.presses() && !icon_names(icon).is_empty())?;
            Some((icon, plain(&t.name)))
        };
        // On many pages, what can be clicked is only text. Then the same words are there again.
        let again = |t: &&Named| things.iter().any(|other| !other.clickable() && !overlaps(&t.rect, &other.rect) && plain(&other.name) == plain(&t.name));
        // The longest name says the most.
        let long = |(name, beside): &(String, String)| name.chars().count().max(beside.chars().count());
        let pressed = things.iter().filter(|t| t.presses()).filter_map(its_name).max_by_key(|(name, _)| name.chars().count());
        pressed
            .or_else(|| things.iter().filter_map(icon).max_by_key(long))
            .or_else(|| things.iter().filter(|t| !t.clickable()).filter(again).filter_map(its_name).max_by_key(|(name, _)| name.chars().count()))
    }

    /// The one of these that is meant, and that a click can get to.
    fn choose(
        &self,
        mut which: Vec<usize>,
        things: &[Named],
        elements: &[(IUIAutomationElement, HWND)],
        search: &Search,
        reach: f64,
    ) -> Option<Answer> {
        let rects: Vec<RECT> = which.iter().map(|i| things[*i].rect).collect();
        let alone = matches!(only(&rects), Pick::One(_));
        let sure = alone || search.beside.is_empty() || search.exact;
        // It points right at a picture without a name, or at the row that it tells, and the words are only somewhere else.
        let elsewhere = || {
            let here = search.here.as_ref().filter(|here| !rects.iter().any(|r| overlaps(r, &here.rect)));
            let at_a_picture = here.is_some_and(|here| here.presses() && has_no_words(&here.name));
            let level = |r: &RECT| search.at.is_some_and(|at| (r.top..r.bottom).contains(&at.y));
            let on_the_row = |mark: &RECT| level(mark) && !rects.iter().any(|r| in_a_row(r, mark));
            !rects.is_empty() && (at_a_picture || (here.is_some() && search.marks.iter().any(|(mark, unlike)| *unlike <= SAME && on_the_row(mark))))
        };
        match self.told(&which, things, elements, search) {
            Told::One(i) => return self.end_on(vec![i], true, true, things, elements, search, reach),
            // Then it's where the AI points, after a closer look.
            _ if search.only_beside && search.exact => return None,
            Told::Perhaps => return Some(one_of(2)),
            Told::Nothing if elsewhere() => return (search.marks.is_empty() && !search.exact).then(|| one_of(2)),
            // Without a place, the only one with that name isn't it either when the words beside it are somewhere else.
            Told::Nothing if alone && search.at.is_none() && !search.marks.is_empty() && !search.only_beside => return Some(one_of(2)),
            Told::Nothing if search.marks.is_empty() || (alone && !search.only_beside) => {}
            Told::Nothing => match one_beside(&rects, &search.marks, search.at, search.scale) {
                Pick::Elsewhere(n) => return Some(far_away(&rects[n])),
                // Too far to the side of where the AI points.
                Pick::One(n) if search.at.is_some_and(|at| !within(&rects[n], at.x, at.y, reach)) => return Some(far_away(&rects[n])),
                Pick::One(n) => return self.end_on(vec![which[n]], true, true, things, elements, search, reach),
                Pick::Several(n) => return Some(one_of(n)),
                Pick::None if search.only_beside => return None,
                Pick::None => which.retain(|i| !search.is_another_cross(&things[*i], elements[*i].1)),
            },
        }
        self.end_on(which, false, sure, things, elements, search, reach)
    }

    /// Where to click on the one of these that is meant: the only one if the words have `told`
    /// which it is, and otherwise the one that is nearest to where the AI points. `sure` when
    /// that is enough to go by.
    #[allow(clippy::too_many_arguments)]
    fn end_on(
        &self,
        which: Vec<usize>,
        told: bool,
        sure: bool,
        things: &[Named],
        elements: &[(IUIAutomationElement, HWND)],
        search: &Search,
        reach: f64,
    ) -> Option<Answer> {
        let room = if search.exact { 0.0 } else { search.scale };
        let at = if told { None } else { search.at };
        let mut reached = self.reached(which, things, elements, search, at, reach);
        loop {
            let rects: Vec<RECT> = reached.iter().map(|(i, _)| things[*i].rect).collect();
            match at.map_or_else(|| only(&rects), |at| nearest(&rects, at.x, at.y, reach, room)) {
                Pick::One(n) => {
                    let (i, place) = reached.remove(n);
                    let (thing, (el, window)) = (&things[i], &elements[i]);
                    // Where the AI points, if that is on the thing. Not when something else
                    // is there that can be clicked, such as the cross on a tab. But the name of
                    // a file and a tick box are parts of their row, and just what is meant.
                    let itself = |here: &Named| here.rect == thing.rect;
                    let its_own = |here: &Named| search.exact || !thing.clickable() || here.field() || here.ticks() || itself(here);
                    let on_the_thing = search.at.filter(|at| holds(&thing.rect, at.x, at.y));
                    let mut pointed = on_the_thing.map(|at| off_the_edge(&thing.rect, at, search.scale));
                    if let Some(here) = search.here.as_ref().filter(|here| pointed.is_some() && !its_own(here)) {
                        // A switch without a name in the row, perhaps.
                        if here.name.trim().is_empty() {
                            return Some(one_of(2));
                        }
                        pointed = None;
                    }
                    // A row, a cell or an open folder may be large, and the part of it with the same
                    // name is surely it. In an older list and beside a link, nothing else does
                    // anything. But a switch in the row is what someone means who points at that.
                    let its = |t: &&Named| {
                        let part = !t.clickable() || t.field() || (thing.is_a_row() && t.presses());
                        part && t.rect != thing.rect && is_inside(&t.rect, &thing.rect) && unlike(&thing.name, &t.name).is_some_and(|u| u <= SAME)
                    };
                    let words = things.iter().find(its).map(|t| t.rect);
                    let a_part = |here: &Named| !itself(here) && !words.is_some_and(|words| overlaps(&words, &here.rect));
                    if thing.is_a_row() && words.is_some_and(|words| !pointed.is_some_and(|at| holds(&words, at.x, at.y))) && !search.here.as_ref().is_some_and(a_part) {
                        pointed = None;
                    }
                    let words = words.map(|words| middle(&words));
                    let places = self.handle(search, &thing.rect).into_iter().chain(pointed).chain(words).chain([place]);
                    let on_it = |place: &POINT| self.surely_reached(el, *window, *place, search.self_pid);
                    let Some(place) = { places }.find(on_it) else { continue };
                    let is_near = |reach: f64| search.at.is_none_or(|at| within(&thing.rect, at.x, at.y, reach));
                    if told && !is_near(reach) {
                        return Some(far_away(&thing.rect));
                    }
                    // Several have the words, and what tells them apart is nowhere to be found.
                    if !sure && !is_near(2.0 * AS_NEAR * search.scale) {
                        return Some(one_of(2));
                    }
                    // It points at “Inkorg (3)” and says “Inkorg”, and there is one with only
                    // that name in another row. A closer look tells which one it means.
                    if !told && search.here.as_ref().is_some_and(|here| goes_on(search.words, &here.name) && !in_a_row(&here.rect, &thing.rect)) {
                        return Some(one_of(2));
                    }
                    // “Stäng meddelandet” is nearer than “Stäng”.
                    if !told && search.at.is_some_and(|at| search.has_one_nearer(things, thing, at)) {
                        return Some(one_of(2));
                    }
                    // After a page has moved, a browser may tell the old place for a while. But
                    // words that belong to something else have always been there, and nobody can
                    // read “X” on a cross.
                    let its_words = unlike(search.words, &thing.name).is_some_and(|u| u <= SAME);
                    let on_a_page = is_browser(*window) && its_words && !thing.field() && !thing.ticks();
                    let another = |now: &RECT| things.iter().any(|t| overlaps(&t.rect, now) && !overlaps(&t.rect, &thing.rect));
                    if let Some(now) = on_a_page.then(|| self.moved_to(search.words, &thing.rect)).flatten().filter(|now| !another(now)) {
                        return Some(one_is(How::Text, &thing.name, now, middle(&now), thing.in_a_menu()));
                    }
                    return Some(one_is(How::Name, &thing.name, thing.rect, place, thing.in_a_menu()));
                }
                Pick::Several(n) => return Some(one_of(n)),
                Pick::None | Pick::Elsewhere(_) => return None,
            }
        }
    }

    /// A box to tick often has no name, and an AI says what its row is called. Then the words
    /// tell which row it is, and the place that it's a box.
    fn box_to_tick(&self, windows: &[HWND], things: &[Named], search: &Search, reach: f64) -> Option<Answer> {
        let (at, said) = (search.at?, about_a_box(search.words));
        let words = said.as_deref().unwrap_or(search.words);
        let is_it = |t: &Named| unlike(words, &t.name).is_some_and(|u| u <= SAME);
        // One that has the name itself is found by that.
        if things.iter().any(|t| t.ticks() && is_it(t)) {
            return None;
        }
        let far = |r: &RECT| away(r, at.x, at.y);
        let here = search.here.as_ref().filter(|here| here.ticks());
        // What a button says is about the button, and so is a link inside a large box.
        let in_it = |t: &Named| here.is_some_and(|here| overlaps(&here.rect, &t.rect));
        let lists = [UIA_ListItemControlTypeId, UIA_DataItemControlTypeId, UIA_TreeItemControlTypeId];
        let its_own = |t: &Named| t.clickable() && !lists.contains(&t.kind) && (t.kind != UIA_HyperlinkControlTypeId || in_it(t));
        let of_a_button = |t: &Named| things.iter().any(|b| its_own(b) && is_it(b) && is_inside(&t.rect, &b.rect));
        let mut rows: Vec<&RECT> = things.iter().filter(|t| is_it(t) && !of_a_button(t)).map(|t| &t.rect).collect();
        if rows.is_empty() && said.is_some() {
            let best = search.marks.iter().map(|(_, unlike)| *unlike).fold(f64::MAX, f64::min);
            rows.extend(search.marks.iter().filter(|(_, unlike)| *unlike <= best).map(|(r, _)| r));
        }
        // The row that it says is far up or down, or can't be found.
        let another = said.is_some() && (!rows.is_empty() || !search.beside.is_empty());
        rows.retain(|r| gap(r, at.x, at.y).1 <= reach / 2.0);
        rows.sort_by(|a, b| far(a).total_cmp(&far(b)));
        let not_there = another && rows.is_empty() && !search.exact;
        // What its row is called says more about it than “Markera” does.
        let row_of = |tick: &Named| things.iter().find(|t| is_it(t) && in_a_row(&t.rect, &tick.rect)).unwrap_or(tick).name.clone();

        if not_there && (here.is_none() || !search.marks.is_empty()) {
            return Some(one_of(2));
        }
        if let Some(here) = here {
            // One with quite another name may be about something else.
            let like = says_nothing(&here.name) || unlike(words, &here.name).is_some_and(|u| u <= ALMOST);
            let is_theirs = |r: &&RECT| in_a_row(r, &here.rect) && (like || is_inside(&here.rect, r));
            // A slow app doesn't tell whose it is. That has to be read.
            let nobody_told = self.only_read.get() && !search.beside.is_empty();
            if rows.iter().any(is_theirs) || (words.is_empty() && rows.is_empty() && !nobody_told) || (search.exact && said.is_some()) {
                return Some(one_is(How::Name, &row_of(here), here.rect, off_the_edge(&here.rect, at, search.scale), false));
            }
            if said.is_none() {
                // It's in another row than the words, or they are about something else there.
                return (!rows.is_empty() && !search.exact).then(|| one_of(2));
            }
        }
        // Someone who points at the words themselves means them.
        if said.is_none() && rows.first().is_none_or(|r| far(r) == 0.0) {
            return None;
        }
        let boxes = if words.is_empty() || !rows.is_empty() { self.boxes(windows) } else { Vec::new() };
        if said.is_none() {
            // A box is small and easy to point beside, and the words are easy to hit.
            let beside = |r: &RECT| in_a_row(r, rows[0]) && within(r, at.x, at.y, BESIDE * search.scale) && far(r) <= far(rows[0]) + AS_NEAR * search.scale;
            if !boxes.iter().any(|b| beside(&b.0.rect)) {
                return None;
            }
            if !search.exact {
                return Some(one_of(2));
            }
        }
        // Of several in a row, such as one for each day, the one in the right column.
        let in_its_row = |row: &&RECT| {
            let mut its: Vec<(f64, usize)> = (0..boxes.len())
                .filter(|i| in_a_row(&boxes[*i].0.rect, row))
                .map(|i| (gap(&boxes[i].0.rect, at.x, at.y).0, i))
                .filter(|(across, _)| *across <= reach)
                .collect();
            its.sort_by(|a, b| a.0.total_cmp(&b.0));
            match its[..] {
                [] => None,
                [(_, one)] => Some(Pick::One(one)),
                [(first, one), (next, _), ..] if search.exact || (first <= BESIDE * search.scale && next - first > 2.0 * AS_NEAR * search.scale) => Some(Pick::One(one)),
                _ => Some(Pick::Several(its.len())),
            }
        };
        let which = if rows.is_empty() {
            let rects: Vec<RECT> = boxes.iter().map(|b| b.0.rect).collect();
            nearest(&rects, at.x, at.y, 2.0 * BESIDE * search.scale, if search.exact { 0.0 } else { search.scale })
        } else {
            rows.iter().find_map(in_its_row)?
        };
        match which {
            Pick::One(i) => {
                let (tick, el, window) = &boxes[i];
                let place = self.place_on(el, &tick.rect, *window, search.self_pid, Instant::now() + 3 * KNOWS)?;
                Some(one_is(How::Name, &row_of(tick), tick.rect, place, false))
            }
            Pick::Several(n) => Some(one_of(n)),
            Pick::None | Pick::Elsewhere(_) => None,
        }
    }

    /// Where to take hold of something that will be dragged: by its words, if they can be
    /// read on it.
    fn handle(&self, search: &Search, thing: &RECT) -> Option<POINT> {
        if !search.drag {
            return None;
        }
        let area = RECT { left: thing.left - 4, top: thing.top - 4, right: thing.right + 4, bottom: thing.bottom + 4 };
        let read = places(search.words, &self.reader.read_screen(area, true));
        read.iter().min_by(|a, b| a.1.total_cmp(&b.1)).map(|(r, _)| middle(r))
    }

    /// The words, where anyone can read them.
    fn read(&self, windows: &[HWND], search: &Search, reach: f64, close: f64) -> Option<Answer> {
        let Search { words, at, here, scale, .. } = search;
        let area = area_to_read(*at, reach, !search.beside.is_empty(), *windows.first()?)?;
        let far = |r: &RECT| at.map_or(0.0, |at| away(r, at.x, at.y));
        let is_there = |r: &RECT| far(r) <= AS_NEAR * scale;
        let mut text = self.reader.read_screen(area, true);
        // The words may be right there without Windows seeing them.
        let is_read = |words: &str, text: &[Vec<Word>]| words.is_empty() || places(words, text).iter().any(|(_, unlike)| *unlike < INSIDE);
        let are_there = |text: &[Vec<Word>]| at.is_none() || places(words, text).iter().any(|(r, _)| is_there(r));
        let there = at.filter(|_| !are_there(&text)).map(|at| self.reader.read_at(at)).unwrap_or_default();
        text.extend(there.lines);
        if !are_there(&text) || !is_read(words, &text) || !is_read(search.beside, &text) {
            text.extend(self.reader.read_screen(area, false));
        }
        let (mut read, mut marks) = (places(words, &text), places(search.beside, &text));
        // “Rapport 2026” isn't “Rapport”, when that is there too. Nor is “Protokoll maj” a “Protokoll
        // mars” that Windows has read wrong.
        let best_of = |found: &[(RECT, f64)]| found.iter().map(|(_, unlike)| *unlike).fold(f64::MAX, f64::min);
        let best = best_of(&marks);
        marks.retain(|(_, unlike)| *unlike <= best);
        if self.beside.borrow().is_empty() {
            self.beside.replace(marks.clone());
        }
        let nobody_reads_it = there.drawn && !text.iter().flatten().any(|word| is_there(&word.rect));
        if !search.beside.is_empty() {
            read.retain(|(r, _)| at.is_none_or(|at| gap(r, at.x, at.y).1 <= reach / 2.0));
        }
        let pointed = here.as_ref().zip(*at);
        // In a slow app, the words on the rows tell whether the one at the place is theirs.
        let has_the_name = |here: &Named| unlike(words, &here.name).is_some_and(|u| u <= SAME);
        if let Some((here, at)) = pointed.filter(|(here, _)| self.only_read.get() && !search.beside.is_empty() && has_the_name(here)) {
            if marks.is_empty() || marks.iter().any(|(mark, _)| in_a_row(mark, &here.rect)) {
                return Some(one_is(How::Name, &here.name, here.rect, off_the_edge(&here.rect, at, *scale), here.in_a_menu()));
            }
            if read.is_empty() {
                return Some(one_of(2));
            }
        }
        // Words beside a field say what it's for. Often a click on them does nothing. But what stands above
        // a cell is on another row.
        let about = |field: &Named, at: POINT| {
            let labels: Vec<&RECT> = read.iter().map(|(r, _)| r).filter(|r| is_label_of(r, &field.rect, *scale)).collect();
            let row = if labels.is_empty() { None } else { self.row_around(at) };
            labels.into_iter().any(|r| row.is_none_or(|row| overlaps(r, &row)))
        };
        if let Some((field, at)) = pointed.filter(|(here, at)| here.field() && about(here, *at)) {
            return Some(one_is(How::Here, &field.name, field.rect, at, false));
        }
        // And words on the same row as a box without a name say whose it is. Someone who only says “the
        // box” says it with `beside`.
        if let Some((tick, at)) = pointed.filter(|(here, _)| here.ticks() && says_nothing(&here.name)) {
            let only_a_box = about_a_box(words).is_some_and(|words| words.is_empty());
            let its_row = if only_a_box { &marks } else { &read };
            let best = best_of(its_row);
            let nobody_knows = only_a_box && its_row.is_empty();
            if search.exact || nobody_knows || its_row.iter().any(|(r, unlike)| *unlike <= best && in_a_row(r, &tick.rect)) {
                return Some(one_is(How::Text, words, tick.rect, at, false));
            }
            if !its_row.is_empty() {
                return Some(one_of(2));
            }
        }
        // When it points at something that nobody can read, the words beside it may be its name. Further
        // away, they are on another one.
        if nobody_reads_it && !read.is_empty() {
            // In the middle of a longer text they say nothing about it.
            let by_themselves = read.iter().any(|(_, unlike)| *unlike < INSIDE);
            read.retain(|(r, _)| !search.exact && search.beside.is_empty() && far(r) <= BESIDE * scale);
            if read.is_empty() {
                return (!search.exact && by_themselves).then(|| one_of(2));
            }
        }
        // Words on a button come before the same words in the middle of a text, which
        // only count right beside the place.
        for (how, close) in [(How::Text, close), (How::Like, close.min(BESIDE * scale))] {
            let those = || read.iter().filter(|(_, unlike)| (*unlike >= INSIDE) == (how == How::Like));
            let least = those().map(|(_, unlike)| *unlike).fold(f64::MAX, f64::min);
            let mut rects: Vec<RECT> = those().filter(|(_, unlike)| *unlike <= least + 0.1).map(|(r, _)| *r).collect();
            let one = one_beside(&rects, &marks, *at, *scale);
            let told = matches!(one, Pick::One(_));
            // The one that is theirs may be there without anyone being able to read it. Then it's right
            // beside them, or in the same column, and this one isn't.
            let is_theirs = |r: &RECT| marks.iter().any(|(mark, _)| in_a_row(mark, r) || (mark.left < r.right && r.left < mark.right));
            // Nor when it points right at another one, and a part of the name hasn't been read.
            let at_another = |i: usize| best > 0.0 && rects.iter().any(|r| is_there(r) && !overlaps(r, &rects[i]));
            match one {
                Pick::One(i) if !is_theirs(&rects[i]) || at_another(i) => return (!search.exact).then(|| one_of(2)),
                Pick::Elsewhere(i) => return Some(far_away(&rects[i])),
                Pick::One(i) if at.is_some_and(|at| !within(&rects[i], at.x, at.y, reach)) => return Some(far_away(&rects[i])),
                Pick::One(i) => rects = vec![rects[i]],
                Pick::Several(n) => return Some(one_of(n)),
                Pick::None => {}
            }
            let room = if search.exact { 0.0 } else { *scale };
            // “Klar om 3 minuter” isn't what someone waits for who waits for “Klar”.
            let in_a_text = if how == How::Like { those().map(|(r, _)| (middle(r).x, middle(r).y)).collect() } else { Vec::new() };
            let one_of = |n| Answer { in_a_text, ..one_of(n) };
            match at.map_or_else(|| only(&rects), |at| nearest(&rects, at.x, at.y, close, room)) {
                Pick::One(i) => {
                    let its = rects[i];
                    // The right ones may be a part of a longer line, right where the AI points. Or they
                    // are there without anyone being able to read them, and these are on the next card.
                    // In a list, the words are at one end of the rows. And one that isn't quite the
                    // same may be another name.
                    let nearer = |(r, unlike): &(RECT, f64)| *unlike >= INSIDE && far(r) + BESIDE * scale < far(&its);
                    let in_the_list = pointed.is_some_and(|(here, _)| here.is_a_row() && its.left >= here.rect.left && its.right <= here.rect.right);
                    let is_far = at.map(|at| gap(&its, at.x, at.y)).is_some_and(|(across, down)| (across > CLOSE * scale && !in_the_list) || down > CLOSE * scale);
                    let enough = if is_there(&its) { least } else { 0.0 };
                    let another = !read.iter().any(|(r, unlike)| overlaps(r, &its) && *unlike <= enough);
                    // When they are on every row, there may be a row where nobody can read them. It's that
                    // one, if the AI points further from these than halfway to the next.
                    let far_down = |r: &RECT, from: i32| (middle(r).y - from).abs();
                    let in_the_column = |r: &&RECT| r.left < its.right && its.left < r.right && !overlaps(r, &its);
                    let to_the_next = rects.iter().filter(in_the_column).map(|r| far_down(r, middle(&its).y)).min();
                    let on_no_row = at.zip(to_the_next).is_some_and(|(at, next)| far_down(&its, at.y) * 2 > next);
                    if how == How::Text && !told && (is_far || another || on_no_row || read.iter().any(nearer)) {
                        if search.exact {
                            continue;
                        }
                        return Some(one_of(2));
                    }
                    // “Spara som” may be beside a “Spara” that nobody can read. But the AI may only say a part
                    // of what the link that it points at is called.
                    if how == How::Like && !told && !search.exact && !at.is_some_and(|at| self.says_so(search.self_pid, words, &its, at)) {
                        return Some(one_of(2));
                    }
                    // Beside a tick box, the box is what they are about.
                    if let Some((tick, at)) = pointed.filter(|(here, _)| here.ticks() && stands_beside(&its, &here.rect, *scale)) {
                        return Some(one_is(how, words, tick.rect, at, false));
                    }
                    // Nobody can read a box, so the words aren't what an AI calls one.
                    if about_a_box(words).is_some() {
                        return (!search.exact).then(|| one_of(2));
                    }
                    let menu = pointed.is_some_and(|(here, _)| here.in_a_menu() && overlaps(&here.rect, &its));
                    return Some(one_is(how, words, its, middle(&its), menu));
                }
                Pick::Several(n) => return Some(one_of(n)),
                Pick::None | Pick::Elsewhere(_) => {}
            }
        }
        None
    }

    /// What can be clicked at a place: the thing itself or what it's a part of,
    /// such as the button around a text.
    fn here(&self, self_pid: u32, at: POINT) -> Option<Named> {
        self.clicked_at(self_pid, at).map(|(_, thing)| thing)
    }

    fn clicked_at(&self, self_pid: u32, at: POINT) -> Option<(IUIAutomationElement, Named)> {
        unsafe {
            if owner_of(GetAncestor(WindowFromPoint(at), GA_ROOT)) == self_pid {
                return None;
            }
            let walker = self.uia.ControlViewWalker().ok()?;
            let mut el = self.uia.ElementFromPoint(at).ok()?;
            for _ in 0..6 {
                let ct = el.CurrentControlType().ok()?;
                if ct == UIA_DocumentControlTypeId {
                    return None;
                }
                // Someone may click in it, but nothing about it is read (fail closed on COM error).
                if el.CurrentIsPassword().map(|p| p.as_bool()).unwrap_or(true) {
                    let rect = el.CurrentBoundingRectangle().ok()?;
                    return Some((el, Named { name: String::new(), kind: UIA_EditControlTypeId, rect }));
                }
                if is_clickable(ct) {
                    let rect = el.CurrentBoundingRectangle().ok()?;
                    let name = el.CurrentName().map(|n| n.to_string()).unwrap_or_default();
                    return holds(&rect, at.x, at.y).then_some((el, Named { name, kind: ct, rect }));
                }
                el = walker.GetParentElement(&el).ok()?;
            }
            None
        }
    }

    /// Whether the app tells that the link or the text at a place has the words in it that can be read `there`.
    /// Many pages tell that a link is a text.
    fn says_so(&self, self_pid: u32, words: &str, there: &RECT, at: POINT) -> bool {
        let is_so = || unsafe {
            let root = GetAncestor(WindowFromPoint(at), GA_ROOT);
            if root.0.is_null() || owner_of(root) == self_pid {
                return None;
            }
            let el = self.uia.ElementFromPoint(at).ok()?;
            if el.CurrentProcessId().ok().is_none_or(|p| p <= 0 || p == self_pid as i32) {
                return None;
            }
            if el.CurrentIsPassword().map(|p| p.as_bool()).unwrap_or(true) {
                return None;
            }
            let kind = el.CurrentControlType().ok()?;
            let is_one = kind == UIA_TextControlTypeId || is_clickable(kind);
            Some(is_one && overlaps(&el.CurrentBoundingRectangle().ok()?, there) && unlike(words, &el.CurrentName().ok()?.to_string()).is_some())
        };
        is_so().unwrap_or(false)
    }

    /// Where the words are now, when they can be read close to a thing but no
    /// longer on it.
    fn moved_to(&self, words: &str, thing: &RECT) -> Option<RECT> {
        let area = RECT {
            left: (thing.left - 60).max(-32_000),
            top: thing.top - 160,
            right: thing.right + 60,
            bottom: thing.bottom + 160,
        };
        let read = places(words, &self.reader.read_screen(area, true));
        let mut whole = read.iter().filter(|(_, unlike)| *unlike < INSIDE).map(|(r, _)| *r);
        let first = whole.next()?;
        // Several, or still there: then nothing says that it has moved. And larger words
        // have never been on it, such as a heading above an icon.
        let has_room = first.right - first.left <= thing.right - thing.left && first.bottom - first.top <= thing.bottom - thing.top;
        let is_still_there = || places(words, &self.reader.read_at(middle(thing)).lines).iter().any(|(r, _)| overlaps(r, thing));
        (whole.next().is_none() && !overlaps(&first, thing) && has_room && !is_still_there()).then_some(first)
    }

    /// What scrolls at a place: the list there, or else the page.
    fn scrolls_at(&self, self_pid: u32, window: HWND, at: POINT) -> Option<IUIAutomationElement> {
        /// Further out than so many boxes is only the window.
        const DEEP: usize = 40;
        /// A box that shows more of itself than this, in percent, only has a few pixels too many.
        const ALL_OF_IT: f64 = 99.0;
        unsafe {
            let root = GetAncestor(WindowFromPoint(at), GA_ROOT);
            if root.0.is_null() || root != window || owner_of(root) == self_pid {
                return None;
            }
            let (walker, cache) = (self.uia.RawViewWalker().ok()?, self.uia.CreateCacheRequest().ok()?);
            cache.AddProperty(UIA_ScrollVerticallyScrollablePropertyId).ok()?;
            cache.AddProperty(UIA_ScrollVerticalViewSizePropertyId).ok()?;
            let mut el = self.uia.ElementFromPointBuildCache(at, &cache).ok()?;
            if el.CurrentProcessId().ok().is_none_or(|p| p <= 0 || p == self_pid as i32) {
                return None;
            }
            for _ in 0..DEEP {
                let scrolls = el.GetCachedPropertyValue(UIA_ScrollVerticallyScrollablePropertyId);
                let shows = el.GetCachedPropertyValue(UIA_ScrollVerticalViewSizePropertyId);
                let has_more = shows.is_ok_and(|shows| f64::try_from(&shows).is_ok_and(|shows| shows < ALL_OF_IT));
                if has_more && scrolls.is_ok_and(|scrolls| bool::try_from(&scrolls).unwrap_or_default()) {
                    return Some(el);
                }
                el = walker.GetParentElementBuildCache(&el, &cache).ok()?;
            }
        }
        None
    }

    /// Where a list is, and how far it has been scrolled.
    fn pane_of(&self, list: &IUIAutomationElement) -> Option<Pane> {
        let part = |property| unsafe { list.GetCurrentPropertyValue(property) }.ok().and_then(|part| f64::try_from(&part).ok());
        let (scrolled, shows) = (part(UIA_ScrollVerticalScrollPercentPropertyId)?, part(UIA_ScrollVerticalViewSizePropertyId)?);
        if !scrolled.is_finite() || !shows.is_finite() {
            return None;
        }
        let r = unsafe { list.CurrentBoundingRectangle() }.ok()?;
        let (width, height) = (r.right.saturating_sub(r.left), r.bottom.saturating_sub(r.top));
        if width <= 0 || height <= 0 {
            return None;
        }
        let hidden = (100.0 - shows).max(0.0) / shows.max(0.01);
        let above = hidden * scrolled.clamp(0.0, 100.0) / 100.0;
        let below = hidden - above;
        if !above.is_finite() || !below.is_finite() {
            return None;
        }
        let id = runtime_id_identity(list, "").and_then(|id| u64::from_str_radix(id.get(..16)?, 16).ok()).unwrap_or(0);
        Some(Pane { id, left: r.left, top: r.top, width, height, above, below })
    }

    /// Whether some words can be seen in the window at a place, or only in the list there.
    fn can_be_seen(&self, self_pid: u32, wanted: &Wanted, words: &str, at: POINT) -> Answer {
        let Some(window) = windows_to_search(self_pid, Some(at)).into_iter().next() else { return Answer::default() };
        // A web page that only has the rows that can be seen makes new ones all the time, and the one
        // that is asked about may just have gone.
        let again = || {
            std::thread::sleep(KNOWS);
            self.scrolls_at(self_pid, window, at)
        };
        let list = wanted.list.then(|| self.scrolls_at(self_pid, window, at).or_else(again)).flatten();
        let mut r = RECT::default();
        let whole = unsafe { GetWindowRect(window, &mut r) }.ok().and_then(|_| both(&r, &screen_at(at)?));
        let area = whole.and_then(|whole| match &list {
            Some(list) => both(&whole, &unsafe { list.CurrentBoundingRectangle() }.ok()?),
            None => Some(whole),
        });
        let answer = area.and_then(|area| self.seen_in(area, window, self_pid, words, wanted.scale)).unwrap_or_default();
        // It may have glided on meanwhile.
        Answer { pane: list.and_then(|list| self.pane_of(&list)), ..answer }
    }

    fn seen_in(&self, area: RECT, window: HWND, self_pid: u32, words: &str, scale: f64) -> Option<Answer> {
        if words.is_empty() {
            return None;
        }
        let telling = telling_word(words).unwrap_or_else(|| words.to_string());
        let (mut things, mut elements) = (Vec::new(), Vec::new());
        self.collect(window, &[&telling], &mut things, &mut elements);
        let is_it = |t: &Named| holds(&area, middle(&t.rect).x, middle(&t.rect).y) && unlike(words, &t.name).is_some_and(|u| u <= SAME);
        let until = Instant::now() + Duration::from_millis(500);
        for (thing, (el, _)) in things.iter().zip(&elements).filter(|(t, _)| is_it(t)).take_while(|_| Instant::now() < until) {
            if let Some(place) = self.place_on(el, &thing.rect, window, self_pid, until) {
                return Some(one_is(How::Name, &thing.name, thing.rect, place, false));
            }
        }
        // Another window may lie over this one.
        let on_it = |r: &RECT| {
            let top = unsafe { GetAncestor(WindowFromPoint(middle(r)), GA_ROOT) };
            top == window || owner_of(top) == self_pid
        };
        let mut empty: f64 = if self.reader.can_read() { 1.0 } else { 0.0 };
        // Large letters are read just as well as they are, and all of a large screen takes a while.
        let small = scale < 1.7;
        let mut there: Option<(RECT, f64)> = None;
        for enlarged in [small, !small] {
            let read = self.reader.read_screen(area, enlarged);
            let found = places(words, &read).into_iter().filter(|(r, _)| on_it(r));
            there = there.into_iter().chain(found).min_by(|a, b| a.1.total_cmp(&b.1));
            // “Spara som” may be there in both, and “Spara” only in one of them.
            if there.is_some_and(|(_, unlike)| unlike < INSIDE) {
                break;
            }
            empty = empty.min(emptiest(&area, &read));
        }
        Some(match there {
            Some((r, unlike)) => one_is(if unlike >= INSIDE { How::Like } else { How::Text }, words, r, middle(&r), false),
            None => Answer { empty, ..Default::default() },
        })
    }

    /// Get the app to scroll to something with the whole name, in the list that `at` is in or
    /// else in all of the window. Tells where it is when it can be seen.
    fn scroll_to(&self, self_pid: u32, wanted: &Wanted, words: &str, at: Option<POINT>, began: Instant) -> Answer {
        /// Glide only waits 2.5 seconds for an answer, and then it stops the helper.
        const MOST: Duration = Duration::from_millis(1700);
        // Nobody knows which picture is meant when it can't be seen.
        if words.is_empty() || (!wanted.exact && !icon_names(words).is_empty()) {
            return Answer::default();
        }
        let telling = telling_word(words).unwrap_or_else(|| words.to_string());
        // Never in another window, which may be on a screen that the AI doesn't see.
        let Some(window) = windows_to_search(self_pid, wanted.first()).into_iter().next() else { return Answer::default() };
        let until = began + MOST;
        let list = at.and_then(|at| self.scrolls_at(self_pid, window, at));
        let has_a_list = list.is_some();
        let all = unsafe { self.uia.ElementFromHandle(window) }.ok();
        for (root, elsewhere) in list.map(|list| (list, false)).into_iter().chain(all.map(|all| (all, has_a_list))) {
            // A list with thousands of rows takes a while to tell, and so would the window.
            if elsewhere && (wanted.list || until.saturating_duration_since(Instant::now()) < MOST / 2) {
                break;
            }
            let (mut things, mut elements) = (Vec::new(), Vec::new());
            self.collect_in(&root, window, &[&telling], Some(words), &mut things, &mut elements);
            let mut whole = with_whole_name(&things, words, true, SAME);
            let far = |i: &usize| at.map_or((0.0, 0.0), |at| gap(&things[*i].rect, at.x, at.y));
            whole.sort_by(|a, b| far(a).0.total_cmp(&far(b).0).then(far(a).1.total_cmp(&far(b).1)));
            // A page may have some that can never be seen, for those who can't see at all.
            let show = |i: usize| {
                let el = &elements[i].0;
                self.scrolls_there(el, until)?;
                Some((things[i].name.as_str(), self.lies_still(el, window, self_pid, until)?))
            };
            let made = || {
                let row = self.makes_row(&root, words)?;
                // It may be on its way already.
                let _ = self.scrolls_there(&row, until);
                Some((words, self.lies_still(&row, window, self_pid, until)?))
            };
            if let Some((name, r)) = whole.into_iter().take(3).find_map(show).or_else(made) {
                return Answer { elsewhere, ..one_is(How::Name, name, r, middle(&r), false) };
            }
        }
        Answer::default()
    }

    /// A long list in a newer program often has only the rows that can be seen, and makes another one
    /// when someone asks for it by its very name.
    fn makes_row(&self, list: &IUIAutomationElement, words: &str) -> Option<IUIAutomationElement> {
        let mut letters = words.chars();
        let as_a_name: String = letters.next()?.to_uppercase().chain(letters).collect();
        unsafe {
            let list = list.GetCurrentPatternAs::<IUIAutomationItemContainerPattern>(UIA_ItemContainerPatternId).ok()?;
            let called = |name: &str| list.FindItemByProperty(None, UIA_NamePropertyId, &VARIANT::from(BSTR::from(name))).ok();
            let row = called(words).or_else(|| called(&as_a_name).filter(|_| as_a_name != words))?;
            if let Ok(row) = row.GetCurrentPatternAs::<IUIAutomationVirtualizedItemPattern>(UIA_VirtualizedItemPatternId) {
                let _ = row.Realize();
            }
            Some(row)
        }
    }

    /// Get the app to scroll to this, if it knows how.
    fn scrolls_there(&self, el: &IUIAutomationElement, until: Instant) -> Option<()> {
        // The words in a row may not know how to get there, but then the row does, or the list.
        let walker = unsafe { self.uia.ControlViewWalker() }.ok()?;
        let (mut row, mut inside): (_, Option<IUIAutomationElement>) = (el.clone(), None);
        for _ in 0..3 {
            if Instant::now() >= until {
                return None;
            }
            let knows_how = unsafe { row.GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId) };
            if let Ok(knows_how) = knows_how {
                // Some do it, and are late to say so.
                let _ = unsafe { knows_how.ScrollIntoView() };
                return Some(());
            }
            let is_in = |list: HWND| scroll_list_box(list, &unsafe { inside.as_ref()?.CurrentName() }.ok()?.to_string());
            if unsafe { row.CurrentNativeWindowHandle() }.ok().and_then(is_in).is_some() {
                return Some(());
            }
            let around = unsafe { walker.GetParentElement(&row) }.ok()?;
            inside = Some(std::mem::replace(&mut row, around));
        }
        None
    }

    /// Where something is when it can be seen and lies still.
    fn lies_still(&self, el: &IUIAutomationElement, window: HWND, self_pid: u32, until: Instant) -> Option<RECT> {
        const TO_SCROLL: Duration = Duration::from_millis(900);
        let mut w = RECT::default();
        unsafe { GetWindowRect(window, &mut w) }.ok()?;
        let (until, mut before) = (until.min(Instant::now() + TO_SCROLL), None);
        while Instant::now() < until {
            std::thread::sleep(KNOWS);
            let shown = unsafe { el.CurrentIsOffscreen() }.is_ok_and(|off| !off.as_bool());
            let now = unsafe { el.CurrentBoundingRectangle() }.ok().filter(|r| shown && size(r) > 0 && overlaps(r, &w));
            if now.is_some() && now == before {
                // What is only there for those who can't see is a pixel wide, and something may lie
                // over it, such as a question about cookies.
                let is_seen = |r: &RECT| r.right - r.left > A_LITTLE && r.bottom - r.top > A_LITTLE && self.place_on(el, r, window, self_pid, until).is_some();
                return now.filter(is_seen);
            }
            before = now;
        }
        None
    }

    /// The same as `collect`, but a window is only asked once for the same thing in each search.
    fn ask_once(&self, window: HWND, any: &[&str], things: &mut Vec<Named>, elements: &mut Vec<(IUIAutomationElement, HWND)>) -> bool {
        let question = (window.0 as isize, any.join("\n"));
        if !self.told.borrow().contains_key(&question) {
            let (mut found, mut those) = (Vec::new(), Vec::new());
            if !self.collect(window, any, &mut found, &mut those) {
                return false;
            }
            self.told.borrow_mut().insert(question.clone(), found.into_iter().zip(those.into_iter().map(|(el, _)| el)).collect());
        }
        for (thing, el) in self.told.borrow().get(&question).into_iter().flatten() {
            things.push(thing.clone());
            elements.push((el.clone(), window));
        }
        true
    }

    /// Everything in a window with any of these in its name. Returns whether the window told.
    fn collect(&self, window: HWND, any: &[&str], things: &mut Vec<Named>, elements: &mut Vec<(IUIAutomationElement, HWND)>) -> bool {
        let Ok(root) = (unsafe { self.uia.ElementFromHandle(window) }) else { return false };
        self.collect_in(&root, window, any, None, things, elements)
    }

    /// The same in a part of a window. With `hidden` words, only what can't be seen and has those
    /// as its whole name, such as further down in a list.
    fn collect_in(&self, root: &IUIAutomationElement, window: HWND, any: &[&str], hidden: Option<&str>, things: &mut Vec<Named>, elements: &mut Vec<(IUIAutomationElement, HWND)>) -> bool {
        let look = || -> windows::core::Result<_> {
            unsafe { root.FindAllBuildCache(TreeScope_Descendants, &self.named(any, hidden)?, &self.what_to_read()?) }
        };
        if self.only_read.get() {
            return false;
        }
        let Ok(list) = look() else { return false };
        // A list may have thousands of rows called “Faktura” and a number, and only one of them is it.
        let most = if hidden.is_some() { 20_000 } else { 400 };
        let is_it = |name: &str| hidden.is_none_or(|words| unlike(words, name).is_some_and(|u| u <= SAME));
        for i in 0..unsafe { list.Length() }.unwrap_or(0).min(most) {
            unsafe {
                let Ok(el) = list.GetElement(i) else { continue };
                let (Ok(name), Ok(ct), Ok(rect)) =
                    (el.CachedName(), el.CachedControlType(), el.CachedBoundingRectangle())
                else {
                    continue;
                };
                // Panels and lists have names too, but nobody means all of one.
                let name = name.to_string();
                if (is_clickable(ct) || ct == UIA_TextControlTypeId || ct == UIA_ImageControlTypeId) && is_it(&name) {
                    things.push(Named { name, kind: ct, rect });
                    elements.push((el, window));
                }
            }
        }
        true
    }

    /// Every box to tick that can be seen.
    fn boxes(&self, windows: &[HWND]) -> Vec<(Named, IUIAutomationElement, HWND)> {
        self.shown(windows, &[UIA_CheckBoxControlTypeId, UIA_RadioButtonControlTypeId])
    }

    /// Everything of these kinds that can be seen.
    fn shown(&self, windows: &[HWND], kinds: &[UIA_CONTROLTYPE_ID]) -> Vec<(Named, IUIAutomationElement, HWND)> {
        let look = |window: HWND| -> windows::core::Result<Vec<(Named, IUIAutomationElement, HWND)>> {
            unsafe {
                let is = |kind: &UIA_CONTROLTYPE_ID| self.uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(kind.0));
                let mut any = is(&kinds[0])?;
                for kind in &kinds[1..] {
                    any = self.uia.CreateOrCondition(&any, &is(kind)?)?;
                }
                let shown = self.uia.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(false))?;
                let root = self.uia.ElementFromHandle(window)?;
                let list = root.FindAllBuildCache(TreeScope_Descendants, &self.uia.CreateAndCondition(&any, &shown)?, &self.what_to_read()?)?;
                let read = |i: i32| -> windows::core::Result<_> {
                    let el = list.GetElement(i)?;
                    Ok((Named { name: el.CachedName()?.to_string(), kind: el.CachedControlType()?, rect: el.CachedBoundingRectangle()? }, el, window))
                };
                Ok((0..list.Length()?.min(400)).filter_map(|i| read(i).ok()).collect())
            }
        };
        windows.iter().filter(|_| !self.only_read.get()).flat_map(|window| look(*window).unwrap_or_default()).collect()
    }

    /// Things that can be seen, are no field for a password, and have any of these in their name.
    /// The most telling word finds it however the rest is written. Those that can't be seen need
    /// the numbers in the words (`hidden`) too: every row may be a “Faktura”, and Windows tells
    /// much quicker which ones have “1450” in them.
    fn named(&self, any: &[&str], hidden: Option<&str>) -> windows::core::Result<IUIAutomationCondition> {
        let like = PropertyConditionFlags(
            PropertyConditionFlags_IgnoreCase.0 | PropertyConditionFlags_MatchSubstring.0,
        );
        unsafe {
            let one = |word: &str| self.uia.CreatePropertyConditionEx(UIA_NamePropertyId, &VARIANT::from(BSTR::from(word)), like);
            let (first, others) = any.split_first().unwrap_or((&"", &[]));
            let mut named = one(first)?;
            for word in others {
                named = self.uia.CreateOrCondition(&named, &one(word)?)?;
            }
            // Without how many there are, as in “Inkorg (3)”. That may be another number by now.
            for number in numbers_in(&hidden.map(plain).unwrap_or_default()) {
                named = self.uia.CreateAndCondition(&named, &one(number)?)?;
            }
            let shown = self.uia.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(hidden.is_some()))?;
            let open = self.uia.CreatePropertyCondition(UIA_IsPasswordPropertyId, &VARIANT::from(false))?;
            self.uia.CreateAndCondition(&named, &self.uia.CreateAndCondition(&shown, &open)?)
        }
    }

    fn what_to_read(&self) -> windows::core::Result<IUIAutomationCacheRequest> {
        unsafe {
            let cache = self.uia.CreateCacheRequest()?;
            for property in [UIA_NamePropertyId, UIA_ControlTypePropertyId, UIA_BoundingRectanglePropertyId] {
                cache.AddProperty(property)?;
            }
            Ok(cache)
        }
    }

    /// Those that a click can get to, and where on them. They are asked about from
    /// the nearest one, until the rest are too far away to be meant instead.
    fn reached(
        &self,
        mut whole: Vec<usize>,
        things: &[Named],
        elements: &[(IUIAutomationElement, HWND)],
        &Search { self_pid, scale, .. }: &Search,
        at: Option<POINT>,
        reach: f64,
    ) -> Vec<(usize, POINT)> {
        let far = |i: usize| at.map_or(0.0, |at| away(&things[i].rect, at.x, at.y));
        if let Some(at) = at {
            whole.retain(|i| within(&things[*i].rect, at.x, at.y, reach));
            whole.sort_by(|a, b| far(*a).total_cmp(&far(*b)));
        }
        // A page may have a hundred hidden ones. After a while only the first guess counts.
        let until = Instant::now() + Duration::from_millis(600);
        let mut reached: Vec<(usize, POINT)> = Vec::new();
        for i in whole {
            let room = AS_NEAR.max(reach * IN_A_ROW * ACROSS) * scale;
            if let Some((first, _)) = reached.first().filter(|(first, _)| far(i) - far(*first) >= room) {
                // One more in the same row makes it doubtful, unless the place is right at the first.
                let another = |i: usize| in_a_row(&things[*first].rect, &things[i].rect) && !overlaps(&things[*first].rect, &things[i].rect);
                let right_at_it = at.is_none_or(|at| is_beside(&things[*first].rect, at.x, at.y, scale));
                if right_at_it || !another(i) || reached.iter().any(|(i, _)| another(*i)) {
                    continue;
                }
            }
            let (el, window) = &elements[i];
            if let Some(place) = self.place_on(el, &things[i].rect, *window, self_pid, until) {
                reached.push((i, place));
            }
        }
        reached
    }

    /// Somewhere on a thing where a click really gets to it. Half of it may be
    /// outside the window, and a link that goes on over two lines has nothing in
    /// its middle.
    fn place_on(&self, el: &IUIAutomationElement, r: &RECT, window: HWND, self_pid: u32, until: Instant) -> Option<POINT> {
        let mut w = RECT::default();
        unsafe { GetWindowRect(window, &mut w) }.ok()?;
        let r = RECT {
            left: r.left.max(w.left),
            top: r.top.max(w.top),
            right: r.right.min(w.right),
            bottom: r.bottom.min(w.bottom),
        };
        let (wide, high) = (r.right - r.left, r.bottom - r.top);
        if wide < 1 || high < 1 {
            return None;
        }
        let guesses = is_browser(window);
        let (dx, dy) = (wide.min(24) / 2, high.min(16) / 2);
        let (left, right, top, bottom) = (r.left + dx, r.right - 1 - dx, r.top + dy, r.bottom - 1 - dy);
        let corners = [(left, top), (right, bottom), (left, bottom), (right, top)].map(|(x, y)| POINT { x, y });
        let reached = |place: &POINT| {
            self.can_be_reached(el, window, *place, self_pid)
                || (guesses && Instant::now() < until && self.surely_reached(el, window, *place, self_pid))
        };
        // In the middle of an open folder is one of its files.
        let name = unsafe { el.CachedName() }.map(|n| n.to_string()).unwrap_or_default();
        let another = |place: &POINT| {
            let there = self.here(self_pid, *place).filter(|there| !there.field() && !there.name.trim().is_empty());
            there.is_some_and(|there| unlike(&name, &there.name).is_none() && !plain(&name).contains(&plain(&there.name)))
        };
        let places = || [middle(&r)].into_iter().chain(corners);
        let first = places().find(reached)?;
        if !another(&first) {
            return Some(first);
        }
        places().find(|place| reached(place) && !another(place)).or(Some(first))
    }

    /// The same as `can_be_reached`, but not only as a browser's guess.
    fn surely_reached(&self, el: &IUIAutomationElement, window: HWND, at: POINT, self_pid: u32) -> bool {
        if is_browser(window) {
            let _ = unsafe { self.uia.ElementFromPoint(at) };
            std::thread::sleep(KNOWS);
        }
        self.can_be_reached(el, window, at, self_pid)
    }

    /// Nothing covers it there. Glide's own windows let its clicks through.
    fn can_be_reached(&self, el: &IUIAutomationElement, window: HWND, at: POINT, self_pid: u32) -> bool {
        unsafe {
            let Ok(walker) = self.uia.ControlViewWalker() else { return false };
            let top = GetAncestor(WindowFromPoint(at), GA_ROOT);
            if owner_of(top) == self_pid {
                return true;
            }
            if top != window {
                return false;
            }
            let Ok(hit) = self.uia.ElementFromPoint(at) else {
                return false;
            };
            // The thing itself, or something on it such as its text.
            let mut cur = Some(hit.clone());
            for _ in 0..8 {
                let Some(node) = cur else { break };
                if compare_elements(&self.uia, &node, el) {
                    return true;
                }
                cur = walker.GetParentElement(&node).ok();
            }
            // Or the button around a text, but never just a page or a panel around it.
            let around = walker.GetParentElement(el).is_ok_and(|parent| compare_elements(&self.uia, &parent, &hit));
            around && hit.CurrentControlType().is_ok_and(is_clickable)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, w: i32, h: i32) -> RECT {
        RECT { left, top, right: left + w, bottom: top + h }
    }

    fn thing(name: &str, clickable: bool, left: i32, top: i32) -> Named {
        let kind = if clickable { UIA_ButtonControlTypeId } else { UIA_TextControlTypeId };
        Named { name: name.into(), kind, rect: rect(left, top, 80, 30) }
    }

    #[test]
    fn a_part_of_a_name_never_pulls_a_click_far_away() {
        // The AI points right at a close button that is called “Stäng”.
        let page = [
            thing("Budget - Microsoft Excel", true, 245, 100),
            thing("Adress- och sökfält", true, 233, 100),
            thing("Inställningar för cookies", true, 346, 100),
            thing("Avancerade inställningar", true, 140, 100),
        ];
        for words in ["X", "Sök", "Inställningar", "Av"] {
            assert!(with_whole_name(&page, words, true, SAME).is_empty(), "{words}");
            assert_eq!(with_name_like(&page[..3], words, 100, 110, 1.0), None, "{words}");
        }
        // Not even right beside it, for a letter or two.
        assert_eq!(with_name_like(&page, "Av", 130, 110, 1.0), None);
        assert_eq!(with_name_like(&page, "Avancerade", 130, 110, 1.0), Some(3));
    }

    #[test]
    fn a_text_or_a_heading_never_wins_over_the_real_thing() {
        let page = [
            thing("Meddelanden", false, 100, 100),
            thing("Meddelanden", true, 300, 100),
            thing("Kom ihåg mig", false, 100, 200),
        ];
        assert_eq!(with_whole_name(&page, "Meddelanden", true, SAME), [1]);
        // The place is on a tick box without a name, so its text beside it doesn't count.
        assert!(with_whole_name(&page, "Kom ihåg mig", false, SAME).is_empty());
        assert_eq!(with_whole_name(&page, "Kom ihåg mig", true, SAME), [2]);
        // In a menu, the one with every word comes first.
        let menu = [thing("Kopiera", true, 100, 100), thing("Kopiera länk", true, 100, 130)];
        assert_eq!(with_whole_name(&menu, "Kopiera länk", true, EXACT), [1]);
        assert_eq!(with_whole_name(&menu, "Kopiera länk", true, SAME), [0, 1]);
    }

    #[test]
    fn between_two_rows_nobody_can_tell() {
        let rows = [rect(800, 100, 60, 24), rect(800, 140, 60, 24), rect(800, 180, 60, 24)];
        assert_eq!(nearest(&rows, 830, 150, 300.0, 1.0), Pick::One(1), "right on it");
        assert_eq!(nearest(&rows, 790, 152, 300.0, 1.0), Pick::One(1), "just beside it");
        assert_eq!(nearest(&rows, 830, 131, 300.0, 1.0), Pick::Several(2), "between two");
        assert_eq!(nearest(&rows, 830, 131, 300.0, 0.0), Pick::One(0), "unless it was looked at closely");
        assert_eq!(nearest(&rows, 960, 152, 300.0, 1.0), Pick::One(1), "far to the side, in the right row");
        // The same words in the row above, but closer.
        assert_eq!(nearest(&[rect(800, 100, 60, 24), rect(900, 140, 60, 24)], 805, 152, 300.0, 1.0), Pick::Several(2));
        assert_eq!(nearest(&[rect(800, 90, 60, 24), rect(880, 140, 60, 24)], 805, 152, 300.0, 1.0), Pick::Several(2));
        assert_eq!(nearest(&[rect(800, 70, 60, 24), rect(880, 140, 60, 24)], 805, 152, 300.0, 1.0), Pick::One(1));
        assert_eq!(nearest(&rows, 100, 700, 300.0, 1.0), Pick::None);
        // Two in the same row, for an AI that often points a little too far to the side.
        let tabs = [rect(300, 100, 20, 20), rect(500, 100, 20, 20)];
        assert_eq!(nearest(&tabs, 420, 112, 300.0, 1.0), Pick::Several(2));
        assert_eq!(nearest(&tabs, 340, 112, 300.0, 1.0), Pick::One(0));
        assert_eq!(nearest(&tabs, 505, 112, 300.0, 1.0), Pick::One(1));
        // The text on a button and the button aren't two things.
        let button = [rect(500, 500, 60, 25), rect(510, 505, 40, 15)];
        assert_eq!(nearest(&button, 490, 510, 300.0, 1.0), Pick::One(0));
        assert_eq!(nearest(&button, 520, 510, 300.0, 1.0), Pick::One(1));
    }

    #[test]
    fn a_pixel_over_each_other_is_beside_each_other() {
        assert!(!overlaps(&rect(181, 307, 198, 62), &rect(378, 307, 197, 62)), "two cells");
        assert!(overlaps(&rect(181, 307, 198, 62), &rect(196, 316, 79, 44)), "a cell and its button");
        assert!(overlaps(&rect(181, 307, 198, 62), &rect(379, 307, 0, 62)) == overlaps(&rect(379, 307, 0, 62), &rect(181, 307, 198, 62)));
        assert!(overlaps(&rect(100, 100, 40, 40), &rect(110, 120, 2, 2)), "something tiny on it");
        assert!(overlaps(&rect(100, 100, 40, 40), &rect(136, 136, 40, 40)));
    }

    #[test]
    fn a_click_never_lands_on_the_very_edge() {
        let field = rect(100, 100, 200, 30);
        let place = |x, y| {
            let at = off_the_edge(&field, POINT { x, y }, 1.0);
            (at.x, at.y)
        };
        assert_eq!(place(180, 110), (180, 110), "far from the edges it's where the AI points");
        assert_eq!(place(100, 129), (103, 126));
        assert_eq!(place(299, 100), (296, 103));
        // Something tiny is still hit.
        let dot = off_the_edge(&rect(10, 10, 4, 4), POINT { x: 10, y: 13 }, 1.0);
        assert!(holds(&rect(10, 10, 4, 4), dot.x, dot.y) && (dot.x, dot.y) == (11, 12));
    }

    #[test]
    fn words_beside_a_tick_box_are_about_it() {
        let tick = rect(100, 100, 16, 16);
        assert!(stands_beside(&rect(124, 98, 90, 18), &tick, 1.0));
        assert!(stands_beside(&rect(20, 98, 60, 18), &tick, 1.0), "on the other side");
        assert!(!stands_beside(&rect(124, 130, 90, 18), &tick, 1.0), "in the next row");
        assert!(!stands_beside(&rect(300, 98, 90, 18), &tick, 1.0), "further along");
    }

    #[test]
    fn words_beside_a_field_say_what_it_is_for() {
        let field = rect(300, 200, 400, 32);
        assert!(is_label_of(&rect(300, 174, 110, 16), &field, 1.0), "above it");
        assert!(is_label_of(&rect(180, 208, 100, 16), &field, 1.0), "to the left");
        assert!(is_label_of(&rect(310, 208, 100, 16), &field, 1.0), "in it");
        // Those of the fields after it.
        assert!(!is_label_of(&rect(300, 246, 110, 16), &field, 1.0), "below it");
        assert!(!is_label_of(&rect(720, 208, 100, 16), &field, 1.0), "to the right");
        assert!(!is_label_of(&rect(300, 90, 110, 16), &field, 1.0), "a heading further up");
    }

    #[test]
    fn without_a_place_only_a_single_one_is_found() {
        assert_eq!(only(&[]), Pick::None);
        assert_eq!(only(&[rect(10, 10, 60, 25)]), Pick::One(0));
        assert_eq!(only(&[rect(0, 0, 900, 40), rect(10, 10, 60, 20)]), Pick::One(1), "a link in a row");
        assert_eq!(only(&[rect(10, 10, 60, 25), rect(10, 90, 60, 25)]), Pick::Several(2));
        assert_eq!(only(&[rect(10, 10, 0, 25)]), Pick::None, "nobody can see it");
    }
}
