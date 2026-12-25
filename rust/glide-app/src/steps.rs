//! Carrying out a group of steps on the desktop, from the first check to the look
//! at what came of it.
//!
//! 1. The whole group is checked before anything is done (`validate_steps`).
//! 2. Without Allow everything, every click is looked up and weighed, and a person
//!    is asked when it matters. Nothing else can say yes: no time, AI or program.
//! 3. The person goes first. Each step waits for them, and Stop ends it all.
//! 4. A click goes to the thing with the words the AI gave. When it can't be found,
//!    the AI gets a closer look before anything is clicked.
//! 5. Nothing is clicked or typed twice.
//! 6. What the AI hears is what really happened, also when nothing did.
//!
//! All of it blocks, so it runs on a thread of its own.

use crate::config::{AppConfig, ReviewMode};
use crate::desktop::{Desktop, Hands};
use crate::executor::{ApprovalItem, ApprovalPrompt, UiEvent};
use crate::live::View;
use crate::overlay::{AiCursor, OverlayAnnotation, OverlayHandle};
use crate::person::Person;
use crate::servers::{Answer, Awaited, FoundControl, How, InSight, Pane, Pointed, Sight, UiaClient, UiaControlItem};
use crate::theme::WaveMode;
use glide_core::approval::{key_names, visible};
use glide_core::bounds::{guard_key_area, FocusSnapshot, KeyAreaResult};
use glide_core::commands::{is_for_sound, shown_name};
use glide_core::lang::{t, Said};
use glide_core::arrival::Arrival;
use glide_core::look::{Area, Glance, Moves, Patch, Scrolled, Seen, Spot, Stillness, Strip, Windows};
use glide_core::system::{Clicked, FrontApp, MonitorRect, Used, WindowInfo};
use glide_core::validate::{draws, Step};
use glide_core::{said, tf};
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use tokio::sync::{oneshot, Mutex};

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// Tells the window what happens.
#[derive(Clone)]
pub struct Ui {
    tx: std::sync::mpsc::Sender<UiEvent>,
    repaint: Arc<dyn Fn() + Send + Sync>,
}

impl Ui {
    pub fn new(tx: std::sync::mpsc::Sender<UiEvent>, repaint: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { tx, repaint }
    }

    pub fn tell(&self, event: UiEvent) {
        let _ = self.tx.send(event);
        (self.repaint)();
    }

    pub fn status(&self, text: impl Into<String>, wave: WaveMode) {
        self.tell(UiEvent::Status { text: text.into(), wave });
    }

    pub fn ready(&self) {
        self.status(t("Ready", "Redo"), WaveMode::Idle);
    }
}

/// What it takes to do something on the desktop.
#[derive(Clone)]
pub struct Desk {
    pub rt: Handle,
    pub pc: Desktop,
    pub uia: Arc<Mutex<UiaClient>>,
    pub overlay: OverlayHandle,
    /// The window the person works in, also while they use Glide.
    pub last_target: Arc<AtomicU64>,
    /// The screen that Glide looks at.
    pub screen: Arc<AtomicUsize>,
    /// Stop.
    pub cancel: Arc<AtomicBool>,
    pub person: Arc<Person>,
    /// The last text that there was nothing to write in for.
    pub unwritten: Arc<std::sync::Mutex<Option<(String, Instant)>>>,
    pub ui: Ui,
}

/// Where steps come from, which decides whether they ask first (see CLAUDE.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// A built-in command that someone wrote or said. Runs without a question.
    LocalCommand,
    /// The same, for a sentence that they are still saying. It waits for their mouse and keys, but not for their voice.
    Early,
    /// A number that someone picked. Always asks (ASK-11).
    NumberedClick,
    /// A saved workflow. Sensitive steps always ask (ASK-11).
    Workflow,
    Model,
}

/// Steps to do, and what they were planned from.
pub struct Group {
    pub steps: Vec<Step>,
    pub origin: Origin,
    /// Set when it should end without Stop: the person has said something new, or
    /// the AI has taken it back.
    pub over: Arc<AtomicBool>,
    /// What the AI had seen when it asked for them.
    pub seen: Option<View>,
    /// `Voice::heard` when it asked, or when the person answered a question about them.
    pub heard: Arc<AtomicU64>,
    /// How the place of the first click is meant.
    pub look: Look,
    /// What the AI has heard wasn't clicked, and nothing has been done since then.
    pub held_back: Vec<HeldBack>,
    /// It asked for them before it could know what came of the last ones.
    pub too_soon: bool,
    /// See `Outcome::held`.
    pub held: Option<Held>,
    /// What Glide has scrolled to already, instead of a click that the AI asked for, or has only
    /// found in the middle of a longer text.
    pub brought_on: Vec<String>,
    /// The name of what the person asked to have opened, for the first thing that is opened.
    pub to_open: Option<String>,
    /// What Glide did while they still talked, so that isn't done again.
    pub early: Vec<EarlyStep>,
    /// Pinned target for an `Origin::Early` click, re-verified immediately before clicking.
    pub early_target: Option<EarlyTarget>,
    /// Permanent stop flag for this task (never cleared once Stop fires, unlike `desk.cancel`).
    pub stopped: Arc<AtomicBool>,
}

/// Pinned window, screen, name, coordinates, and pixel patch for a speculative early click.
#[derive(Debug, Clone)]
pub struct EarlyTarget {
    pub screen: usize,
    pub window: u64,
    pub name: String,
    pub at: (i32, i32),
    pub patch: Option<Patch>,
}

/// Something that was done while someone still talked, before any AI could ask for it.
#[derive(Debug, Clone, PartialEq)]
pub enum EarlyStep {
    Scroll(EarlyScroll),
    Click(EarlyClick),
}

impl EarlyStep {
    /// What the AI has to know when it sees the screen after it.
    pub fn for_ai(&self) -> String {
        match self {
            Self::Scroll(been) => been.for_ai(),
            Self::Click(been) => been.for_ai(),
        }
    }

    /// They asked for more before the AI could do the first.
    pub fn after(self, mut before: Vec<EarlyStep>) -> Vec<EarlyStep> {
        let new = match (before.pop_if(|last| matches!((last, &self), (Self::Scroll(_), Self::Scroll(_)))), self) {
            (Some(Self::Scroll(last)), Self::Scroll(new)) => Self::Scroll(last.and(new)),
            (_, new) => new,
        };
        before.push(new);
        before
    }
}

/// A click on the only thing that has a name.
#[derive(Debug, Clone, PartialEq)]
pub struct EarlyClick {
    /// What they called it. The name that the app gives it stays on the PC.
    pub said: String,
    pub name: String,
    pub screen: usize,
    /// Something could be seen to come of it.
    pub changed: bool,
}

impl EarlyClick {
    fn for_ai(&self) -> String {
        let shown = visible(&self.said);
        format!("The user has just asked to click “{shown}”, and Glide did that while they talked. This is how it looks after it. Don’t click it again for that. If they ask for more than that, do the rest.")
    }

    /// Whether the AI asks for the same click. It may see it as it was before, so its place says nothing.
    fn is_it(&self, step: &Step) -> bool {
        let letters = |text: &str| {
            let lower = text.trim().to_lowercase();
            let stripped = ["fliken ", "knappen ", "länken ", "tab ", "button ", "link "]
                .into_iter()
                .find_map(|prefix| lower.strip_prefix(prefix))
                .unwrap_or(&lower);
            stripped.chars().filter(|c| c.is_alphanumeric()).collect::<String>()
        };
        let asked = letters(words_of(step).unwrap_or_default());
        let same = |name: &str| {
            let name = letters(name);
            !asked.is_empty() && !name.is_empty() && asked == name
        };
        step.action == "click" && step.screen.is_none_or(|n| n as usize == self.screen + 1) && (same(&self.name) || same(&self.said))
    }

    fn told(&self) -> Said {
        let shown = visible(&self.said);
        let but = if self.changed { "" } else { ". Nothing on the screen had changed right after that" };
        said!("Clicked “{shown}”, while the user was still talking{but}", "Klickade på ”{shown}”")
    }
}

/// How far something was scrolled, and where that could be seen.
#[derive(Debug, Clone, PartialEq)]
pub struct EarlyScroll {
    pub dy: i32,
    window: u64,
    screen: usize,
    /// On that screen, in pixels: left, top, width and height.
    area: [i32; 4],
}

impl EarlyScroll {
    /// What the AI has to know when it sees the page after it.
    fn for_ai(&self) -> String {
        let ((way, _), far) = (up_or_down(self.dy), self.dy.abs());
        format!("The user has just asked to scroll, and Glide did that while they talked: it went {way} by {far}, and this is how it looks after it. Don’t scroll for that again. If they ask for more than that, do the rest.")
    }

    /// They asked for more of it before the AI could do it.
    fn and(self, more: EarlyScroll) -> EarlyScroll {
        let same = (self.window, self.screen, self.dy > 0) == (more.window, more.screen, more.dy > 0);
        EarlyScroll { dy: if same { self.dy + more.dy } else { more.dy }, ..more }
    }

    /// Whether scrolling there would be the same once more. A window may have several lists.
    fn is_it(&self, dy: i32, window: u64, mon: MonitorRect, (x, y): (i32, i32)) -> bool {
        // What is empty along the edges looks the same after it.
        const EDGE: i32 = 48;
        let [left, top, width, height] = self.area;
        let within = |at: i32, from: i32, size: i32| (from - EDGE..from + size + EDGE).contains(&at);
        dy != 0 && self.dy != 0 && (self.dy > 0) == (dy > 0) && (self.window, self.screen) == (window, mon.index) && within(x - mon.x, left, width) && within(y - mon.y, top, height)
    }
}

/// A place that seems to be on another row than the words beside it, or not to be the one with the words. The AI has been
/// told, and when it points there once more, that is what it means.
#[derive(Debug, Clone, PartialEq)]
pub struct Held {
    screen: usize,
    place: (f64, f64),
    beside: String,
}

impl Held {
    /// Whether it's the same place. An AI doesn't give the very same numbers in another picture.
    fn is_it(&self, screen: usize, (x, y): (f64, f64), beside: &str) -> bool {
        const MOST: f64 = 8.0;
        self.screen == screen && self.beside == beside && (self.place.0 - x).abs() <= MOST && (self.place.1 - y).abs() <= MOST
    }
}

/// How the place of a click is meant, when the AI got to see more before it asked for
/// the same click again.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Look {
    /// As any other.
    #[default]
    Far,
    /// It had to look again. Something that always moves can be clicked now.
    Again,
    /// It pointed in an enlarged picture, so the click goes just there.
    Closely,
    /// The same, and this is the place that it gave, if it meant the whole screen.
    Enlarged(f64, f64),
    /// It has other words for it now, so nobody knows which of the pictures its place is
    /// in. This is where it would be in the enlarged one.
    /// The last tells whether that is where it pointed before it got that picture.
    Either(f64, f64, bool),
}

/// A click that wasn't done, because the thing is grey or its place has changed. An app may be wrong, and
/// something beside it may change all the time, so the same reason doesn't hold it back again.
#[derive(Debug, Clone)]
pub struct HeldBack {
    /// Where it would have gone, and all of the thing there if that is known: left, top, width and height.
    at: (i32, i32),
    thing: Option<[i32; 4]>,
    /// It's grey. Otherwise it may be another thing than the AI means.
    pub grey: bool,
    /// The click with its place on the screen, and how that was meant.
    pub step: Step,
    pub look: Look,
}

impl Group {
    /// Steps that the person asked for themselves.
    pub fn of(origin: Origin, steps: Vec<Step>) -> Self {
        Self { steps, origin, over: Default::default(), seen: None, heard: Arc::new(AtomicU64::new(u64::MAX)), look: Look::Far, held_back: Vec::new(), too_soon: false, held: None, brought_on: Vec::new(), to_open: None, early: Vec::new(), early_target: None, stopped: Default::default() }
    }
}

/// What came of a group.
#[derive(Default)]
pub struct Outcome {
    /// What was done and how it went, in order.
    pub said: Vec<Said>,
    /// The steps that really were done.
    pub done: Vec<Step>,
    /// Something went wrong, so the rest wasn't done.
    pub failed: bool,
    /// The person said something new, so the rest wasn't done.
    pub new_words: bool,
    /// The screen it ended on.
    pub screen: usize,
    /// The screens that something was done on, or was to be done on.
    pub used: Vec<usize>,
    /// The AI sees several, so it has to hear which one something is about.
    sees_all: bool,
    /// The window of what was opened last.
    pub window: Option<u64>,
    /// A click that waits until the AI has had a closer look.
    pub closer: Option<(Step, Option<Area>)>,
    /// And this holds it back only once.
    pub held_back: Option<HeldBack>,
    /// It waits because of where the words are. That only holds back this place once.
    pub held: Option<Held>,
    /// What was clicked last was grey.
    pub on_grey: bool,
    /// The app has scrolled to these words, which the AI took for granted could be seen. Or they
    /// can be seen, but only in a longer text.
    pub brought_on: Option<String>,
    /// The name that was heard wrong, when the AI got to know what it may be.
    pub told_of: Option<String>,
    /// What the last step led to, when that was looked for.
    pub effect: Option<Effect>,
    /// Whether the last switch or box to tick that was clicked is on now, if the app told.
    pub on: Option<bool>,
    /// Whether what was to be copied last really was, and how many steps were done by then.
    pub copied: Option<(bool, usize)>,
    /// Some words were waited for. They never came, or the AI has to read whether they say what it wants.
    pub in_vain: bool,
    /// Something went on moving in one place.
    pub still_moves: bool,
    /// Another window came up on another screen, so it ended there.
    came_up: bool,
    /// What was scrolled last, if it could be seen to move.
    pub scrolled: Option<EarlyScroll>,
    /// Some of it had been scrolled before the AI asked for it.
    pub counted_off: bool,
}

/// What could be seen on the screen after a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Nothing,
    /// Only what was clicked looks different, as when a box is ticked.
    OnlyThere,
    Something,
}

impl Outcome {
    /// What the person gets to see.
    pub fn shown(&self) -> String {
        self.said.iter().map(Said::shown).collect::<Vec<_>>().join(" → ")
    }

    /// What the AI gets to hear, in English.
    pub fn for_ai(&self) -> String {
        // When a window has come up somewhere else, that is where Glide has looked last.
        let looked_at = self.used.last().copied().filter(|_| !self.came_up).unwrap_or(self.screen);
        let the_screen = if self.sees_all { format!("screen {}", looked_at + 1) } else { "the screen".into() };
        let mut parts: Vec<String> = self.said.iter().map(|s| s.english.trim_end_matches('.').to_string()).collect();
        parts.extend(match self.effect {
            // Its own line says what came of it. But a click may have been for something else than to copy.
            Some(Effect::Nothing) if self.copied.is_some_and(|(worked, done)| done == self.done.len() && (worked || !self.done.last().is_some_and(|s| clicks(&s.action)))) => None,
            Some(Effect::Nothing) if self.done.last().is_some_and(sounds) => Some("That doesn’t always show on the screen, so don’t press it again to make sure".into()),
            Some(Effect::Nothing) => Some(format!("Nothing on {the_screen} changed after that. If something should have, look at the picture and try another way")),
            Some(Effect::OnlyThere) if self.still_moves => Some("Only what was clicked looks different now, and it’s still moving. If it’s loading, wait".into()),
            Some(Effect::OnlyThere) => Some("Only what was clicked looks different now".into()),
            _ if self.still_moves => Some(format!("Something on {the_screen} is still moving. If it’s loading, wait")),
            _ => None,
        });
        parts.push(String::new());
        parts.join(". ").trim_end().to_string()
    }
}

/// Why a group ended with nothing to go on from.
#[derive(Debug)]
pub enum Ended {
    Stopped,
    /// A person said no, or nothing (ASK-2), or the steps can't be done at all.
    Refused(Said),
}

/// Why a group ends before its last step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ends {
    Stop,
    NewWords,
    /// The person clicked or wrote somewhere themselves.
    TookOver,
    Denied,
}

/// Whether to go on with the next step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    Go,
    /// The rest was planned for something else than what is on the screen now.
    LookFirst,
}

/// How long to wait for the screen: for something to begin, for it to have been
/// still, and at the most.
#[derive(Clone, Copy)]
struct Pace {
    begin: Duration,
    still: Duration,
    most: Duration,
    /// What it leads to may come after something small that shows at once.
    leads_on: bool,
}

/// Before the next step in the same group.
const SHORTLY: Pace = Pace { begin: ms(250), still: ms(130), most: ms(1500), leads_on: false };

/// How long to wait for something to write in.
const FOR_A_FIELD: Duration = ms(2000);

/// Before the AI gets a new picture. A page or an app takes longer than a key.
fn pace_after(step: &Step) -> Option<Pace> {
    let shortly = Pace { begin: ms(300), still: ms(200), ..SHORTLY };
    Some(match step.action.as_str() {
        "open" => Pace { begin: ms(700), still: ms(500), most: ms(5000), leads_on: false },
        "press" if !opens_something(step) => shortly,
        "type" | "scroll" | "move" => shortly,
        action if clicks(action) || matches!(action, "press" | "drag") => {
            let leads_on = action != "press" || keys_of(step) == "enter" || brings_up(&keys_of(step)).is_some();
            Pace { begin: ms(900), still: ms(300), most: ms(3500), leads_on }
        }
        _ => return None,
    })
}

/// Keys that can lead to more than a letter or a step: Enter, Escape, function
/// keys and everything with Ctrl, Alt or Windows.
fn opens_something(step: &Step) -> bool {
    let keys = step.text.as_deref().unwrap_or("");
    let plain = |key: &str| {
        matches!(key, "tab" | "shift" | "left" | "right" | "up" | "down" | "home" | "end" | "pageup" | "pagedown" | "backspace" | "delete" | "space" | "plus")
            || is_for_sound(key)
            || key.chars().count() == 1
    };
    step.action != "press" || !keys.split('+').all(plain)
}

pub fn clicks(action: &str) -> bool {
    matches!(action, "click" | "double_click" | "right_click")
}

/// Keys that take someone to a place that is known: a new document or tab, the
/// address bar or a search field.
fn makes_a_place(step: &Step) -> bool {
    let keys = glide_core::commands::normalize_shortcut(step.text.as_deref().unwrap_or(""));
    let Some(key) = keys.strip_prefix("ctrl+").or_else(|| keys.strip_prefix("primary+")) else { return false };
    step.action == "press" && matches!(key, "n" | "t" | "l" | "f" | "k" | "e")
}

/// Keys that ask for a dialog or a box to write in, and keys that make something new. Text
/// that comes before either of them is up ends up in what was there before. In a Swedish
/// Word, Ctrl+F makes the text bold, and then there is nothing to wait for.
fn brings_up(keys: &str) -> Option<Brings> {
    let keys = plain(keys);
    let (held, key) = keys.rsplit_once('+').unwrap_or(("", &keys));
    match (held, key) {
        ("ctrl" | "ctrl+shift" | "shift+ctrl", "s") | ("ctrl", "o" | "p" | "f" | "h" | "g" | "k") | ("", "f12") | ("meta", "r") => {
            Some(Brings::ADialog)
        }
        ("ctrl" | "ctrl+shift" | "shift+ctrl", "n") | ("ctrl", "t" | "r") | ("", "meta") | ("meta", "s" | "q" | "e" | "i") => {
            Some(Brings::SomethingNew)
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Brings {
    ADialog,
    SomethingNew,
}

/// Whether a step changes the volume, or starts or stops what is played. An AI has many names
/// for those keys.
pub fn sounds(step: &Step) -> bool {
    step.action == "press" && step.text.as_deref().is_some_and(|keys| is_for_sound(&plain(keys)))
}

/// Whether it turns the volume up or down.
pub fn turns_the_volume(step: &Step) -> bool {
    step.action == "press" && matches!(plain(step.text.as_deref().unwrap_or("")).as_str(), "volumeup" | "volumedown")
}

fn pressed(keys: &str) -> Said {
    let names = key_names(keys);
    Said { english: format!("Pressed {}", names.english), swedish: format!("Tryckte {}", names.swedish) }
}

/// Whether a step pastes what has been copied.
pub fn pastes(step: &Step) -> bool {
    step.action == "press" && matches!(keys_of(step).as_str(), "ctrl+v" | "ctrl+shift+v")
}

/// Whether a step may paste, with keys or from a menu.
pub fn may_paste(step: &Step) -> bool {
    pastes(step) || (step.action == "press" && keys_of(step) == "ctrl+alt+v") || is_called(step, None, &["klistra", "paste"])
}

/// Whether some steps only mark something and copy it, so that they can be done once more when nothing was copied. A
/// click counts when it's right before the keys that copy, or is on “Kopiera länk” and the like.
pub fn copied_again(steps: &[Step]) -> bool {
    let copies = |s: &Step| s.action == "press" && matches!(keys_of(s).as_str(), "ctrl+c" | "ctrl+x" | "ctrl+shift+c");
    let marks = |s: &Step| moves_in_text(s) && !keys_of(s).ends_with("backspace") && !keys_of(s).ends_with("delete");
    let can_be = |(i, s): (usize, &Step)| match s.action.as_str() {
        _ if s.effect.as_deref().is_some_and(|effect| effect != "none") => false,
        "double_click" | "drag" | "wait" => true,
        "click" => is_to_copy(s, None) || steps.get(i + 1).is_some_and(copies),
        _ => copies(s) || marks(s),
    };
    steps.iter().enumerate().all(can_be)
}

/// The steps that the AI only takes before what it wants, as it's told to when something is grey: it waits, or leaves
/// a box with Tab. And then the rest.
pub fn only_waits(steps: &[Step]) -> (&[Step], &[Step]) {
    let is_first = |s: &Step| s.action == "wait" || (s.action == "press" && keys_of(s) == "tab");
    steps.split_at(steps.iter().take_while(|s| is_first(s)).count())
}

/// Whether a step copies what is marked, or cuts it out.
fn copies(step: &Step, app: &str) -> bool {
    let copies = |keys: &str| match keys {
        "ctrl+c" | "ctrl+x" => true,
        // In File Explorer that is where a file is. In a browser those keys do something else.
        "ctrl+shift+c" => glide_core::controls::is_a_terminal(app) || app.eq_ignore_ascii_case("explorer.exe"),
        _ => false,
    };
    step.action == "press" && copies(&keys_of(step))
}

/// Whether something is clicked that has one of these words first in its name, such as “Kopiera länk”.
fn is_called(step: &Step, name: Option<&str>, words: &[&str]) -> bool {
    let first = |name: &str| name.split(|c: char| !c.is_alphanumeric()).find(|word| !word.is_empty()).map(str::to_lowercase);
    clicks(&step.action) && [words_of(step), name].into_iter().flatten().filter_map(first).any(|word| words.contains(&word.as_str()))
}

/// Whether something is clicked that copies something, such as “Kopiera länk”. “Copy of Budget” is only a name.
fn is_to_copy(step: &Step, name: Option<&str>) -> bool {
    let is_a_copy = [words_of(step), name].into_iter().flatten().any(|name| name.to_lowercase().starts_with("copy of"));
    !is_a_copy && is_called(step, name, &["kopiera", "copy"])
}

/// What becomes of what is copied in a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pasted {
    Not,
    /// In the same window.
    Here,
    Elsewhere,
}

impl Pasted {
    /// `after` is the steps after the one that copies, and `points_beside` tells whether one of them points in
    /// another window.
    fn by(after: &[Step], points_beside: impl Fn(&Step) -> bool) -> Self {
        // A picture of the screen is copied, too.
        let Some(n) = after.iter().take_while(|s| s.action != "copy_region").position(may_paste) else { return Self::Not };
        let stays = |s: &Step| match s.action.as_str() {
            "open" | "switch_screen" => false,
            "press" => matches!(keys_of(s).as_str(), "enter" | "escape") || !may_go_anywhere(&keys_of(s)),
            _ => !points_beside(s),
        };
        if after[..=n].iter().all(stays) { Self::Here } else { Self::Elsewhere }
    }
}

/// Keys that mark or move in a text, for something that is written over it or beside it.
fn moves_in_text(step: &Step) -> bool {
    let keys = plain(step.text.as_deref().unwrap_or(""));
    step.action == "press" && matches!(keys.trim_start_matches("ctrl+").trim_start_matches("shift+"), "a" | "home" | "end" | "backspace" | "delete") && keys != "a"
}

/// Whether text comes next, typed or pasted, maybe after what is there has been marked.
fn text_comes(steps: &[Step]) -> bool {
    let next = steps.iter().filter(|s| !draws(&s.action)).find(|s| !moves_in_text(s));
    next.is_some_and(|s| s.action == "type" || pastes(s))
}

/// A shortcut in the one way that Glide compares them.
fn plain(keys: &str) -> String {
    glide_core::commands::normalize_shortcut(keys).replace("primary", "ctrl")
}

fn keys_of(step: &Step) -> String {
    plain(step.text.as_deref().unwrap_or(""))
}

fn has_mod(keys: &str, m: &str) -> bool {
    keys.split('+').any(|part| part == m)
}

fn main_key(keys: &str) -> &str {
    keys.rsplit('+').next().unwrap_or(keys)
}

/// Keys after which another program may rightly be in front.
fn may_go_anywhere(keys: &str) -> bool {
    let keys = plain(keys);
    has_mod(&keys, "meta")
        || (has_mod(&keys, "alt") && main_key(&keys) == "tab")
        || matches!(keys.as_str(), "enter" | "escape" | "alt+f4")
}

/// These are for Windows itself and work from any window. But with an arrow, they move the one in front.
fn for_windows(keys: &str) -> bool {
    let keys = plain(keys);
    let moves_a_window = has_mod(&keys, "meta") && ["left", "right", "up", "down"].contains(&main_key(&keys));
    (has_mod(&keys, "meta") && !moves_a_window) || (has_mod(&keys, "alt") && main_key(&keys) == "tab")
}

/// Whether the keyboard may be somewhere else after a step.
fn leads_keys(step: &Step) -> bool {
    let keys = step.text.as_deref().unwrap_or("");
    clicks(&step.action) || matches!(step.action.as_str(), "open" | "drag") || (step.action == "press" && (may_go_anywhere(keys) || brings_up(keys).is_some()))
}

/// Whether a step is about something on a screen. Keys go to where the keyboard is, and `open` finds a
/// screen by itself.
pub fn has_a_place(step: &Step) -> bool {
    !matches!(step.action.as_str(), "open" | "press" | "type")
}

/// How many of the AI's steps fit the picture it has seen. After something is
/// opened or the screen is switched, a place in that picture is a guess, and so is
/// where text ends up. Those steps wait for a new look. A drawing waits after
/// anything that can change what is on the screen.
pub fn steps_it_has_seen(steps: &[Step]) -> usize {
    let (mut moved_on, mut nowhere_to_write, mut touched, mut starts) = (false, false, false, false);
    // Keys go to the window in front on the screen that the AI has seen.
    let mut switched = false;
    for (i, s) in steps.iter().enumerate() {
        if draws(&s.action) {
            if touched {
                return i;
            }
            continue;
        }
        touched |= !matches!(s.action.as_str(), "move" | "copy_region");
        let does_something = matches!(s.text.as_deref(), Some("enter" | "space" | "delete" | "backspace"));
        switched = s.action == "switch_screen" || (switched && s.action != "open");
        match s.action.as_str() {
            "press" | "type" if switched => return i,
            "press" if nowhere_to_write && does_something => return i,
            "open" => (moved_on, nowhere_to_write) = (true, true),
            "switch_screen" => moved_on = true,
            "click" | "double_click" | "right_click" | "drag" | "move" | "scroll" if moved_on && s.x.is_some() => return i,
            "click" | "double_click" | "right_click" | "drag" if moved_on => return i,
            "press" if makes_a_place(s) => nowhere_to_write = false,
            // Enter in the Start menu opens something, just as `open` does.
            "press" if starts && s.text.as_deref() == Some("enter") => (moved_on, nowhere_to_write, starts) = (true, true, false),
            "press" => {
                let keys = s.text.as_deref().unwrap_or("");
                starts = keys.starts_with("meta") || (starts && keys != "escape");
            }
            "type" if nowhere_to_write => return i,
            _ => {}
        }
    }
    steps.len()
}

/// Whether to ask first (see “Asking first” in CLAUDE.md). A step that can't do
/// any harm never asks.
fn step_needs_approval(origin: Origin, review: ReviewMode, allow_all: bool, step: &Step, cost: Option<&str>) -> bool {
    if allow_all {
        return false;
    }
    let reviewable = glide_core::controls::needs_review(&step.action, step.text.as_deref());
    match origin {
        Origin::LocalCommand | Origin::Early => false,
        Origin::NumberedClick => true,
        Origin::Workflow => reviewable && (cost.is_some() || review == ReviewMode::All),
        Origin::Model => {
            reviewable
                && match review {
                    ReviewMode::Never => false,
                    ReviewMode::Matters => cost.is_some(),
                    ReviewMode::All => true,
                }
        }
    }
}

/// What a step may lead to that matters, when keys go to `app`.
fn cost_of(s: &Step, has_item: bool, name: Option<&str>, app: Option<&str>) -> Option<&'static str> {
    glide_core::controls::needs_review(&s.action, s.text.as_deref())
        .then(|| glide_core::controls::classify_cost(&s.action, s.effect.as_deref(), s.text.as_deref(), has_item, name, app))
        .flatten()
}

/// The words on what the AI wants to click or show, if it gave any that can be
/// looked for.
pub fn words_of(s: &Step) -> Option<&str> {
    let words = s.target.as_deref()?.trim();
    let named = clicks(&s.action) || matches!(s.action.as_str(), "circle" | "box" | "arrow" | "drag" | "move" | "scroll" | "wait");
    let enough = words.chars().any(char::is_alphanumeric) || (clicks(&s.action) && !words.is_empty());
    (named && enough && words.chars().count() <= 120).then_some(words)
}

/// What stands beside the thing that is meant, when several have the same words.
pub fn beside_of(s: &Step) -> &str {
    let beside = s.beside.as_deref().unwrap_or("").trim();
    let enough = beside.chars().any(char::is_alphanumeric) && beside.chars().count() <= 121;
    if enough { beside } else { "" }
}

/// The place that a step is about, in thousandths. An AI fills in zeros when it
/// hasn't looked for it.
fn place_of(s: &Step) -> Option<(f64, f64)> {
    let place = match s.action.as_str() {
        "arrow" => s.to_x.zip(s.to_y),
        "circle" | "box" => s.x.zip(s.y).map(|(x, y)| (x + s.w.unwrap_or(0.0) / 2.0, y + s.h.unwrap_or(0.0) / 2.0)),
        _ => s.x.zip(s.y),
    };
    place.filter(|(x, y)| *x > 0.0 || *y > 0.0)
}

/// Pixels on the desktop, and never outside the screen.
pub fn norm_to_screen_px(mon: MonitorRect, x: f64, y: f64) -> (i32, i32) {
    let px = |at: f64, start: i32, size: i32| start + ((size as f64 * at / 1000.0).round() as i32).clamp(0, (size - 1).max(0));
    (px(x, mon.x, mon.width), px(y, mon.y, mon.height))
}

/// The place on Glide's grid that becomes this pixel again, if it's on this screen.
pub fn screen_px_to_norm(mon: MonitorRect, px: i32, py: i32) -> Option<(f64, f64)> {
    let (x, y) = (px - mon.x, py - mon.y);
    ((0..mon.width).contains(&x) && (0..mon.height).contains(&y))
        .then(|| (x as f64 * 1000.0 / mon.width as f64, y as f64 * 1000.0 / mon.height as f64))
}

/// Put a step on the thing it's meant for.
fn put_on(s: &mut Step, thing: &FoundControl, mon: MonitorRect) {
    let Some((x, y)) = screen_px_to_norm(mon, thing.x, thing.y) else { return };
    match s.action.as_str() {
        "arrow" => (s.to_x, s.to_y) = (Some(x), Some(y)),
        "circle" | "box" => {
            // A little room around it, and never outside the screen.
            let edges = |from: i32, size: i32, start: i32, whole: i32| {
                let low = (from - start - 8).clamp(0, whole);
                let high = (from - start + size + 8).clamp(0, whole);
                let scale = 1000.0 / whole.max(1) as f64;
                (Some(low as f64 * scale), Some((high - low) as f64 * scale))
            };
            (s.x, s.w) = edges(thing.left, thing.width, mon.x, mon.width);
            (s.y, s.h) = edges(thing.top, thing.height, mon.y, mon.height);
        }
        _ => (s.x, s.y) = (Some(x), Some(y)),
    }
}

/// The shape a drawing step makes.
fn annotation(s: &Step) -> Option<OverlayAnnotation> {
    let (x, y) = (s.x?, s.y?);
    Some(match s.action.as_str() {
        "circle" => OverlayAnnotation::Circle { x, y, w: s.w?, h: s.h? },
        "box" => OverlayAnnotation::Box { x, y, w: s.w?, h: s.h? },
        "arrow" => OverlayAnnotation::Arrow { x, y, to_x: s.to_x?, to_y: s.to_y? },
        "label" => OverlayAnnotation::Label { x, y, text: s.text.clone()? },
        _ => return None,
    })
}

/// A few words of it, without hidden characters.
fn short(text: &str) -> String {
    let seen = visible(text.trim()).replace('\n', " ");
    match seen.char_indices().nth(24) {
        Some((end, _)) => format!("{}…", &seen[..end]),
        None => seen,
    }
}

/// What the bar says during a step. Never the AI's own words (ASK-4).
fn progress_text(s: &Step, name: Option<&str>, number: usize, count: usize) -> String {
    let words = s.text.as_deref().unwrap_or("");
    let what = match s.action.as_str() {
        "open" => tf!("Opening {}", "Öppnar {}", short(shown_name(words))),
        action if clicks(action) => match name {
            Some(name) => tf!("Clicking “{}”", "Klickar på ”{}”", short(name)),
            None => t("Clicking", "Klickar").to_string(),
        },
        "type" => t("Typing", "Skriver").to_string(),
        "press" => tf!("Pressing {}", "Trycker {}", key_names(words).shown()),
        "scroll" => t("Scrolling", "Bläddrar").to_string(),
        "drag" => t("Dragging", "Drar").to_string(),
        "move" => t("Pointing", "Pekar").to_string(),
        "switch_screen" => t("Switching screen", "Byter skärm").to_string(),
        "copy_region" => t("Copying a picture", "Kopierar en bild").to_string(),
        "wait" => t("Waiting", "Väntar").to_string(),
        action if draws(action) => t("Drawing", "Ritar").to_string(),
        _ => t("Working", "Arbetar").to_string(),
    };
    if count > 1 {
        tf!("{what} · {number} of {count}", "{what} · {number} av {count}")
    } else {
        what
    }
}

pub fn heard_you() -> Said {
    said!(
        "The person said something new, so the remaining steps weren’t done",
        "Du sa något, så resten av stegen gjordes inte"
    )
}

pub fn no_recording() -> Said {
    said!(
        "Glide can’t record the screen yet. The Snipping Tool in Windows can.",
        "Glide kan inte spela in skärmen än. Det kan Skärmklippverktyget i Windows."
    )
}

/// A step in words, for a question. Hidden characters can be seen in it.
fn describe_step_sanitized(s: &Step) -> String {
    let text = visible(s.text.as_deref().unwrap_or(""));
    let (x, y) = (s.x.unwrap_or(0.0), s.y.unwrap_or(0.0));
    // Only an AI that sees several says which one.
    let on = s.screen.map(|n| tf!(" on screen {n}", " på skärm {n}")).unwrap_or_default();
    match s.action.as_str() {
        "open" => tf!("Open app: {text}", "Öppna: {text}"),
        "press" => tf!("Press keys: {}", "Tryck: {}", key_names(s.text.as_deref().unwrap_or("")).shown()),
        "type" => tf!("Type: “{text}”", "Skriv: ”{text}”"),
        "click" => tf!("Click{on} at ({x:.0}, {y:.0})", "Klicka{on} vid ({x:.0}, {y:.0})"),
        "double_click" => tf!("Double-click{on} at ({x:.0}, {y:.0})", "Dubbelklicka{on} vid ({x:.0}, {y:.0})"),
        "right_click" => tf!("Right-click{on} at ({x:.0}, {y:.0})", "Högerklicka{on} vid ({x:.0}, {y:.0})"),
        "drag" => {
            let (to_x, to_y) = (s.to_x.unwrap_or(0.0), s.to_y.unwrap_or(0.0));
            tf!("Drag{on} from ({x:.0}, {y:.0}) to ({to_x:.0}, {to_y:.0})", "Dra{on} från ({x:.0}, {y:.0}) till ({to_x:.0}, {to_y:.0})")
        }
        "scroll" => match words_of(s).map(visible) {
            Some(words) => tf!("Scroll to: “{words}”", "Bläddra till: ”{words}”"),
            None => tf!("Scroll ({:.0})", "Bläddra ({:.0})", s.dy.unwrap_or(0.0)),
        },
        "copy_region" => t("Copy screen region to clipboard", "Kopiera en bild av skärmen till urklipp").to_string(),
        "switch_screen" => tf!("Switch screen ({})", "Byt skärm ({})", s.screen.unwrap_or(1)),
        "circle" => t("Circle something on the screen", "Ringa in något på skärmen").to_string(),
        "arrow" => t("Point with an arrow", "Peka med en pil").to_string(),
        "label" => tf!("Label: {text}", "Etikett: {text}"),
        "box" => t("Draw a box on the screen", "Rita en ruta på skärmen").to_string(),
        "move" => t("Move the pointer", "Flytta pekaren").to_string(),
        "wait" => t("Wait", "Vänta").to_string(),
        other => tf!("Action: {}", "Steg: {}", visible(other)),
    }
}

/// How far the wheel turns. A small number means notches.
fn wheel(dy: f64) -> i32 {
    let dy = dy.round() as i32;
    if dy.abs() < 30 { dy * 120 } else { dy }
}

/// Which way the wheel turns, in English and in Swedish.
fn up_or_down(dy: i32) -> (&'static str, &'static str) {
    if dy < 0 { ("up", "uppåt") } else { ("down", "nedåt") }
}

/// What a click led to, as the AI hears it.
fn clicked(s: &Step, how: Option<How>) -> Said {
    let (x, y) = (s.x.unwrap_or(0.0), s.y.unwrap_or(0.0));
    let (english, swedish) = match s.action.as_str() {
        "double_click" => ("Double-clicked", "Dubbelklickade"),
        "right_click" => ("Right-clicked", "Högerklickade"),
        _ => ("Clicked", "Klickade"),
    };
    match (words_of(s).map(visible), how) {
        (Some(words), Some(How::Name | How::Text)) => said!("{english} “{words}”", "{swedish} på ”{words}”"),
        (Some(words), Some(How::Beside)) if !beside_of(s).is_empty() => {
            let beside = visible(beside_of(s));
            said!(
                "{english} at ({x:.0}, {y:.0}), beside “{beside}”. It has no name to go by, so check the picture that it was “{words}”",
                "{swedish} på något utan namn vid ”{beside}”"
            )
        }
        (Some(words), Some(How::Like)) => said!(
            "{english} something called almost “{words}” at ({x:.0}, {y:.0})",
            "{swedish} på något som nästan heter ”{words}” vid ({x:.0}, {y:.0})"
        ),
        (Some(words), _) => said!(
            "{english} at ({x:.0}, {y:.0}). It couldn’t be told that this is “{words}”, so check the picture",
            "{swedish} vid ({x:.0}, {y:.0}). Det gick inte att se att det är ”{words}”, så titta på bilden"
        ),
        (None, _) => said!("{english} at ({x:.0}, {y:.0})", "{swedish} vid ({x:.0}, {y:.0})"),
    }
}

/// What the AI hears about text, also when only the first part of it was typed.
fn typed(text: &str, bytes: usize) -> Said {
    let (all, done) = (text.chars().count(), text[..bytes].chars().count());
    if done == all {
        return said!("Typed {all} characters", "Skrev {all} tecken");
    }
    let from = text[..bytes].char_indices().rev().nth(23).map_or(0, |(i, _)| i);
    let end = visible(&text[from..bytes]);
    said!(
        "Typed {done} of {all} characters, up to “…{end}”. The rest isn’t typed",
        "Skrev {done} av {all} tecken"
    )
}

/// Where a click goes.
#[derive(Debug, Clone)]
struct Aimed {
    at: (i32, i32),
    /// The thing's own name, for the person.
    name: Option<String>,
    /// How it was found. `None` when only the AI's place says that it's there.
    how: Option<How>,
    /// It's in a menu.
    menu: bool,
    /// It can't be used now.
    grey: bool,
    /// Whether it's on, for a switch or a box to tick.
    on: Option<bool>,
    /// Where all of it is: left, top, width and height.
    area: Option<[i32; 4]>,
}

impl Aimed {
    fn on(thing: &FoundControl) -> Self {
        Self {
            name: Some(clean(thing)).filter(|name| !name.is_empty()),
            how: Some(thing.how),
            menu: thing.menu,
            grey: thing.grey,
            on: thing.on,
            area: Some([thing.left, thing.top, thing.width, thing.height]),
            ..Self::at((thing.x, thing.y))
        }
    }

    /// A place that nobody can tell more about.
    fn at(at: (i32, i32)) -> Self {
        Self { at, name: None, how: None, menu: false, grey: false, on: None, area: None }
    }
}

/// A switch or a box to tick that has been clicked, until someone has looked at what came of it.
struct Switched {
    at: (i32, i32),
    was_on: bool,
    /// What it looked like.
    looked: Option<Patch>,
    /// How far up it begins, and how high it is.
    rows: (i32, i32),
    /// What the AI calls it, and which line in `Outcome::said` is about it.
    words: String,
    line: usize,
}

/// Where the AI pointed, and where the words are that tell which one it means, if that is clear.
#[derive(Clone, Copy)]
struct Mark {
    pointed: (i32, i32),
    at: Option<(i32, i32)>,
}

enum Aim {
    At(Aimed),
    /// Nothing is clicked. The AI hears why, and gets a closer look when it helps.
    Not(Said, Option<Area>),
}

/// What everything looked like when the person was asked, and where each click
/// would go.
struct Asked {
    /// What had the keyboard, with places on this screen.
    on: MonitorRect,
    focus: Option<FocusSnapshot>,
    /// One for a click, and two for a drag.
    places: Vec<Vec<Place>>,
}

struct Place {
    at: (i32, i32),
    looks: Option<Patch>,
    /// How the screen looked when this was shown in grey, and all of the thing there: left, top, width and height.
    grey: Option<(Glance, [i32; 4])>,
}

/// An area on the screens as it is on one of them.
fn inside(mon: MonitorRect, [left, top, width, height]: [i32; 4]) -> [i32; 4] {
    [left - mon.x, top - mon.y, width, height]
}

/// Where keys are meant to go. Anyone may bring up another window at any moment, and
/// keys only know the one in front.
#[derive(Debug, Clone, PartialEq)]
enum Keys {
    /// Into the window in front, whichever that is.
    Anywhere,
    /// Into what was opened. It's brought back if something else came up.
    Opened(u64),
    /// Into the window that the AI saw, or that has been written in.
    In(u64),
    /// Into some window of the program that this one belongs to. A click or a key may
    /// bring up a new one.
    Of(String, u64),
}

/// What should have come of the last step before anything can be written.
enum Led {
    /// A click should have given the keyboard to something that can be written in.
    ToAField(BeforeAClick),
    /// Some keys should have brought up something. This is how it was before them, with
    /// two looks at the screen to know what moves all the time.
    To { what: Brings, window: u64, field: Option<String>, looks: Option<(Glance, Glance)>, keys: String },
}

/// How it was just before a click that text comes after.
struct BeforeAClick {
    /// What had the keyboard.
    focus: Option<FocusSnapshot>,
    /// The window in front, and the one that was clicked.
    front: u64,
    clicked_in: u64,
    /// What was clicked is in a menu. That gives the keyboard back to the old text, until the
    /// dialog that it brings up is there.
    in_a_menu: bool,
    /// Its name ends with three dots, so a dialog surely comes up: “Spara som…”.
    dots: bool,
}

/// Looking for some words further down or up in a list, by turning the wheel.
struct Search<'a> {
    words: &'a str,
    at: (i32, i32),
    /// The list that it began in, if the app tells about it. It's still that one when nobody could
    /// tell for once: a web page that only has the rows that can be seen makes new ones all the time.
    list: Option<Pane>,
    /// How far that had come when anyone looked, and the last time that it told.
    pane: Option<Pane>,
    known: Option<Pane>,
    /// What could be seen then, and how much of the list had nothing to read.
    sight: InSight,
    empty: f64,
    /// How many times it has waited for something to read, and nothing came.
    in_vain: usize,
    /// The middle of a longer text doesn't count any more, and whether they have been in one.
    only_whole: bool,
    in_a_text: bool,
    /// When the wheel was turned, if that hasn't shown yet, and the longest that it has taken.
    since: Option<Instant>,
    takes: Duration,
    /// Since when something on the page has moved with the wheel, and not the page itself.
    stands_still: Option<Instant>,
    /// How much of the list one notch of the wheel moves, counted in how much of it that shows. And how
    /// many pixels that is, if only the screen tells.
    one: f64,
    pixels: f64,
    /// Then this is a picture of it from before a turn that hasn't shown yet, and how far the wheel has
    /// turned since. Something there may never stand still, such as a film, and then nobody can measure it.
    unseen: Option<(Strip, i32)>,
    restless: bool,
    /// Where it was before the last turn, how far that should take it, and which way.
    goes: Option<(Pane, f64, i32)>,
    /// Some rows have gone by without a look.
    missed: bool,
    /// The longest that it has taken before something moved on the screen.
    shows: Duration,
    /// When it began, and how long it has waited for the person since then.
    began: Instant,
    waited: Duration,
}

impl<'a> Search<'a> {
    fn new(words: &'a str, at: (i32, i32), pane: Option<Pane>, only_whole: bool) -> Self {
        Self {
            words,
            at,
            list: pane,
            pane,
            known: pane,
            sight: InSight::No,
            empty: 0.0,
            in_vain: 0,
            only_whole,
            in_a_text: false,
            since: None,
            takes: Duration::ZERO,
            stands_still: None,
            one: 0.0,
            pixels: 0.0,
            unseen: None,
            restless: false,
            goes: None,
            missed: false,
            shows: Duration::ZERO,
            began: Instant::now(),
            waited: Duration::ZERO,
        }
    }
}

/// What came of a turn of the wheel.
struct Turn {
    moved: bool,
    /// How far the list says that it has gone, or how far that looks, counted in how much of it that
    /// shows.
    by: Option<f64>,
    seen: Option<Scrolled>,
    /// Less of it has shown than there should be.
    short: bool,
    /// It says that there is more that way.
    more: bool,
}

/// Where some words came up, or nothing when they only did in a longer text. Or why they never did.
type Came = Result<Option<(i32, i32)>, Said>;

/// Why a search ends before anyone can tell whether the words are there.
enum Lost {
    TooSlow,
    Ends(Ends),
}

impl From<Ends> for Lost {
    fn from(ends: Ends) -> Self {
        Self::Ends(ends)
    }
}

/// How far the wheel turns with one click of it.
const NOTCH: i32 = 120;

/// How much of what shows in a list goes by with a turn, at the most. A heading that always stays
/// there may hide some of it, and a little of the last turn may still be on its way.
const STEP: f64 = 0.72;

/// An app that is later than this to scroll has most likely lost the turn.
const LATE: Duration = ms(1200);

/// A turn that has gone so much of the way has gone all of it.
const ALL: f64 = 0.95;

/// A group while it's being carried out.
struct Run<'a> {
    desk: &'a Desk,
    cfg: &'a AppConfig,
    group: &'a Group,
    mons: Vec<MonitorRect>,
    /// The screen that places are on.
    mon: MonitorRect,
    hands: Hands,
    /// The window to work in.
    window: u64,
    /// The windows when the AI got its picture, or what a click has brought forward since.
    saw: Windows,
    /// Where keys are meant to go.
    keys: Keys,
    led: Option<Led>,
    /// How the screen looked just before the last thing that could change it, and
    /// where that was, with the place itself from close up.
    before: Option<Glance>,
    clicked_at: Option<(i32, i32)>,
    /// All of the button or the like that was clicked there, in the same pixels, and whether it's in a menu.
    clicked: Option<[i32; 4]>,
    in_a_menu: bool,
    place_before: Option<Patch>,
    switched: Option<Switched>,
    /// The last step may still be leading to something.
    unsettled: bool,
    /// Something has been done that can change the screen the AI saw.
    touched: bool,
    /// The keyboard is where a step in this group has put it.
    keys_are_led: bool,
    /// The window that Glide has clicked in last. A busy one comes forward a moment later.
    clicked_in: u64,
    /// Whether anyone has looked at what the person did just before the group.
    began: bool,
    /// Something is written after this step, see `text_comes`.
    text_comes: bool,
    /// What becomes of what is copied in this step.
    pasted: Pasted,
    /// What `times_copied` said before a step that may have copied something, and how many steps were done
    /// after it. Someone looks at the end.
    copying: Option<(u32, usize)>,
    /// What it said before something was marked with the mouse.
    marked: Option<u32>,
    /// What is written next, in this step or after it.
    text: String,
    /// Other steps come before this one, so nothing is scrolled for it yet.
    too_early: bool,
    /// The words that the last step scrolled to, and where they are.
    scrolled_to: Option<(String, (i32, i32))>,
    /// What was scrolled before these steps, and is left to count off.
    scrolled: Option<EarlyScroll>,
    /// What else was done before them that the AI may not know of.
    early: Vec<EarlyStep>,
    /// So many of the first steps were clicks that had been done already.
    clicked_early: usize,
    scroll_counted: bool,
    /// Where the last turn of the wheel could be seen.
    moved_in: Option<[i32; 4]>,
    /// About the first place that was searched for this click.
    mark: Cell<Option<Mark>>,
    /// What the person asked to have opened, until something is.
    to_open: Option<String>,
    /// How the place of the next click is meant.
    look: Look,
    asked: Option<Asked>,
    /// The app that each step was judged for, when nobody was asked.
    judged: Vec<Option<String>>,
    drawn: Vec<OverlayAnnotation>,
    /// The screen that those are on.
    drawn_on: MonitorRect,
    status: String,
    out: Outcome,
}

impl Desk {
    /// The window the person works in, also while they use Glide. Remembers it.
    pub fn window_in_use(&self) -> u64 {
        window_in_use(&self.pc, &self.last_target)
    }

    /// Look something up in the helper that reads buttons.
    fn ask_uia<T>(&self, question: impl AsyncFnOnce(&mut UiaClient) -> T) -> T {
        self.rt.block_on(async { question(&mut *self.uia.lock().await).await })
    }

    /// Get the window in front to tell what is in it, without waiting for it.
    pub fn wake(&self) {
        let uia = self.uia.clone();
        self.rt.spawn(async move { uia.lock().await.wake().await });
    }

    /// Check a group, ask if needed, and do its steps. Blocks.
    pub fn carry_out(&self, cfg: &AppConfig, group: &Group) -> Result<Outcome, Ended> {
        let mut steps = group.steps.clone();
        let from_model = group.origin == Origin::Model;
        glide_core::validate::validate_steps_with_options(&mut steps, from_model, cfg.allow_all)
            .map_err(|e| Ended::Refused(said!("These steps can’t be done", "Stegen går inte att göra").and(e.said().clone())))?;
        let mons = self.pc.enum_monitors();
        if mons.is_empty() {
            return Err(Ended::Refused(said!("No display found", "Hittade ingen skärm")));
        }
        let last = mons.len().saturating_sub(1);
        // Places are on the screen that the AI saw. One that saw several says which.
        let screen = if group.origin == Origin::Early {
            match &group.early_target {
                Some(t) if mons.get(t.screen).is_some() => t.screen,
                Some(_) => return Err(Ended::Refused(said!("The screen changed before the click", "Skärmen ändrades före klicket"))),
                None => group.seen.as_ref().map_or_else(|| self.screen.load(Ordering::SeqCst), |view| view.in_use).min(last),
            }
        } else {
            group.seen.as_ref().map_or_else(|| self.screen.load(Ordering::SeqCst), |view| view.in_use).min(last)
        };
        let window = self.window_in_use();
        let saw = group.seen.as_ref().and_then(|view| view.on(screen)).map(|shown| shown.seen.windows).filter(|saw| saw.in_use != 0);
        // Only one that sees several says which one a step is on. The last look may have shown only one of them.
        let names_one = steps.iter().any(|s| s.screen.is_some() && s.action != "switch_screen");
        let sees_all = from_model && (names_one || group.seen.as_ref().is_some_and(|view| view.screens.len() > 1));
        let mon = mons[screen];
        let planned = steps.len();
        // What Glide has clicked already may be gone, so it can't be looked for.
        let mut early = group.early.clone();
        let mut out = Outcome { screen, sees_all, ..Default::default() };
        while let Some(EarlyStep::Click(been)) = early.first().filter(|_| from_model) {
            if !steps.first().is_some_and(|step| been.is_it(step)) {
                break;
            }
            out.said.push(been.told());
            out.done.push(steps.remove(0));
            out.counted_off = true;
            early.remove(0);
        }
        let clicked_early = out.done.len();
        let scrolled = early.iter().find_map(|been| if let EarlyStep::Scroll(been) = been { Some(been.clone()) } else { None });
        let mut run = Run {
            desk: self,
            cfg,
            group,
            mon,
            mons,
            hands: self.pc.hands(),
            window,
            saw: saw.unwrap_or_else(|| windows_on(&self.pc, screen, window)),
            keys: match saw {
                // The one in use is on another screen, which the AI doesn't see.
                Some(saw) if saw.in_front != saw.in_use && saw.in_front != 0 => Keys::Opened(saw.in_front),
                Some(saw) => Keys::In(saw.in_front),
                None => Keys::Anywhere,
            },
            led: None,
            before: None,
            clicked_at: None,
            clicked: None,
            in_a_menu: false,
            place_before: None,
            switched: None,
            unsettled: false,
            touched: false,
            keys_are_led: false,
            clicked_in: 0,
            began: false,
            text_comes: false,
            pasted: Pasted::Not,
            copying: None,
            marked: None,
            text: String::new(),
            too_early: false,
            scrolled_to: None,
            scrolled,
            early,
            clicked_early,
            scroll_counted: false,
            moved_in: None,
            mark: Cell::new(None),
            to_open: group.to_open.clone(),
            // Nobody pointed closely at what comes after it.
            look: if clicked_early > 0 { Look::Far } else { group.look },
            asked: None,
            judged: Vec::new(),
            drawn: Vec::new(),
            drawn_on: mon,
            status: String::new(),
            out,
        };
        if from_model {
            steps.truncate(steps_it_has_seen(&steps));
            // Only the first place was in the enlarged picture for sure.
            if matches!(run.look, Look::Closely | Look::Enlarged(..) | Look::Either(..)) {
                let first = steps.iter().position(|s| s.action != "wait").unwrap_or(0);
                let next = steps.iter().skip(first + 1).position(|s| s.x.is_some());
                steps.truncate(next.map_or(steps.len(), |n| first + 1 + n));
            }
        }
        let ended = run.all(&mut steps, planned);
        run.finish(ended, planned)
    }
}

impl Run<'_> {
    fn for_the_ai(&self) -> bool {
        self.group.origin == Origin::Model
    }

    /// Something the person does at once doesn't wait for them.
    fn waits(&self) -> bool {
        matches!(self.group.origin, Origin::Model | Origin::Workflow | Origin::Early)
    }

    /// Tell in the bar what happens. Not after Stop, which has the last word.
    fn say(&mut self, text: String) {
        if self.check().is_ok() {
            self.desk.ui.status(text.clone(), WaveMode::Acting);
        }
        self.status = text;
    }

    fn heard(&self) -> u64 {
        self.group.heard.load(Ordering::SeqCst)
    }

    fn check(&self) -> Result<(), Ends> {
        if self.desk.cancel.load(Ordering::SeqCst) {
            Err(Ends::Stop)
        } else if self.group.over.load(Ordering::SeqCst)
            || (self.waits() && self.desk.person.new_words.load(Ordering::SeqCst))
        {
            Err(Ends::NewWords)
        } else {
            Ok(())
        }
    }

    /// Sleep, but not through Stop or new words.
    fn rest(&self, time: Duration) -> Result<(), Ends> {
        let until = Instant::now() + time;
        loop {
            self.check()?;
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(ms(15)));
        }
    }

    /// The person goes first. Waits while they write or talk to Glide, and until
    /// they have let go of the mouse. Someone who clicks or types in another app has
    /// changed what is on the screen, so then the group ends. Returns whether Glide
    /// has to go back to its window.
    fn after_you(&mut self, matters: bool, mouse: bool) -> Result<bool, Ends> {
        self.check()?;
        if !self.waits() {
            return Ok(false);
        }
        let person = self.desk.person.clone();
        let (mut waited, mut pressed, mut asked_window) = (false, false, false);
        let mut last_used: Option<Instant> = None;
        let mut in_glide = false;
        let first = !std::mem::replace(&mut self.began, true);
        // Someone who wrote a moment ago is most likely still at it.
        let mut just_pressed = first && self.desk.pc.just_pressed();
        loop {
            self.check()?;
            let glide_in_front = || self.desk.pc.active_window_pid() == std::process::id();
            let mut used = self.hands.used();
            if (used == Used::Pressed || just_pressed || glide_in_front()) && !asked_window {
                // Give the window a moment to tell that they are using Glide.
                asked_window = true;
                self.rest(ms(80))?;
                used = self.hands.used();
            }
            if std::mem::take(&mut just_pressed) {
                used = Used::Pressed;
            }
            if person.busy() || glide_in_front() {
                // Whatever they press now is meant for Glide. A click in its line takes
                // a moment to get there. What they started this with is over.
                if used == Used::Pressed && !first {
                    last_used = Some(Instant::now());
                }
                in_glide = true;
                self.hands.forget();
                used = Used::Nothing;
            }
            if used == Used::Pressed || (used == Used::Moved && mouse) {
                pressed |= used == Used::Pressed;
                last_used = Some(Instant::now());
                self.hands.forget();
            }
            let still = if pressed { ms(1200) } else { ms(700) };
            let holds = person.busy()
                || (matters && person.voice.holds(self.heard(), Instant::now()))
                || last_used.is_some_and(|at| at.elapsed() < still);
            if !holds {
                break;
            }
            if !waited {
                waited = true;
                self.desk.ui.status(t("Waiting for you…", "Väntar på dig…"), WaveMode::Acting);
            }
            std::thread::sleep(ms(40));
        }
        if pressed {
            return Err(Ends::TookOver);
        }
        if waited {
            self.desk.ui.status(self.status.clone(), WaveMode::Acting);
        }
        Ok(waited || in_glide)
    }

    /// Leave Glide's own window for the one that was in use before it. Any other window
    /// is there because of the last step, or because the person wants it there.
    fn go_back(&mut self) {
        if self.desk.pc.active_window_pid() == std::process::id() {
            self.window = self.desk.window_in_use();
            if self.window != 0 {
                self.desk.pc.bring_forward(self.window, &|| self.check().is_err());
            }
        }
        self.hands.forget();
    }

    /// Keys and clicks shouldn't end up in Glide's own bar.
    fn leave_glide(&mut self) {
        if self.desk.pc.active_window_pid() == std::process::id() {
            self.go_back();
        }
    }

    /// End the group here, and say why.
    fn fail(&mut self, why: Said) -> Result<Next, Ends> {
        self.out.said.push(why);
        self.out.failed = true;
        Ok(Next::LookFirst)
    }

    fn did(&mut self, what: Said, step: &Step) -> Result<Next, Ends> {
        self.out.said.push(what);
        self.out.done.push(step.clone());
        self.desk.person.acted.store(true, Ordering::SeqCst);
        Ok(Next::Go)
    }

    fn use_screen(&mut self, index: usize) {
        let Some(mon) = self.mons.get(index).copied() else { return };
        if index != self.mon.index {
            // How it was before the last step is about another screen.
            (self.before, self.place_before, self.clicked_at) = (None, None, None);
        }
        self.mon = mon;
        self.out.screen = index;
        self.desk.ui.tell(UiEvent::MonitorsUpdated(self.mons.clone(), index));
    }

    /// The screen that a step is on. An AI that sees several says so.
    fn screen_for(&self, step: &Step) -> MonitorRect {
        let there = match step.action.as_str() {
            _ if !self.out.sees_all => None,
            "open" => None,
            "press" | "type" => {
                let (pc, window) = (&self.desk.pc, self.window_for_keys());
                screen_of(pc, window).filter(|_| !pc.is_desktop(window) && !pc.lies_on(window, self.mon.index))
            }
            // Nobody knew where the app that it has just asked for would come up.
            _ if self.out.window == Some(self.window) && self.desk.pc.lies_on(self.window, self.mon.index) => None,
            _ => step.screen.and_then(|n| usize::try_from(n - 1).ok()),
        };
        there.and_then(|there| self.mons.get(there).copied()).unwrap_or(self.mon)
    }

    /// What is for a screen is never done on another one. It may be gone, or another one by now, and
    /// Windows doesn't always give a picture of it.
    fn cant_be_seen(&self, step: &Step) -> Option<Said> {
        let n = step.screen.filter(|_| self.out.sees_all && has_a_place(step))?;
        let there = usize::try_from(n - 1).ok();
        let is_seen = there.is_some_and(|there| self.group.seen.as_ref().is_some_and(|view| view.still_shows(there, &self.mons)));
        (!is_seen).then(|| said!("Nothing was done on screen {n}: it isn’t shown any more", "Gjorde inget på skärm {n}: den visas inte längre"))
    }

    fn uses_this_screen(&mut self) {
        if self.out.used.last() != Some(&self.mon.index) {
            self.out.used.push(self.mon.index);
        }
    }

    fn go_to_its_screen(&mut self, step: &Step) {
        let mon = self.screen_for(step);
        if mon.index != self.mon.index {
            self.use_screen(mon.index);
            self.desk.overlay.show(self.mon, Vec::new(), self.drawings_here(), true);
        }
    }

    /// The window that gets the next keys, as far as anyone knows.
    fn window_for_keys(&self) -> u64 {
        match self.keys {
            Keys::Opened(window) | Keys::In(window) => window,
            _ => self.desk.pc.active_window(),
        }
    }

    /// The window in front on the screen where Glide is.
    fn front_here(&self) -> u64 {
        let seen = self.group.seen.as_ref().and_then(|view| view.on(self.mon.index));
        match seen {
            Some(shown) if self.out.sees_all && self.saw.on != Some(self.mon.index) => shown.seen.windows.in_front,
            _ => self.saw.in_front,
        }
    }

    /// An AI that sees all screens may want to write in a window on another one than the keyboard is in.
    /// Nothing is written then: it could end up in the wrong window. But after a click or the like, that
    /// is what it's for, whatever screen it says.
    fn keys_are_elsewhere(&self, step: &Step) -> Option<Said> {
        let is_free = sounds(step) || for_windows(&plain(step.text.as_deref().unwrap_or("")));
        let n = step.screen.filter(|_| self.out.sees_all && !self.keys_are_led && (step.action == "type" || !is_free))?;
        let pc = &self.desk.pc;
        let window = self.window_for_keys();
        // Windows' own desktop lies on all of them. It was in use on the one where the pointer was.
        let is_desktop = pc.is_desktop(window);
        let on = if is_desktop && self.saw.in_use == window { self.saw.on } else { screen_of(pc, window) }?;
        let there = usize::try_from(n - 1).ok().filter(|there| *there != on && (is_desktop || !pc.lies_on(window, *there)))? + 1;
        let on = on + 1;
        Some(said!(
            "Nothing was pressed or typed: the keyboard is in a window on screen {on}. To write on screen {there}, click where it should go first",
            "Skrev inget: tangentbordet hör till ett fönster på skärm {on}, inte {there}"
        ))
    }

    /// Go on where the window in use is, when another one has come up on another screen, or
    /// the same one has gone there. Someone may have chosen a screen, and then it stays.
    fn follow(&mut self) -> bool {
        let chose = !self.cfg.follow_screen || self.out.done.last().is_some_and(|s| s.action == "switch_screen");
        if chose || !self.for_the_ai() {
            return false;
        }
        let window = self.desk.window_in_use();
        let on = self.desk.pc.monitor_for_window(window).map(|m| m.index);
        if (window, on) == (self.saw.in_use, self.saw.on) || self.desk.pc.is_desktop(window) {
            return false;
        }
        let Some(screen) = on.filter(|screen| *screen != self.out.screen) else { return false };
        self.saw = Windows { in_use: window, on, in_front: window };
        if self.out.sees_all && window == self.clicked_in {
            return false;
        }
        self.use_screen(screen);
        self.out.came_up = true;
        true
    }

    fn all(&mut self, steps: &mut Vec<Step>, planned: usize) -> Result<(), Ends> {
        self.status = t("Working…", "Arbetar…").to_string();
        self.after_you(false, false)?;
        let needs_window = steps
            .iter()
            .any(|s| !matches!(s.action.as_str(), "open" | "switch_screen" | "wait") && !draws(&s.action) && !sounds(s));
        if needs_window {
            self.leave_glide();
        }
        let mut names: Vec<Option<String>> = Vec::new();
        if !self.cfg.allow_all {
            names = self.look_up_and_ask(steps)?;
        }
        if self.for_the_ai() {
            self.desk.overlay.show(self.mon, Vec::new(), Vec::new(), true);
        }
        if self.asked.is_some() {
            self.hands.forget();
        }
        for i in 0..steps.len() {
            let step = steps[i].clone();
            // A click may have brought another window forward.
            self.window = self.desk.window_in_use();
            let name = names.get(i).cloned().flatten();
            self.text_comes = text_comes(&steps[i + 1..]);
            // Also what has to wait until the AI has seen more.
            let points_beside = |s: &Step| place_of(s).is_some_and(|(x, y)| {
                let (x, y) = norm_to_screen_px(self.screen_for(s), x, y);
                self.desk.pc.window_at(x, y) != self.desk.pc.active_window()
            });
            self.pasted = Pasted::by(self.group.steps.get(self.clicked_early + i + 1..).unwrap_or_default(), points_beside);
            self.text = steps[i..].iter().find(|s| s.action == "type").and_then(|s| s.text.clone()).unwrap_or_default();
            self.say(progress_text(&step, name.as_deref(), i + 1, planned.min(steps.len())));
            let matters = glide_core::controls::needs_review(&step.action, step.text.as_deref());
            let mouse = clicks(&step.action) || matches!(step.action.as_str(), "drag" | "scroll" | "move");
            // A drawing touches nothing, so the person can go on as they like.
            if !draws(&step.action) && self.after_you(matters, mouse)? && !sounds(&step) {
                self.go_back();
                if matters {
                    self.rest(ms(75))?;
                }
            }
            // Before another app comes forward, a switch has to show whether it's on.
            let waits = step.action != "wait" && (step.action != "open" || self.switched.is_some());
            if self.unsettled && waits && !draws(&step.action) {
                self.settle(SHORTLY, false)?;
            } else if step.action != "wait" {
                // Nobody has looked after a `wait`.
                self.tell_if_its_on()?;
            }
            // The keys for sound go to no window, so it's the next step that has to look.
            if i > 0 && !sounds(&step) && self.follow() {
                self.they_went_elsewhere()?;
                // Alt+Tab goes to another window on purpose, and the next keys are for that.
                // So does the Start menu, which may be on the other screen, and something may
                // have been written in it already.
                let on_purpose = self.out.done.last().and_then(|s| s.text.as_deref()).is_some_and(|keys| keys == "alt+tab" || keys.contains("meta"));
                // Many apps move to where they were last time just after they come up, and what
                // Ctrl+N asks for may come up there, too.
                let was_opened = self.out.window == Some(self.saw.in_use);
                let asked_for = self.out.done.last().filter(|s| s.action == "press").and_then(|s| brings_up(s.text.as_deref()?)).is_some();
                let is_there = matches!(self.keys, Keys::In(window) if self.is_in(window));
                let is_for_it = on_purpose || was_opened || asked_for || is_there;
                let fits = match step.action.as_str() {
                    "press" | "type" => is_for_it,
                    action => action == "open",
                };
                if !fits {
                    break;
                }
            }
            if let Some(why) = self.changed_since_asked(&step, i)?.or_else(|| self.cant_be_seen(&step)) {
                return self.fail(why).map(|_| ());
            }
            self.go_to_its_screen(&step);
            let next = self.one(&step, name, i + 1, steps.len());
            self.uses_this_screen();
            if next? == Next::LookFirst {
                break;
            }
        }
        Ok(())
    }

    fn one(&mut self, step: &Step, name: Option<String>, number: usize, count: usize) -> Result<Next, Ends> {
        if matches!(step.action.as_str(), "drag" | "double_click") {
            self.marked = Some(self.desk.pc.times_copied());
        }
        let next = match step.action.as_str() {
            "open" => self.open(step, number < count),
            action if clicks(action) => self.click(step, name, number, count),
            "drag" => self.drag(step, number),
            "move" => self.point_at(step),
            "scroll" => self.scroll(step, number < count),
            "press" => self.press(step),
            "type" => self.write(step),
            "wait" => self.wait(step),
            "switch_screen" => {
                let count = self.mons.len().max(1);
                let index = step.screen.map_or((self.mon.index + 1) % count, |n| ((n - 1).max(0) as usize).min(count - 1));
                self.use_screen(index);
                self.did(said!("Switched to screen {}", "Bytte till skärm {}", index + 1), step)
            }
            "copy_region" => {
                let (x, y) = (step.x.unwrap_or(0.0), step.y.unwrap_or(0.0));
                let (w, h) = (step.w.unwrap_or(1000.0), step.h.unwrap_or(1000.0));
                match self.desk.pc.copy_region_to_clipboard(self.mon, x, y, w, h) {
                    Ok(()) => self.did(said!("Copied that part of the screen to the clipboard", "Kopierade bilden till urklipp"), step),
                    Err(why) => self.fail(said!("Couldn’t copy the picture", "{why}")),
                }
            }
            "record" => self.fail(no_recording()),
            action if draws(action) => self.draw(step),
            other => {
                let other = visible(other);
                self.fail(said!("Glide can’t do “{other}”", "Glide kan inte göra ”{other}”"))
            }
        }?;
        self.keys_are_led |= leads_keys(step);
        if matches!(step.action.as_str(), "open" | "drag" | "press") || clicks(&step.action) {
            self.touched = true;
            self.unsettled = opens_something(step);
        } else if matches!(step.action.as_str(), "type" | "scroll") {
            self.touched = true;
        }
        self.scrolled_to.take_if(|_| step.action != "scroll");
        self.scrolled.take_if(|_| !matches!(step.action.as_str(), "scroll" | "wait"));
        if step.action != "wait" {
            self.look = Look::Far;
        }
        Ok(next)
    }

    /// Put together what came of it. `planned` is how many steps there were.
    fn finish(mut self, ended: Result<(), Ends>, planned: usize) -> Result<Outcome, Ended> {
        let overlay = &self.desk.overlay;
        let stopped = matches!(ended, Err(Ends::Stop)) || self.desk.cancel.load(Ordering::SeqCst);
        if stopped {
            overlay.clear();
            return Err(Ended::Stopped);
        }
        // One that they have said stop to, or something else, goes away.
        let draws = !self.drawn.is_empty() && !matches!(ended, Err(Ends::NewWords));
        if draws {
            let number = overlay.show_drawing(self.drawn_on, std::mem::take(&mut self.drawn));
            // The words that asked for it may come after it.
            let heard = if self.for_the_ai() { self.heard() } else { self.desk.person.voice.times() };
            watch_drawing(self.desk, number, heard);
        } else if self.for_the_ai() {
            overlay.clear();
        }
        match ended {
            Err(Ends::Denied) => {
                return Err(Ended::Refused(said!("Cancelled — action was not approved.", "Avbrutet. Det blev inte godkänt.")));
            }
            Err(Ends::NewWords) => {
                self.out.new_words = true;
                self.out.said.push(heard_you());
            }
            Err(Ends::TookOver) => {
                self.out.failed = true;
                self.out.said.push(said!(
                    "The person used the mouse or the keyboard themselves, so the remaining steps weren’t done. Go on from what is on the screen now, and don’t undo what they did",
                    "Pausad. Du tog över musen eller tangentbordet."
                ));
            }
            Err(Ends::Stop) | Ok(()) => {
                let left = planned.saturating_sub(self.out.done.len() + usize::from(self.out.failed || self.out.closer.is_some()));
                if left > 0 {
                    self.out.said.push(said!(
                        "The last {left} step(s) weren’t done: look at the screen as it is now first",
                        "De sista {left} stegen gjordes inte"
                    ));
                }
            }
        }
        for been in std::mem::take(&mut self.early).into_iter().rev() {
            // It may wonder why the screen looks different.
            self.out.said.insert(0, match been {
                EarlyStep::Scroll(_) if self.scroll_counted => continue,
                EarlyStep::Scroll(been) => {
                    let ((english, swedish), far) = (up_or_down(been.dy), been.dy.abs());
                    said!("While the user was still talking, Glide had scrolled {english} by {far}, as they asked", "Bläddrade {swedish}")
                }
                EarlyStep::Click(been) => {
                    let shown = visible(&been.said);
                    said!("While the user was still talking, Glide had clicked “{shown}”, as they asked", "Klickade på ”{shown}”")
                }
            });
        }
        self.out.effect = None;
        // Somebody has to see what came of a click before the AI gets a picture. What was clicked early has been looked at.
        let looks = match self.group.origin {
            Origin::Model => self.out.done.is_empty() || self.out.done.len() > self.clicked_early,
            Origin::Early => self.out.done.last().is_some_and(|step| clicks(&step.action)),
            _ => false,
        };
        if looks && !self.out.new_words && !draws && self.look_at_the_end().is_err() && self.desk.cancel.load(Ordering::SeqCst) {
            // Stop and new words end this wait too. The AI hears of them elsewhere.
            return Err(Ended::Stopped);
        }
        Ok(self.out)
    }

    /// Wait until there is something to see for the AI, wherever it is.
    fn look_at_the_end(&mut self) -> Result<(), Ends> {
        // The next look compares with how it was before the last thing done.
        let last = self.out.done.last().cloned();
        // What is cut out goes away, but nobody sees that something was copied.
        let is_copied = self.out.copied == Some((true, self.out.done.len())) && last.as_ref().is_some_and(|s| keys_of(s) == "ctrl+c");
        let pace = if is_copied { Some(SHORTLY) } else { last.as_ref().and_then(pace_after) };
        if let Some(pace) = pace {
            self.settle(pace, true)?;
            // The others say for themselves what came of them, and a letter or two may
            // be too little to notice.
            let says = last.is_some_and(|s| matches!(s.action.as_str(), "open" | "move" | "scroll" | "type"));
            if says || self.out.closer.is_some() || self.out.failed {
                self.out.effect = None;
            }
        } else if self.follow() {
            self.settle(SHORTLY, true)?;
        }
        if self.let_them_answer()? {
            // What they said yes to comes up now.
            (self.before, self.clicked_at) = (self.glance(), None);
            self.settle(pace_after(&Step { action: "click".into(), ..Default::default() }).unwrap_or(SHORTLY), true)?;
            // An installer may take longer than this, and isn't to be started once more.
            self.out.effect = self.out.effect.filter(|effect| *effect != Effect::Nothing);
        }
        self.tell_if_its_on()?;
        self.tell_what_was_copied();
        if self.out.came_up {
            self.out.effect = None;
            // Glide may have gone on at another one since then.
            let screen = self.saw.on.filter(|_| self.out.sees_all).unwrap_or(self.out.screen) + 1;
            let shown = if self.out.sees_all { "" } else { ", so that one is shown" };
            self.out.said.push(said!("The window in use is on screen {screen} now{shown}", "Fönstret är på skärm {screen} nu"));
        }
        Ok(())
    }

    /// Windows asks the person for permission on a screen of its own, which nobody else
    /// can see or click on. Wait until they have answered. Returns whether it asked.
    fn let_them_answer(&mut self) -> Result<bool, Ends> {
        if !self.desk.pc.is_asking_permission() {
            return Ok(false);
        }
        self.say(t("Windows is asking you for permission…", "Windows ber dig om lov…").to_string());
        while self.desk.pc.is_asking_permission() {
            self.rest(ms(100))?;
        }
        self.hands.forget();
        self.out.said.push(said!(
            "Windows asked the person for permission, and they have answered. The picture shows what came of it",
            "Windows bad dig om lov"
        ));
        Ok(true)
    }

    // ------------------------------------------------------------ looking

    fn glance(&self) -> Option<Glance> {
        self.desk.pc.glance_at(self.mon)
    }

    /// Wait until the screen has changed and come to rest. At the end of a group that may
    /// be another screen, when a window has come up there.
    fn settle(&mut self, pace: Pace, at_the_end: bool) -> Result<(), Ends> {
        self.unsettled = false;
        let mut began = Instant::now();
        let mut before = self.before.take();
        let place_before = self.place_before.take();
        let Some(first) = self.glance() else { return self.rest(ms(320)) };
        let mut rest = Stillness::new(before.clone(), first, Instant::now());
        // When the last look began. A PC that is busy starting something may need long for one,
        // and then what has come up meanwhile isn't in it.
        let mut looked = began;
        // Whether what was clicked has nothing more to show. Asked only once.
        let mut is_all = None;
        let result = loop {
            let now = Instant::now();
            // Without anything to compare with, it's taken for granted that it changes.
            let begun = rest.changed || before.is_none() || looked - began >= pace.begin;
            if (begun && rest.rests(now, pace.still)) || now - began >= pace.most {
                // A button lights up as soon as it's clicked, a menu goes away, and what the click leads to
                // takes longer. The next step waits for that by itself, but the AI only sees what is there now.
                let left_a_menu = self.clicked_at.is_some() && self.in_a_menu;
                let is_little = |before: &Glance| left_a_menu || !before.changed_much(rest.now(), self.spot().as_ref());
                let too_early = at_the_end && pace.leads_on && looked - began < pace.begin && before.as_ref().is_some_and(is_little);
                if !too_early || *is_all.get_or_insert_with(|| self.shows_all_of_it()) {
                    break Ok(());
                }
            }
            if let Err(ends) = self.rest(ms(60)) {
                break Err(ends);
            }
            looked = Instant::now();
            let moved = at_the_end && self.follow();
            let Some(at) = self.glance() else { continue };
            if moved {
                (before, began) = (None, Instant::now());
                rest = Stillness::new(None, at, began);
            } else {
                rest.look(at, Instant::now());
            }
        };
        self.out.still_moves = rest.still_moves(Instant::now(), pace.still);
        self.out.effect = before.and_then(|before| {
            let there = self.clicked_at.map(|(x, y)| (x + self.mon.x, y + self.mon.y));
            let place = place_before.zip(there.and_then(|at| self.desk.pc.patch_at(at.0, at.1)));
            match self.spot() {
                _ if before.moves(rest.now()) == Moves::No => match place {
                    Some((before, now)) if before.changed(&now) => Some(Effect::OnlyThere),
                    // A box may have been ticked, or a letter written. It's too little to tell.
                    _ => before.same(rest.now()).then_some(Effect::Nothing),
                },
                Some(spot) if !before.changed_beside(rest.now(), &spot) => Some(Effect::OnlyThere),
                _ => Some(Effect::Something),
            }
        });
        result?;
        self.tell_if_its_on()
    }

    /// How high something may be and still be a row or a button. In what is higher, such as a card or a
    /// document, something may come up.
    fn a_row(&self) -> i32 {
        (160.0 * self.desk.pc.monitor_scale(self.mon)) as i32
    }

    /// What was clicked last, if the last step was a click.
    fn spot(&self) -> Option<Spot> {
        Some(Spot { at: self.clicked_at?, thing: self.clicked.filter(|[.., height]| *height <= self.a_row()) })
    }

    /// The box that has the keyboard, in pixels on the screen.
    fn field_with_the_keyboard(&self, focus: &FocusSnapshot) -> Option<[i32; 4]> {
        let r = &focus.field.as_ref()?.rect;
        let part = |of: f64, size: i32| (of * f64::from(size) / 1000.0).round() as i32;
        Some([part(r.x, self.mon.width), part(r.y, self.mon.height), part(r.w, self.mon.width), part(r.h, self.mon.height)])
    }

    /// Whether what shows is all that the click leads to: a switch, a menu that has come up, or a box that
    /// can be written in now. A button may lie over the document that someone writes in.
    fn shows_all_of_it(&self) -> bool {
        let is_it = |focus: FocusSnapshot| {
            let field = self.field_with_the_keyboard(&focus);
            let is_as_high = |[.., height]: [i32; 4]| height <= self.a_row() || self.clicked.is_none_or(|[.., thing]| thing * 2 >= height);
            let is_the_field = focus.writes == Some(true) && !self.clicked_outside(&focus) && field.is_none_or(is_as_high);
            is_the_field || (focus.menu && !self.in_a_menu)
        };
        self.clicked_at.is_some() && (self.switched.is_some() || self.focus().is_some_and(is_it))
    }

    /// Tell whether the switch that was clicked is on now. An AI sees a small one poorly, and may turn
    /// on what was to be turned off. Nothing is said when the app doesn't know it, or something else is there.
    fn tell_if_its_on(&mut self) -> Result<(), Ends> {
        // The person may have to say yes first.
        if self.desk.pc.is_asking_permission() {
            return Ok(());
        }
        let Some(clicked) = self.switched.take() else { return Ok(()) };
        // Another one hardly has the same place, and is on just when this one was off. It may have got wider, or
        // tell its own name when the AI only knew the one of its row. And all of the row may have been found first.
        let (top, height) = clicked.rows;
        let within = |(top, height): (i32, i32), (a, h): (i32, i32)| top >= a - 6 && top + height <= a + h + 6;
        let is_it = |it: &FoundControl| within((it.top, it.height), (top, height)) || within((top, height), (it.top, it.height));
        let began = Instant::now();
        let on = loop {
            match self.find(("", ""), Some(clicked.at), Pointed::Closely).found.filter(is_it).and_then(|it| it.on) {
                Some(on) if on != clicked.was_on => break on,
                None => return Ok(()),
                // A busy app shows it before it tells.
                _ => {
                    let looks = self.desk.pc.patch_at(clicked.at.0, clicked.at.1);
                    let turns = clicked.looked.as_ref().zip(looks).is_some_and(|(before, now)| before.changed(&now));
                    if !turns || began.elapsed() >= ms(800) {
                        // On a slow PC it may show by the end.
                        self.switched = (!turns).then_some(clicked);
                        return Ok(());
                    }
                    self.rest(ms(100))?;
                }
            }
        };
        let it = clicked.words;
        if let Some(line) = self.out.said.get_mut(clicked.line) {
            *line = line.clone().and(if on { said!("“{it}” is on now", "”{it}” är på nu") } else { said!("“{it}” is off now", "”{it}” är av nu") });
        }
        self.out.on = Some(on);
        if self.out.effect == Some(Effect::Nothing) {
            self.out.effect = Some(Effect::OnlyThere);
        }
        Ok(())
    }

    /// Whether the place still looks as it did when the AI saw it.
    fn looks_the_same(&self, place: (f64, f64)) -> bool {
        self.is_as_seen(place, Seen::same_at)
    }

    fn is_as_seen(&self, (x, y): (f64, f64), same: fn(&Seen, &Seen, f64, f64) -> bool) -> bool {
        let Some(view) = &self.group.seen else { return !self.for_the_ai() };
        // What it hasn't seen can't look the same.
        let seen = view.on(self.mon.index).map(|shown| &shown.seen);
        seen.is_some_and(|seen| self.desk.pc.see_monitor(self.mon).is_ok_and(|now| same(seen, &now, x, y)))
    }

    /// Look for something that the AI can mean, so not on a screen that it doesn't see.
    /// `what` is the words on it, and what stands beside it.
    fn find(&self, what: (&str, &str), at: Option<(i32, i32)>, pointed: Pointed) -> Answer {
        let mut answer = self.find_on_any(what, at, pointed);
        answer.found = answer.found.filter(|thing| screen_px_to_norm(self.mon, thing.x, thing.y).is_some());
        answer
    }

    fn find_on_any(&self, what: (&str, &str), at: Option<(i32, i32)>, pointed: Pointed) -> Answer {
        let scale = self.desk.pc.monitor_scale(self.mon) as f64;
        // After a closer look, the thing is where the AI points.
        let reach = self.mon.width as f64 * if pointed == Pointed::Closely { 0.03 } else { 0.15 };
        let answer = self.desk.ask_uia(async |uia| uia.find(what, at, reach, scale, pointed).await);
        // That is what an enlarged picture will show.
        if let Some(pointed) = at.filter(|at| self.mark.get().is_none_or(|mark| mark.pointed == *at)) {
            self.mark.set(Some(Mark { pointed, at: answer.mark }));
        }
        answer
    }

    /// Where the words beside a thing are in an enlarged picture. What a row is called often stands far from its
    /// buttons, and then nobody can see in the picture which row is which.
    fn where_its_row_is(&self, beside: &str, area: &Area) -> Option<String> {
        let (x, y) = self.mark.get().and_then(|mark| mark.at).and_then(|(x, y)| screen_px_to_norm(self.mon, x, y))?;
        let inside = |at: f64, from: f64| ((at - from) * 100.0 / area.size).round() * 10.0;
        let (x, y, beside) = (inside(x, area.x), inside(y, area.y), visible(beside));
        let level = (0.0..=1000.0).contains(&y).then(|| format!("on the row at y = {y:.0} in the enlarged picture"))?;
        Some(match x {
            x if x < 0.0 => format!("“{beside}” is further to the left, {level}"),
            x if x > 1000.0 => format!("“{beside}” is further to the right, {level}"),
            x => format!("“{beside}” is at ({x:.0}, {y:.0}) in the enlarged picture"),
        })
    }

    /// Find where a click goes. What the app shows in grey isn't clicked: something else has to be done
    /// first, or the app is about to wake it.
    fn aim(&mut self, s: &Step) -> Result<Aim, Ends> {
        let began = Instant::now();
        // What an earlier step led to may still be on its way.
        let patience = if self.touched { ms(2000) } else { ms(500) };
        // How the screen looked while it was grey.
        let mut before = None;
        loop {
            let aim = self.aim_at(s)?;
            let Aim::At(aimed) = &aim else { return Ok(aim) };
            // What wakes it may be a step that comes before this one, and a grey thing may have a menu.
            if !aimed.grey || self.too_early || s.action == "right_click" {
                // The row may have gone, and another one with a button of its own may be there instead.
                let is_another = |before: Glance| aimed.area.zip(self.glance()).is_some_and(|(area, now)| before.row_changed(&now, inside(self.mon, area)));
                if before.or_else(|| self.when_it_was_grey(aimed)).is_some_and(is_another) && !self.insists(aimed.at, None, false) {
                    self.out.held_back = Some(HeldBack { at: aimed.at, thing: None, grey: false, step: s.clone(), look: self.look });
                    return Ok(Aim::Not(
                        said!(
                            "Didn’t click yet: it was greyed out, and something beside it changed while it was waited for. It may be another one now, so look at the picture",
                            "Klickade inte än: skärmen har ändrats där"
                        ),
                        None,
                    ));
                }
                return Ok(aim);
            }
            before = before.or_else(|| self.glance());
            // Tab wakes it in a moment, if that is what it needed.
            let insists = self.insists(aimed.at, aimed.area, true);
            if insists && (!self.touched || began.elapsed() >= patience) {
                return Ok(aim);
            }
            if began.elapsed() >= patience {
                let shown = words_of(s).map(visible).unwrap_or_default();
                let (it, on_it) = if shown.is_empty() { Default::default() } else { (format!(" “{shown}”"), format!(" på ”{shown}”")) };
                self.out.held_back = Some(HeldBack { at: aimed.at, thing: aimed.area, grey: true, step: s.clone(), look: self.look });
                return Ok(Aim::Not(
                    said!(
                        "Didn’t click{it} yet: it’s greyed out, so a click would do nothing. See why. Something may have to be filled in or ticked first, or the box you wrote in left (press `tab`). If it only needs time, send `wait` with its words in `target`. Or there is nothing to do there now, as on a last page. Don’t agree to anything that the user hasn’t asked for. If you see that it can be clicked all the same, send the click again",
                        "Klickade inte{on_it} än: det är grått och går inte att klicka på"
                    ),
                    None,
                ));
            }
            self.rest(ms(100))?;
        }
    }

    /// A click with its place on the screen, also when that was in an enlarged picture.
    fn as_pointed(&self, step: Step) -> Step {
        match self.look {
            Look::Either(x, y, _) => Step { x: Some(x), y: Some(y), ..step },
            _ => step,
        }
    }

    /// Whether the very thing that was grey can be clicked now, and where it is. Others may have the same words. `None`
    /// when it isn't there any more.
    fn is_awake(&self, held: &HeldBack) -> Option<(Awaited, Vec<(i32, i32)>)> {
        let answer = self.find((words_of(&held.step)?, beside_of(&held.step)), Some(held.at), Pointed::Closely);
        let thing = answer.found.filter(|thing| thing.how.is_sure())?;
        Some((if thing.grey { Awaited::InGrey } else { Awaited::There }, vec![(thing.x, thing.y)]))
    }

    /// How the screen looked when the AI saw this in grey, if it's awake now and nothing but a wait has come since then.
    fn when_it_was_grey(&self, aimed: &Aimed) -> Option<Glance> {
        if !aimed.grey && self.insists(aimed.at, aimed.area, true) { self.as_the_ai_saw_it() } else { None }
    }

    /// How this screen looked in the picture that the AI had.
    fn as_the_ai_saw_it(&self) -> Option<Glance> {
        let shown = self.group.seen.as_ref()?.on(self.mon.index)?;
        Some(self.glance()?.as_it_was(&shown.seen.picture, &self.desk.pc.see_monitor(self.mon).ok()?.picture))
    }

    /// Whether the AI has heard that this wasn't clicked, and why, and still wants it. In a wide thing it may point at
    /// another part of it.
    fn insists(&self, at: (i32, i32), thing: Option<[i32; 4]>, grey: bool) -> bool {
        let near = (20.0 * self.desk.pc.monitor_scale(self.mon)) as i32;
        let far = |a: &[i32], b: &[i32]| a.iter().zip(b).map(|(a, b)| (a - b).abs()).max().unwrap_or(0);
        let is_the_thing = |held: &HeldBack| held.thing.zip(thing).is_some_and(|(held, thing)| far(&held, &thing) <= 6);
        let same = |held: &HeldBack| held.grey == grey && (is_the_thing(held) || far(&[held.at.0, held.at.1], &[at.0, at.1]) <= near);
        only_waits(&self.out.done).1.is_empty() && self.group.held_back.iter().any(same)
    }

    /// The same, whether it's grey or not. An AI that gets a closer look hears which row it is in that.
    fn aim_at(&mut self, s: &Step) -> Result<Aim, Ends> {
        self.mark.set(None);
        Ok(match self.aim_by_words(s)? {
            Aim::Not(mut why, Some(area)) if !beside_of(s).is_empty() => {
                if let Some(row) = self.where_its_row_is(beside_of(s), &area) {
                    why.english = format!("{}. {row}", why.english.trim_end_matches('.'));
                }
                Aim::Not(why, Some(area))
            }
            aim => aim,
        })
    }

    /// An AI reads a button better than it measures where it is, so the words decide, and its place only
    /// which of several is meant.
    fn aim_by_words(&mut self, s: &Step) -> Result<Aim, Ends> {
        let words = words_of(s);
        // An AI leaves out the place of what it hasn't seen, such as a name that Glide has just
        // scrolled to. It may be in another window than the one in front.
        let scrolled_to = || self.scrolled_to.as_ref().filter(|(to, _)| words == Some(to)).and_then(|(_, at)| screen_px_to_norm(self.mon, at.0, at.1));
        let place = place_of(s).or_else(scrolled_to);
        let find = |this: &Self, words: &str, at, pointed| this.find((words, beside_of(s)), at, pointed);
        let shown = words.map(visible).unwrap_or_default();
        let (it, on_it) = words.map_or_else(Default::default, |_| (format!(" “{shown}”"), format!(" på ”{shown}”")));
        let nothing_there = || said!("Didn’t click{it} yet: nothing there has those words", "Klickade inte{on_it}: det syns inte där");
        if let (Look::Either(x, y, is_the_same), Some(words)) = (self.look, words) {
            let (near, far) = (norm_to_screen_px(self.mon, x, y), place.map(|(x, y)| norm_to_screen_px(self.mon, x, y)));
            let mut without_a_name = Vec::new();
            for (at, pointed) in [(Some(near), Pointed::Closely), (far, Pointed::Roughly)] {
                match at.map(|at| find(self, words, Some(at), pointed)).filter(sure).and_then(|answer| answer.found) {
                    Some(thing) if thing.how == How::Beside => without_a_name.push(Aimed::on(&thing)),
                    Some(thing) => return Ok(Aim::At(Aimed::on(&thing))),
                    None => {}
                }
            }
            // The row tells whose it is, but only the place which picture on it. So there may only be one.
            without_a_name.dedup_by_key(|thing| thing.at);
            return Ok(match without_a_name.pop().filter(|_| without_a_name.is_empty()) {
                Some(thing) => Aim::At(thing),
                // Nobody can read what an icon is called, and the AI may have a new word for it each time.
                None if is_the_same => {
                    let (as_it_was, sent) = (self.look, place.unwrap_or((500.0, 500.0)));
                    self.look = Look::Enlarged(sent.0, sent.1);
                    let aim = self.aim_by_words(&Step { x: Some(x), y: Some(y), ..s.clone() });
                    self.look = as_it_was;
                    aim?
                }
                None => Aim::Not(nothing_there(), Some(Area::around(self.mon.index, x, y))),
            });
        }
        let at = place.map(|(x, y)| norm_to_screen_px(self.mon, x, y));
        let exact = matches!(self.look, Look::Closely | Look::Enlarged(..));
        // After three dots on the same row, “Ta bort” is in the menu that they bring up, and not a picture without a name.
        let is_in_a_menu = |f: &FoundControl| {
            let last = self.out.done.iter().rfind(|s| clicks(&s.action)).filter(|s| words_of(s) != words);
            let at_it = || self.clicked_at.is_some_and(|(x, y)| f.holds((x + self.mon.x, y + self.mon.y)));
            f.how == How::Beside && last.is_some_and(|last| beside_of(last) == beside_of(s) || at_it())
        };
        // A picture without a name is only known by its place, so it has to look as it did when the AI saw it.
        let is_another_now = |this: &Self, f: &FoundControl| {
            let has_seen_it = !this.touched && this.look != Look::Again && !at.is_some_and(|at| this.insists(at, None, false));
            f.how == How::Beside && has_seen_it && !place.is_some_and(|place| this.looks_the_same(place))
        };
        let mut answer = Answer::default();
        if let Some(words) = words {
            let began = Instant::now();
            let mut at_first = None;
            loop {
                answer = find(self, words, at, if exact { Pointed::Closely } else { Pointed::Roughly });
                // What an earlier step led to may still be on its way. But a field often has its words
                // beside it, and a button may have more words than the AI gave, or only a picture.
                let fits = self.touched
                    && answer.found.as_ref().is_some_and(|f| match f.how {
                        How::Beside => !is_in_a_menu(f),
                        How::Here | How::Like => place.is_some_and(|place| self.looks_the_same(place)),
                        _ => false,
                    });
                let has_them = |answer: &Answer| sure(answer) && answer.found.as_ref().is_some_and(|f| f.how != How::Beside);
                if !has_them(&answer) && self.touched && at.is_some() && !fits {
                    let anywhere = find(self, words, None, Pointed::Roughly);
                    // What has been there all the time, such as a folder called “Papperskorg”, isn't in that menu.
                    let is_new = |f: &FoundControl| f.menu || at_first.is_some_and(|first| first != Some((f.x, f.y)));
                    let waits_for_a_menu = answer.found.as_ref().is_some_and(is_in_a_menu);
                    let is_it = sure(&anywhere) && (!waits_for_a_menu || anywhere.found.as_ref().is_some_and(is_new));
                    at_first.get_or_insert(anywhere.found.as_ref().map(|f| (f.x, f.y)));
                    if is_it {
                        answer = anywhere;
                    }
                }
                if has_them(&answer) || (sure(&answer) && !self.touched) {
                    break;
                }
                let patience = if !self.touched { ms(0) } else if fits { ms(400) } else { ms(2000) };
                if answer.too_slow || began.elapsed() >= patience {
                    break;
                }
                self.rest(ms(120))?;
            }
        }
        if let Some(thing) = answer.found.as_ref().filter(|f| sure(&answer) && !is_in_a_menu(f) && !is_another_now(self, f)) {
            return Ok(Aim::At(Aimed::on(thing)));
        }
        let beside = visible(beside_of(s));
        if place.is_some_and(|place| self.group.held.as_ref().is_some_and(|held| held.is_it(self.mon.index, place, &beside))) {
            // It has been told, and stands by it.
            (answer.near, answer.several) = (None, if answer.near.is_some() { 0 } else { answer.several });
        }
        let near = answer.near.and_then(|(x, y)| screen_px_to_norm(self.mon, x, y));
        // When it has looked closely, or can't see the place in the next picture, it means that place if it points there again.
        let hold = |this: &mut Self, area: &Area| {
            let can_see = |(x, y): &(f64, f64)| (area.x..=area.x + area.size).contains(x) && (area.y..=area.y + area.size).contains(y);
            this.out.held = place.filter(|place| exact || !can_see(place)).map(|place| Held { screen: this.mon.index, place, beside: beside.clone() });
        };
        let or_else = if exact { ". If it’s the right one all the same, click on it once more" } else { "" };
        if let Some((x, y)) = near.filter(|_| answer.found.is_none()) {
            let (it, den) = match beside.is_empty() {
                true => ("the right one".to_string(), "den rätta".to_string()),
                false => (format!("the one beside “{beside}”"), format!("den vid ”{beside}”")),
            };
            let area = Area::around(self.mon.index, x, y);
            hold(self, &area);
            return Ok(Aim::Not(
                said!("Didn’t click “{shown}” yet: {it} isn’t where you pointed{or_else}", "Klickade inte på ”{shown}” än: {den} är inte där"),
                Some(area),
            ));
        }
        // It may have gone back to the whole screen without saying so. In the middle, it has
        // most likely pointed in the enlarged picture.
        let whole = match self.look {
            Look::Enlarged(x, y) if (x - 500.0).abs().max((y - 500.0).abs()) > 60.0 => Some(norm_to_screen_px(self.mon, x, y)),
            _ => None,
        };
        if let (Some(far), Some(words)) = (whole, words) {
            // Only what really has the words. Another picture on the same row has the same numbers there.
            let there = find(self, words, Some(far), Pointed::Closely);
            if let Some(thing) = there.found.as_ref().filter(|f| sure(&there) && f.how != How::Beside) {
                return Ok(Aim::At(Aimed::on(thing)));
            }
        }
        // It seems to be on another row than the words. But only the AI can know which of them it means, so it
        // gets to look. When it has done that and points there once more, that is the one.
        if let Some(((x, y), (at_x, at_y))) = near.zip(place) {
            // The same picture again, if both can be seen in it. Then the same numbers go on meaning the same place.
            let has_both = |area: &Area| [(x, area.x), (at_x, area.x), (y, area.y), (at_y, area.y)].iter().all(|(at, from)| (15.0..=area.size - 15.0).contains(&(at - from)));
            let same = match self.look {
                Look::Enlarged(x, y) => Some(Area { screen: self.mon.index, x: at_x - x * Area::CLOSER / 1000.0, y: at_y - y * Area::CLOSER / 1000.0, size: Area::CLOSER }),
                _ => None,
            };
            let between = Area::around(self.mon.index, (at_x + x) / 2.0, (at_y + y) / 2.0);
            let area = same.into_iter().chain([between]).find(has_both).unwrap_or(Area::around(self.mon.index, x, y));
            hold(self, &area);
            let (row, rad) = match beside.is_empty() {
                true => ("the words say".to_string(), "orden säger".to_string()),
                false => (format!("“{beside}”"), format!("”{beside}”")),
            };
            return Ok(Aim::Not(
                said!(
                    "Didn’t click “{shown}” yet: what you pointed at seems to be on another row than {row}{or_else}",
                    "Klickade inte på ”{shown}” än: det verkar vara på en annan rad än {rad}"
                ),
                Some(area),
            ));
        }
        if self.look == Look::Far && !answer.too_slow {
            if let Some(words) = self.brings_on(words, beside_of(s), &answer, at)? {
                let missing = visible(&words);
                let why = said!(
                    "Didn’t click{it} yet: “{missing}” wasn’t on the screen. Glide has scrolled to it, so look where it is now",
                    "Klickade inte{on_it} än: ”{missing}” syntes inte, så Glide bläddrade dit"
                );
                self.out.brought_on = Some(words);
                return Ok(Aim::Not(why, None));
            }
        }
        let Some((place, at)) = place.zip(at) else {
            return Ok(Aim::Not(nowhere(&shown, answer.several), None));
        };
        let closer = Some(Area::around(self.mon.index, place.0, place.1));
        let there = Aim::At(match &answer.found {
            Some(thing) if thing.how == How::Like => Aimed::on(thing),
            Some(thing) => Aimed { at, ..Aimed::on(thing) },
            None => Aimed::at(at),
        });
        if exact {
            // A film looks different all the time. But a row that has moved on since then
            // holds still, and something else is there now.
            if !self.insists(at, None, false) && !self.looks_the_same(place) {
                // Something that moves beside it makes the place look different, too.
                let pc = &self.desk.pc;
                let looks = || (pc.patch_at(at.0, at.1), pc.see_monitor(self.mon).ok());
                let before = looks();
                self.rest(ms(250))?;
                let now = looks();
                if before.0.zip(now.0).is_some_and(|(before, now)| before.same(&now))
                    && before.1.zip(now.1).is_some_and(|(before, now)| before.same_at(&now, place.0, place.1))
                {
                    self.out.held_back = Some(HeldBack { at, thing: None, grey: false, step: s.clone(), look: self.look });
                    return Ok(Aim::Not(
                        said!(
                            "Didn’t click{it} yet: the screen has changed there since the picture you had",
                            "Klickade inte{on_it}: skärmen har ändrats där"
                        ),
                        closer,
                    ));
                }
            }
            return Ok(there);
        }
        if self.look != Look::Again && !self.looks_the_same(place) {
            return Ok(Aim::Not(
                match words {
                    Some(_) => said!(
                        "Didn’t click “{shown}”: it can’t be found, and the screen has changed there since the picture you had. Look at the new one",
                        "Klickade inte på ”{shown}”: det finns inte där längre"
                    ),
                    None => said!(
                        "Didn’t click: the screen has changed there since the picture you had. Look at the new one",
                        "Klickade inte: skärmen har ändrats där"
                    ),
                },
                None,
            ));
        }
        if answer.several > 1 {
            let n = answer.several;
            return Ok(Aim::Not(
                said!(
                    "Didn’t click “{shown}” yet: there are {n} of them right there",
                    "Klickade inte på ”{shown}”: det finns {n} stycken där"
                ),
                closer,
            ));
        }
        Ok(match answer.found {
            Some(thing) if matches!(thing.how, How::Other | How::Beside) => Aim::Not(
                said!(
                    "Didn’t click “{shown}” yet: what is at that place doesn’t say that it’s that",
                    "Klickade inte på ”{shown}”: det syns inte att det är det som finns där"
                ),
                closer,
            ),
            None if words.is_some() && !answer.too_slow => Aim::Not(nothing_there(), closer),
            _ => there,
        })
    }

    /// Find where a drag begins and ends. `Err` says why it can't be done.
    fn aim_both(&mut self, s: &Step) -> Result<[Aimed; 2], Said> {
        let end = Step { action: "drag".into(), x: s.to_x, y: s.to_y, target: s.to_target.clone(), ..Default::default() };
        let start = Step { action: "drag".into(), x: s.x, y: s.y, target: s.target.clone(), beside: s.beside.clone(), ..Default::default() };
        // The end first, since the start is what goes stale the soonest.
        let end = self.aim_one(&end)?;
        Ok([self.aim_one(&start)?, end])
    }

    fn aim_one(&self, s: &Step) -> Result<Aimed, Said> {
        let words = words_of(s);
        let shown = words.map(visible).unwrap_or_default();
        let place = place_of(s);
        let at = place.map(|(x, y)| norm_to_screen_px(self.mon, x, y));
        let answer = words.map(|words| self.find_on_any((words, beside_of(s)), at, Pointed::ToDrag)).unwrap_or_default();
        let here = |f: &&FoundControl| screen_px_to_norm(self.mon, f.x, f.y).is_some();
        if let Some(thing) = answer.found.as_ref().filter(|f| f.how.is_sure() || f.how == How::Like) {
            return Some(thing).filter(here).map(Aimed::on).ok_or_else(|| said!(
                "Didn’t drag: the only “{shown}” near that place is on another screen",
                "Drog inte: ”{shown}” finns bara på en annan skärm"
            ));
        }
        if answer.several > 1 {
            let n = answer.several;
            return Err(said!(
                "Didn’t drag: there are {n} “{shown}” there. Point right in the middle of the one you mean and leave out its words",
                "Drog inte: det finns {n} ”{shown}” där"
            ));
        }
        if answer.found.as_ref().is_some_and(|f| f.how == How::Other) {
            return Err(said!(
                "Didn’t drag: what is at that place doesn’t say that it’s “{shown}”. If nothing is written on it, leave out its words",
                "Drog inte: det syns inte att det är ”{shown}” som finns där"
            ));
        }
        match place.zip(at).filter(|(place, _)| self.looks_the_same(*place)) {
            Some((_, at)) => Ok(Aimed { how: answer.found.map(|f| f.how), ..Aimed::at(at) }),
            None => Err(said!(
                "Didn’t drag: the screen has changed there since the picture you had. Look at the new one",
                "Drog inte: skärmen har ändrats där"
            )),
        }
    }

    // ------------------------------------------------------------ asking first

    /// Look every step up, decide which ones matter, and ask. What the question
    /// says is where the clicks will go. Returns the names of what will be clicked.
    fn look_up_and_ask(&mut self, steps: &mut Vec<Step>) -> Result<Vec<Option<String>>, Ends> {
        let self_pid = std::process::id();
        let front = self.app_for_keys().filter(|f| f.pid != self_pid);
        self.say(t("Checking actions…", "Kontrollerar stegen…").to_string());
        let home = self.mon;
        let focus = self.desk.ask_uia(async |uia| uia.focus_snapshot(home).await);
        let mut helper_failed = focus.is_err();
        let focus = focus.ok().flatten();
        let window = focus.as_ref().and_then(|f| f.window.clone()).unwrap_or_default();

        // Before anything is asked, so the question is about the place that will be
        // clicked. What an earlier step leads to can't be looked up yet, so it waits.
        let mut aimed: Vec<Vec<Aimed>> = Vec::new();
        if self.for_the_ai() {
            let (mut touched, mut led) = (false, false);
            for i in 0..steps.len() {
                let step = steps[i].clone();
                // Nobody is asked about what won't be done.
                let cant = self.cant_be_seen(&step).or_else(|| if has_a_place(&step) || led { None } else { self.keys_are_elsewhere(&step) });
                if let Some(why) = cant {
                    if !touched {
                        self.out.said.push(why);
                        self.out.failed = true;
                    }
                    steps.truncate(i);
                    break;
                }
                led |= leads_keys(&step);
                self.mon = self.screen_for(&step);
                self.too_early = i > 0;
                // The AI gives no place for what comes up when a list has been scrolled, and the same
                // words may be somewhere else already.
                let comes_up = |s: &Step| s.action == "scroll" && words_of(s).is_some();
                if clicks(&step.action) && place_of(&step).is_none() && steps[..i].iter().any(comes_up) {
                    steps.truncate(i);
                    break;
                }
                let found = if clicks(&step.action) {
                    match self.aim(&step)? {
                        // The words may be in a menu that an earlier step brings up, and not about a picture here.
                        Aim::At(place) if touched && place.how == Some(How::Beside) => Err((other_than_asked(), None)),
                        Aim::At(place) => Ok(vec![place]),
                        Aim::Not(why, area) => Err((why, Some(area))),
                    }
                } else if step.action == "drag" {
                    self.aim_both(&step).map(Vec::from).map_err(|why| (why, None))
                } else {
                    Ok(Vec::new())
                };
                match found {
                    Ok(found) => {
                        self.put_at(&mut steps[i], &found);
                        aimed.push(found);
                    }
                    Err(_) if touched => {
                        steps.truncate(i);
                        break;
                    }
                    Err((why, area)) => {
                        self.out.said.push(why);
                        match area {
                            Some(area) => self.out.closer = Some((step, area)),
                            None => self.out.failed = true,
                        }
                        steps.truncate(i);
                        break;
                    }
                }
                touched |= steps[i].action != "copy_region" && !draws(&steps[i].action);
            }
            self.too_early = false;
            let ended_on = std::mem::replace(&mut self.mon, home).index;
            if steps.is_empty() {
                // Something may have been scrolled there instead, and that is what to look at now.
                self.use_screen(ended_on);
                self.uses_this_screen();
            }
        }

        let mut names = Vec::new();
        let mut items = Vec::new();
        let mut places = Vec::new();
        let mut needs_approval = false;
        let mut highest: Option<&'static str> = None;
        // The app that keys will go to. Nobody knows after one is opened or switched to.
        let mut app = front;
        // Where each step ends up, as far as anyone knows.
        let mut goes_to: Vec<Option<String>> = Vec::new();
        let mut mon = home;
        for (i, s) in steps.iter().enumerate() {
            // One without a screen of its own is where the last one was.
            mon = if s.screen.is_some() { self.screen_for(s) } else { mon };
            let keys = s.text.as_deref().filter(|_| s.action == "press").unwrap_or("");
            if s.action == "open" {
                app = None;
            }
            let ends = aimed.get(i).map(Vec::as_slice).unwrap_or_default();
            let at = s.x.zip(s.y).filter(|_| clicks(&s.action) || s.action == "drag").map(|(x, y)| norm_to_screen_px(mon, x, y));
            let at = ends.first().map(|end| end.at).or(at);
            let probed: Option<UiaControlItem> = match at.filter(|_| clicks(&s.action)) {
                Some((px, py)) => {
                    let target_hwnd = self.desk.pc.window_at(px, py);
                    let other_window = target_hwnd != 0 && target_hwnd != self.window;
                    let probe_win = if other_window || window.is_empty() { "*" } else { window.as_str() };
                    let probed = self.desk.ask_uia(async |uia| uia.probe_at(probe_win, px, py, mon).await);
                    helper_failed |= probed.is_err() || (other_window && !matches!(probed, Ok(Some(_))));
                    probed.ok().flatten()
                }
                None => None,
            };
            let found: Vec<&str> = ends.iter().filter_map(|a| a.name.as_deref()).collect();
            // The search knows more kinds of things than the first look does.
            let name = probed.as_ref().map(|c| c.name.as_str()).filter(|n| !n.is_empty()).or(found.first().copied());
            let app_id = app.as_ref().map(|app| app.id.as_str());
            let cost = cost_of(s, probed.is_some(), name, app_id)
                // Glide couldn't look at the button, so it can't call it harmless.
                .or((helper_failed && clicks(&s.action) && probed.is_none()).then_some("unknown"));
            if let Some(cost) = cost {
                let rank = glide_core::controls::cost_rank;
                if highest.is_none_or(|before| rank(cost) < rank(before)) {
                    highest = Some(cost);
                }
            }
            needs_approval |= step_needs_approval(self.group.origin, self.cfg.review, false, s, cost);
            let mut summary = describe_step_sanitized(s);
            for name in if s.action == "drag" { found } else { name.into_iter().collect() } {
                summary.push_str(&format!(" → “{}”", visible(name)));
            }
            names.push(name.filter(|_| clicks(&s.action)).map(str::to_string));
            items.push(ApprovalItem { summary, cost_tag: cost.map(str::to_string) });
            let end = s.to_x.zip(s.to_y).filter(|_| s.action == "drag").map(|(x, y)| norm_to_screen_px(mon, x, y));
            let end = ends.get(1).map(|end| end.at).or(end);
            let grey = ends.iter().find(|end| end.grey).and_then(|end| end.area).map(|area| inside(mon, area));
            let grey = grey.and_then(|area| Some((self.desk.pc.glance_at(mon)?, area)));
            places.push(at.into_iter().chain(end).map(|at| Place { at, looks: self.desk.pc.patch_at(at.0, at.1), grey: grey.clone() }).collect());
            self.judged.push(app_id.map(str::to_string));
            let there = at.map(|(x, y)| self.desk.pc.app_of(self.desk.pc.window_at(x, y)));
            if there.is_some() || matches!(s.action.as_str(), "press" | "type") {
                goes_to.push(there.as_ref().map_or(app.as_ref(), |there| there.as_ref()).map(|app| app.name.clone()));
            } else {
                goes_to.push(None);
            }
            if s.action == "drag" {
                app = end.and_then(|(x, y)| self.desk.pc.app_of(self.desk.pc.window_at(x, y)));
            } else if let Some(there) = there.filter(|_| clicks(&s.action)) {
                app = there;
            } else if clicks(&s.action) || may_go_anywhere(keys) {
                app = None;
            }
        }
        if needs_approval {
            self.check()?;
            self.ask(highest, which_app(&goes_to, &mut items), items)?;
            // The answer was a click or a key in Glide, and it may still be down.
            self.desk.pc.wait_for_free_keys(ms(2000), &|| self.check().is_err());
            self.go_back();
            self.asked = Some(Asked { on: home, focus, places });
        }
        Ok(names)
    }

    /// The app that gets the next keys. Its window may still be behind the one in use, when the
    /// AI looks at another screen.
    fn app_for_keys(&self) -> Option<FrontApp> {
        match self.keys {
            Keys::Opened(window) if !self.desk.pc.in_front(window) => self.desk.pc.app_of(window),
            _ => self.desk.pc.front_app(),
        }
    }

    /// Give a step the places that were found for it.
    fn put_at(&self, step: &mut Step, found: &[Aimed]) {
        // Something near the edge may be on the next screen, and then the AI's place stays.
        let place = |aimed: &Aimed| screen_px_to_norm(self.mon, aimed.at.0, aimed.at.1);
        if let Some((x, y)) = found.first().and_then(place) {
            (step.x, step.y) = (Some(x), Some(y));
        }
        if let Some((x, y)) = found.get(1).and_then(place) {
            (step.to_x, step.to_y) = (Some(x), Some(y));
        }
    }

    /// Ask the person and wait for the answer. Only they can say yes, and no answer
    /// is a no (ASK-1, ASK-2).
    fn ask(&mut self, highest: Option<&str>, app: Option<String>, items: Vec<ApprovalItem>) -> Result<(), Ends> {
        let title = match highest {
            Some("pay") => t("Approve payment action?", "Godkänn att betala?"),
            Some("delete") => t("Approve delete action?", "Godkänn att ta bort?"),
            Some("run") => t("Approve run / command action?", "Godkänn att köra ett kommando?"),
            Some("send") => t("Approve send / submit action?", "Godkänn att skicka?"),
            Some("move") => t("Approve move / rename action?", "Godkänn att flytta eller byta namn?"),
            Some("agree") => t("Approve agreement / confirmation?", "Godkänn att acceptera eller installera?"),
            Some("record") => t("Approve screen recording?", "Godkänn att spela in skärmen?"),
            _ => t("Approve desktop actions?", "Godkänn det här?"),
        };
        let reason = app.map(|a| tf!("In {}", "I {}", visible(&a))).unwrap_or_default();
        let (reply, answer) = oneshot::channel();
        let question = &self.desk.person.question;
        self.desk.overlay.set_asking(true);
        question.comes_up();
        self.desk.ui.tell(UiEvent::ApprovalNeeded(ApprovalPrompt { title: title.to_string(), reason, items, reply }));
        let over = async {
            while self.check().is_ok() && question.is_up() {
                tokio::time::sleep(ms(30)).await;
            }
        };
        let approved = self.desk.rt.block_on(async {
            tokio::select! {
                answer = answer => answer.unwrap_or(false),
                _ = tokio::time::sleep(Duration::from_secs(24)) => false,
                _ = over => false,
            }
        });
        self.desk.overlay.set_asking(false);
        question.goes();
        self.check()?;
        // What they said meanwhile was about the question, so it holds and ends nothing.
        self.group.heard.fetch_max(self.desk.person.voice.times(), Ordering::SeqCst);
        if approved { Ok(()) } else { Err(Ends::Denied) }
    }

    /// Whether a click or a drag still goes to what the person said yes to.
    fn is_what_was_asked(&self, number: usize, at: &[(i32, i32)]) -> bool {
        let Some(places) = self.asked.as_ref().and_then(|asked| asked.places.get(number - 1)) else { return true };
        places.iter().zip(at).all(|(then, at)| {
            let near = (then.at.0 - at.0).abs().max((then.at.1 - at.1).abs()) <= 12;
            // What was grey looks different when it has woken, but the rest of its row doesn't.
            let has_woken = then.grey.as_ref().zip(self.glance()).is_some_and(|((before, thing), now)| !before.row_changed(&now, *thing));
            // An earlier step on this screen may well have changed how it looks.
            let same = has_woken
                || (self.touched && self.out.used.contains(&self.mon.index))
                || then.looks.as_ref().zip(self.desk.pc.patch_at(then.at.0, then.at.1)).is_none_or(|(before, now)| before.same(&now));
            near && same
        })
    }

    /// Look again before keys that were asked about, or that nobody was asked about
    /// because of the app they were for. Returns why they can't be pressed any more.
    fn changed_since_asked(&mut self, step: &Step, index: usize) -> Result<Option<Said>, Ends> {
        if self.cfg.allow_all || !matches!(step.action.as_str(), "type" | "press") {
            return Ok(None);
        }
        // Always check the destination app even after an earlier step touched the screen.
        let now_app = self.app_for_keys().map(|app| app.id);
        if self.judged.get(index).is_some_and(|app| *app != now_app) {
            let cost = cost_of(step, false, None, now_app.as_deref());
            if step_needs_approval(self.group.origin, self.cfg.review, false, step, cost) {
                return Ok(Some(said!(
                    "Stopped before the keys: another app is in front than when they were checked. Look at the picture, and send them again if they are for that one",
                    "Stoppat. Ett annat program är framme nu, så det behöver kontrolleras igen."
                )));
            }
        }
        let Some(asked) = &self.asked else {
            return Ok(None);
        };
        // What Glide has done since then may have moved focus inside the same approved app.
        if self.touched {
            return Ok(None);
        }
        let mon = asked.on;
        let now = self.desk.ask_uia(async |uia| uia.focus_snapshot(mon).await).ok().flatten();
        let changed = match (asked.focus.as_ref(), now.as_ref()) {
            (Some(before), Some(now)) => !matches!(guard_key_area(before, now, false), KeyAreaResult::Area(_)),
            (Some(_), None) => true,
            (None, _) => false,
        };
        Ok(changed.then(|| said!(
            "Stopped: the window or the text box changed before anything was typed",
            "Stoppat. Fönstret eller textrutan ändrades innan Glide skrev."
        )))
    }

    // ------------------------------------------------------------ the steps

    fn open(&mut self, step: &Step, more: bool) -> Result<Next, Ends> {
        let name = step.text.as_deref().unwrap_or("").to_string();
        let asked = visible(&name);
        let early = self.for_the_ai().then(|| self.desk.person.take_opened(&name)).flatten();
        let early = early.and_then(|hwnd| self.desk.pc.list_windows(std::process::id()).into_iter().find(|w| w.hwnd == hwnd));
        // Google may have heard the name wrong, and then the AI guesses at something else.
        let theirs = self.to_open.take().filter(|_| early.is_none());
        let another = theirs.and_then(|said| Some((self.desk.pc.meant_another(&said, &name, self.cfg.allow_all)?, said)));
        // It may be open by now, since Whisper heard the name right.
        if let Some((app, said)) = another.filter(|(app, _)| !self.desk.person.has_opened_this(app)) {
            let (app, shown, for_people) = (visible(&app), visible(&said), shown_name(&asked));
            let why = said!(
                "Didn’t open “{asked}” yet: the user asked for “{shown}”, and an app here is called “{app}”, which is almost the same. A name is often heard a letter or two wrong, so that is most likely the one they want. `open` it, or “{asked}” once more if you know that they mean that. If you can’t tell, ask them",
                "Öppnade inte ”{for_people}” än. Det finns ett program som heter ”{app}”"
            );
            self.out.told_of = Some(said);
            return self.fail(why);
        }
        // A splash screen isn't the app. `open` remembers it and goes on waiting.
        let opened = match early.filter(|window| !window.looks_unfinished()) {
            Some(window) => {
                let in_front = self.desk.pc.bring_forward(window.hwnd, &|| self.check().is_err());
                glide_core::open::Opened { window: Some(window), was_open: false, in_front, name: None, unfinished: false }
            }
            None => {
                let thing = match self.desk.pc.what_is(&name, self.cfg.allow_all) {
                    Ok(thing) => thing,
                    Err(mut why) => {
                        // What looks like an address or a file has got its own advice.
                        if !name.contains(['.', '/', ':', '\\']) {
                            why.english.push_str(" If it’s a website, `open` its address, such as youtube.com");
                        }
                        return self.fail(why);
                    }
                };
                self.before = self.glance();
                // What they press in Glide itself meanwhile is for Glide, and ends nothing.
                let in_glide = || self.desk.person.busy() || self.desk.pc.active_window_pid() == std::process::id();
                let (hands, elsewhere) = (RefCell::new(self.desk.pc.hands()), Cell::new(None::<Instant>));
                let stop = || {
                    let mut hands = hands.borrow_mut();
                    if in_glide() {
                        // A click there, and the shortcut, take a moment to arrive.
                        elsewhere.set(elsewhere.get().filter(|at| at.elapsed() > ms(150)));
                        hands.forget();
                    } else if hands.used() == Used::Pressed {
                        elsewhere.set(elsewhere.get().or_else(|| Some(Instant::now())));
                        hands.forget();
                    }
                    self.check().is_err()
                };
                let ui = self.desk.ui.clone();
                // Someone who holds the shortcut talks, and wants to see it at once.
                let writes = || self.desk.person.writing.load(Ordering::SeqCst);
                let opened = self.desk.pc.open(&thing, &stop, &writes, &|text: &str| ui.status(text, WaveMode::Acting));
                if elsewhere.get().is_none() {
                    self.hands.forget();
                }
                match opened {
                    Ok(opened) => opened,
                    Err(why) => {
                        self.check()?;
                        let for_people = shown_name(&asked);
                        return self.fail(said!("Couldn’t open “{asked}”", "Kunde inte öppna ”{for_people}”").and(why));
                    }
                }
            }
        };
        // Whoever asked hears what it's called here, when that is something else.
        let (shown, en, sv) = match opened.name.as_deref().map(visible) {
            Some(name) => (name, format!(" (the closest to “{asked}”)"), format!(" (närmast ”{asked}”)")),
            None => (asked, String::new(), String::new()),
        };
        let for_people = shown_name(&shown);
        let Some(window) = opened.window else {
            self.did(
                said!(
                    "Started “{shown}”{en}, but no window has come up yet. It may still be loading, or only sit beside the clock. Don’t open it again: wait and look",
                    "Startade ”{for_people}”{sv}, men inget fönster har kommit upp än"
                ),
                step,
            )?;
            return Ok(Next::LookFirst);
        };
        self.out.window = Some(window.hwnd);
        self.use_screen(window.monitor_index);
        self.desk.last_target.store(window.hwnd, Ordering::Relaxed);
        self.window = window.hwnd;
        if opened.unfinished {
            self.did(
                said!(
                    "Started “{shown}”{en}, but only a small window has come up so far, maybe a splash screen. Wait for the next one",
                    "Startade ”{for_people}”{sv}, men bara ett litet fönster har kommit upp än"
                ),
                step,
            )?;
            return Ok(Next::LookFirst);
        }
        if !opened.in_front {
            self.did(
                said!(
                    "“{shown}”{en} is open, but Windows keeps another window in front of it. Click on it, or press alt+tab",
                    "”{for_people}”{sv} är öppet, men ett annat fönster ligger framför"
                ),
                step,
            )?;
            return Ok(Next::LookFirst);
        }
        self.keys = Keys::Opened(window.hwnd);
        self.desk.wake();
        if self.desk.pc.out_of_reach(window.hwnd) {
            self.did(said!("Opened “{shown}”{en}", "Öppnade ”{for_people}”{sv}").and(out_of_reach()), step)?;
            return Ok(Next::LookFirst);
        }
        self.did(
            match opened.was_open {
                true => said!("Brought “{shown}”{en} to the front. It was open already", "Tog fram ”{for_people}”{sv}, som redan var öppet"),
                false => said!("Opened “{shown}”{en}", "Öppnade ”{for_people}”{sv}"),
            },
            step,
        )?;
        if more {
            self.desk.pc.wait_for_keys(ms(1500), &|| self.check().is_err());
        }
        Ok(Next::Go)
    }

    /// Glide's own pointer goes there first, so that people can follow. Theirs stays
    /// where it is until the click.
    fn show_pointer(&mut self, to: (i32, i32), clicking: bool) -> Result<(), Ends> {
        if !self.for_the_ai() {
            return Ok(());
        }
        let from = self.desk.pc.cursor_pixels().unwrap_or(to);
        let duration = ms(self.cfg.cursor_speed.move_duration_ms());
        let began = Instant::now();
        loop {
            self.check()?;
            let part = if duration.is_zero() { 1.0 } else { (began.elapsed().as_secs_f64() / duration.as_secs_f64()).min(1.0) };
            let eased = 1.0 - (1.0 - part).powi(3);
            let along = |a: i32, b: i32| a + ((b - a) as f64 * eased).round() as i32;
            let cursor = AiCursor {
                px: along(from.0, to.0) - self.mon.x,
                py: along(from.1, to.1) - self.mon.y,
                clicking: clicking && part >= 1.0,
            };
            self.desk.overlay.show_with_cursor(self.mon, Vec::new(), self.drawings_here(), true, Some(cursor));
            if part >= 1.0 {
                return Ok(());
            }
            std::thread::sleep(ms(12));
        }
    }

    fn click(&mut self, asked: &Step, name: Option<String>, number: usize, count: usize) -> Result<Next, Ends> {
        let mut step = asked.clone();
        let mut aimed = if self.for_the_ai() {
            match self.aim(&step)? {
                Aim::At(aimed) => aimed,
                Aim::Not(why, area) => {
                    self.out.said.push(why);
                    self.out.closer = Some((self.as_pointed(step), area));
                    return Ok(Next::LookFirst);
                }
            }
        } else {
            let at = match place_of(&step) {
                Some((x, y)) => norm_to_screen_px(self.mon, x, y),
                // “Click”, said by a person, means where they point.
                None => match self.desk.pc.cursor_pixels() {
                    Ok(at) => at,
                    Err(why) => return self.fail(said!("Couldn’t click", "{why}")),
                },
            };
            // What Glide has found by itself for someone who still talks.
            Aimed { name: step.target.clone().filter(|_| self.group.origin == Origin::Early), ..Aimed::at(at) }
        };
        if let Some(name) = aimed.name.as_deref().or(name.as_deref()) {
            self.say(progress_text(&step, Some(name), number, count));
        }
        if !self.is_what_was_asked(number, &[aimed.at]) {
            return self.fail(other_than_asked());
        }
        let right = step.action == "right_click";
        let times = if step.action == "double_click" { 2 } else { 1 };
        for attempt in 1..=4 {
            if self.desk.pc.out_of_reach(self.desk.pc.window_at(aimed.at.0, aimed.at.1)) {
                return self.fail(out_of_reach());
            }
            let looks = self.desk.pc.patch_at(aimed.at.0, aimed.at.1);
            self.show_pointer(aimed.at, true)?;
            if self.after_you(true, true)? {
                self.go_back();
            }
            // It may have moved in the meantime, as when a page goes on loading.
            let moved = looks.zip(self.desk.pc.patch_at(aimed.at.0, aimed.at.1)).is_some_and(|(before, now)| !before.same(&now));
            if self.group.origin == Origin::Early {
                let Some(target) = &self.group.early_target else {
                    return self.fail(other_than_asked());
                };
                let same_place = (aimed.at.0 - target.at.0).abs().max((aimed.at.1 - target.at.1).abs()) <= 2;
                let same_window = self.desk.pc.window_at(aimed.at.0, aimed.at.1) == target.window;
                let patch_ok = target
                    .patch
                    .as_ref()
                    .zip(self.desk.pc.patch_at(aimed.at.0, aimed.at.1))
                    .is_some_and(|(before, now)| before.same(&now));
                if moved || !same_place || !same_window || !patch_ok {
                    return self.fail(other_than_asked());
                }
                let mon = self.mon;
                let probed = self.desk.ask_uia(async |uia| uia.probe_at("*", aimed.at.0, aimed.at.1, mon).await);
                let Ok(Some(now_ctrl)) = probed else {
                    return self.fail(other_than_asked());
                };
                let app_id = self.desk.pc.app_of(target.window).map(|a| a.id);
                let safe = now_ctrl.name.trim().eq_ignore_ascii_case(target.name.trim())
                    && glide_core::controls::only_shows(&now_ctrl.name)
                    && cost_of(&step, true, Some(&now_ctrl.name), app_id.as_deref()).is_none();
                if !safe {
                    return self.fail(other_than_asked());
                }
            }
            // A yes was only for what was there, also when it has no name.
            if moved && !self.is_what_was_asked(number, &[aimed.at]) {
                return self.fail(other_than_asked());
            }
            if moved && attempt < 4 && self.for_the_ai() && aimed.how.is_some_and(How::is_sure) {
                match self.aim(&step)? {
                    // A yes was only for the one that was there.
                    Aim::At(again) if !self.is_what_was_asked(number, &[again.at]) => return self.fail(other_than_asked()),
                    Aim::At(again) => {
                        aimed = again;
                        continue;
                    }
                    Aim::Not(why, area) => {
                        self.out.said.push(why);
                        self.out.closer = Some((self.as_pointed(step), area));
                        return Ok(Next::LookFirst);
                    }
                }
            }
            self.desk.pc.wait_for_free_keys(ms(2000), &|| self.check().is_err());
            // Glide's bar may be in the way of what the AI points at, or of a number.
            let through = (self.group.origin != Origin::LocalCommand).then(|| self.desk.pc.let_through(&[aimed.at]));
            let clicked_in = self.desk.pc.window_at(aimed.at.0, aimed.at.1);
            let focus = if self.text_comes && self.for_the_ai() { self.focus() } else { None };
            let in_a_menu = aimed.menu || focus.as_ref().is_some_and(|focus| focus.menu);
            let dots = [words_of(&step), aimed.name.as_deref()].into_iter().flatten().any(|name| name.ends_with('…') || name.ends_with("..."));
            let had_it = BeforeAClick { focus, front: self.desk.pc.active_window(), clicked_in, in_a_menu, dots };
            let copying = is_to_copy(&step, aimed.name.as_deref()).then(|| self.desk.pc.times_copied());
            let (mut before, mut place_before) = (None, None);
            let rest = self.cfg.cursor_speed.rest();
            let result = self.desk.pc.send_click(aimed.at.0, aimed.at.1, right, times, rest, &mut || {
                before = self.desk.pc.glance_at(self.mon);
                place_before = self.desk.pc.patch_at(aimed.at.0, aimed.at.1);
                self.check().is_ok()
            });
            drop(through);
            self.hands.forget();
            match result {
                Ok(Clicked::Yes) => {
                    (self.before, self.place_before) = (before, place_before);
                    (self.keys, self.clicked_in) = (self.keys_after_a_click_in(clicked_in), clicked_in);
                    // Any other window in front after this has come because of it.
                    if self.desk.window_in_use() == clicked_in {
                        // It may lie over both screens.
                        let on = self.desk.pc.monitor_for_window(clicked_in).map(|m| m.index);
                        self.saw = Windows { in_use: clicked_in, on, in_front: clicked_in };
                    }
                    self.led = Some(Led::ToAField(had_it));
                    self.clicked_at = Some((aimed.at.0 - self.mon.x, aimed.at.1 - self.mon.y));
                    self.clicked = aimed.area.map(|area| inside(self.mon, area));
                    self.in_a_menu = aimed.menu;
                    if let Some((x, y)) = screen_px_to_norm(self.mon, aimed.at.0, aimed.at.1) {
                        (step.x, step.y) = (Some(x), Some(y));
                    }
                    self.out.on_grey = aimed.grey;
                    self.switched = aimed.on.zip(aimed.area).map(|(was_on, [_, top, _, height])| Switched {
                        at: aimed.at,
                        was_on,
                        looked: self.place_before.clone(),
                        rows: (top, height),
                        words: words_of(&step).map(visible).unwrap_or_default(),
                        line: self.out.said.len(),
                    });
                    self.did(clicked(&step, aimed.how), asked)?;
                    let Some(before) = copying else { return Ok(Next::Go) };
                    // A link may have to come from a server first. And what is copied on another PC may stay there.
                    let far_away = self.desk.pc.front_app().is_some_and(|app| glide_core::controls::is_another_pc(&app.id));
                    let ends = self.for_the_ai() && (self.pasted == Pasted::Elsewhere || (self.pasted == Pasted::Here && !far_away));
                    return self.tell_if_copied(before, ends.then_some(ms(2000)), ends);
                }
                Ok(Clicked::NotNow) => self.check()?,
                // Their hand is on the mouse. `after_you` waits for it.
                Ok(Clicked::PersonMoves) => {
                    self.rest(ms(150))?;
                }
                Err(why) => return self.fail(said!("Windows kept the click from getting there", "{why}")),
            }
        }
        self.fail(said!("Didn’t click: the person was moving the mouse all the time", "Klickade inte. Musen rörde sig hela tiden."))
    }

    fn drag(&mut self, asked: &Step, number: usize) -> Result<Next, Ends> {
        let mut step = asked.clone();
        let mut names = [None, None];
        // What the person has said yes to is exactly where it goes.
        if self.for_the_ai() && self.asked.is_none() {
            match self.aim_both(&step) {
                Ok(both) => {
                    self.put_at(&mut step, &both);
                    names = both.map(|end| end.name.filter(|_| end.how.is_some_and(How::is_sure)));
                }
                Err(why) => return self.fail(why),
            }
        }
        let from = norm_to_screen_px(self.mon, step.x.unwrap_or(500.0), step.y.unwrap_or(500.0));
        let to = norm_to_screen_px(self.mon, step.to_x.unwrap_or(500.0), step.to_y.unwrap_or(500.0));
        if !self.is_what_was_asked(number, &[from, to]) {
            return self.fail(other_than_asked());
        }
        if self.desk.pc.out_of_reach(self.desk.pc.window_at(from.0, from.1)) {
            return self.fail(out_of_reach());
        }
        self.show_pointer(from, true)?;
        if self.after_you(true, true)? {
            self.go_back();
        }
        self.desk.pc.wait_for_free_keys(ms(2000), &|| self.check().is_err());
        self.check()?;
        // It may have moved in the meantime, and a yes was only for what was there.
        if !self.is_what_was_asked(number, &[from, to]) {
            return self.fail(other_than_asked());
        }
        self.before = self.glance();
        let _through = self.for_the_ai().then(|| self.desk.pc.let_through(&[from, to]));
        let (overlay, mon, drawn, border) = (&self.desk.overlay, self.mon, self.drawings_here(), self.for_the_ai());
        let duration = ms(self.cfg.cursor_speed.move_duration_ms().max(250));
        // Only Stop ends it halfway. Anything else would drop the thing anywhere.
        let stop = || self.group.stopped.load(Ordering::SeqCst) || self.desk.cancel.load(Ordering::SeqCst);
        let dragged = self.desk.pc.send_drag(from, to, duration, &stop, &mut |x, y| {
            let cursor = AiCursor { px: x - mon.x, py: y - mon.y, clicking: true };
            overlay.show_with_cursor(mon, Vec::new(), drawn.clone(), border, Some(cursor));
        });
        self.hands.forget();
        match dragged {
            // Told also when something new has been said meanwhile.
            Ok(()) => {
                self.clicked_at = None;
                self.clicked_in = self.desk.pc.window_at(to.0, to.1);
                self.keys = self.keys_after_a_click_in(self.clicked_in);
                self.led = None;
                let place = |x: Option<f64>, y: Option<f64>| format!("({:.0}, {:.0})", x.unwrap_or(0.0), y.unwrap_or(0.0));
                let what = |name: &Option<String>, at: String| name.as_deref().map_or(at, |name| format!("“{}”", visible(name)));
                let (from, to) = (what(&names[0], place(step.x, step.y)), what(&names[1], place(step.to_x, step.to_y)));
                self.did(
                    said!("Dragged from {from} to {to}. Check in the picture that it ended up there", "Drog från {from} till {to}"),
                    asked,
                )
            }
            Err(why) => {
                self.check()?;
                self.fail(said!("Windows kept the drag from getting there", "{why}"))
            }
        }
    }

    /// Rest the pointer on something, for what only shows up then.
    fn point_at(&mut self, step: &Step) -> Result<Next, Ends> {
        let mut step = step.clone();
        let found = self.put_on_words(&mut step);
        let (x, y) = (step.x.unwrap_or(500.0), step.y.unwrap_or(500.0));
        let at = norm_to_screen_px(self.mon, x, y);
        self.show_pointer(at, false)?;
        self.before = self.glance();
        self.clicked_at = None;
        if let Err(why) = self.desk.pc.move_cursor(at.0, at.1) {
            return self.fail(said!("Couldn’t move the pointer", "{why}"));
        }
        self.hands.forget();
        // Windows shows what is hidden under a pointer that rests for so long.
        self.rest(ms(450))?;
        let what = said!("Pointed at ({x:.0}, {y:.0})", "Pekade på ({x:.0}, {y:.0})");
        self.did(if found { what } else { what.and(maybe_beside()) }, &step)
    }

    /// The middle of the window in use. It may be on another screen than the one the AI sees.
    fn middle_of_it(&self) -> (i32, i32) {
        let inside = |(x, y): &(i32, i32)| {
            (self.mon.x..self.mon.x + self.mon.width).contains(x) && (self.mon.y..self.mon.y + self.mon.height).contains(y)
        };
        let there = [self.window, self.front_here()].into_iter().filter_map(|window| self.desk.pc.middle_of(window)).find(inside);
        there.unwrap_or_else(|| norm_to_screen_px(self.mon, 500.0, 500.0))
    }

    fn scroll(&mut self, step: &Step, more: bool) -> Result<Next, Ends> {
        // The wheel turns what is under the pointer, which may be Glide's own bar.
        let at = place_of(step).map(|(x, y)| norm_to_screen_px(self.mon, x, y)).or_else(|| match self.for_the_ai() {
            true => Some(self.middle_of_it()),
            false => self.desk.pc.middle_of(self.window),
        });
        if at.is_some_and(|at| self.desk.pc.out_of_reach(self.desk.pc.window_at(at.0, at.1))) {
            return self.fail(out_of_reach());
        }
        if let Some((words, at)) = words_of(step).filter(|_| self.for_the_ai()).zip(at) {
            return self.scroll_to(step, words, at, more);
        }
        let mut dy = wheel(step.dy.unwrap_or(600.0));
        let (english, swedish) = up_or_down(dy);
        let far = dy.abs();
        let window = self.desk.window_in_use();
        let already = self.scrolled.take().filter(|been| at.is_some_and(|at| been.is_it(dy, window, self.mon, at)));
        if let Some(been) = already {
            (self.out.counted_off, self.scroll_counted) = (true, true);
            let left = dy.abs() - been.dy.abs();
            if left <= 0 {
                self.scrolled = (left < 0).then(|| EarlyScroll { dy: been.dy - dy, ..been });
                // An AI that hears that it wasn't done again asks for it once more.
                return self.did(said!("Scrolled {english} by {far}, while the user was still talking", "Bläddrade {swedish}"), step);
            }
            dy -= been.dy;
        }
        let moved = self.turn_the_wheel(dy, at, Duration::ZERO)?;
        self.out.scrolled = self.moved_in.filter(|_| moved == Some(true)).map(|area| EarlyScroll { dy, window, screen: self.mon.index, area });
        self.did(
            match moved {
                Some(false) => said!(
                    "Scrolled {english} by {far}, but nothing moved. It may be at the end, or there is nothing to scroll there: give x and y on what should scroll",
                    "Bläddrade {swedish}, men inget rörde sig. Sidan kan vara slut"
                ),
                _ => said!("Scrolled {english} by {far}", "Bläddrade {swedish}"),
            },
            step,
        )
    }

    /// The person goes first, and lets go of the keys and the mouse. With Ctrl held the wheel makes a
    /// page larger or smaller, and they may be about to press Glide's shortcut. Someone who goes on
    /// holding it does something else.
    fn have_let_go(&mut self) -> Result<(), Ends> {
        if self.desk.pc.holds_something() {
            self.desk.pc.wait_for_free_keys(ms(2000), &|| self.check().is_err());
        }
        if self.after_you(true, true)? {
            self.go_back();
        }
        if self.desk.pc.holds_something() { Err(Ends::TookOver) } else { Ok(()) }
    }

    /// Returns whether anything moved, if anyone can tell. An app may be late, so it only says that
    /// nothing did after `most`.
    fn turn_the_wheel(&mut self, dy: i32, at: Option<(i32, i32)>, most: Duration) -> Result<Option<bool>, Ends> {
        let (before, _through) = loop {
            self.have_let_go()?;
            if let Some(at) = at {
                let _ = self.desk.pc.move_cursor(at.0, at.1);
                self.rest(ms(30))?;
            }
            let through = at.map(|at| self.desk.pc.let_through(&[at]));
            let before = self.glance();
            if !self.desk.pc.holds_something() {
                break (before, through);
            }
        };
        self.desk.pc.send_scroll(dy, &|| self.desk.pc.holds_something() || self.check().is_err());
        // They may have clicked somewhere since anyone looked.
        if self.desk.pc.active_window_pid() != std::process::id() {
            self.they_went_elsewhere()?;
        }
        self.hands.forget();
        self.moved_in = None;
        let Some(before) = before else { return Ok(None) };
        let there = at.map(|(x, y)| (x - self.mon.x, y - self.mon.y));
        let (mut last, mut moved, began) = (before.clone(), None, Instant::now());
        for (n, wait) in [140, 60, 220, 200, 200, 200, 200].into_iter().enumerate() {
            // It has been scrolled, also when something new is said meanwhile.
            if self.rest(ms(wait)).is_err() {
                break;
            }
            let Some(now) = self.glance() else { break };
            // A film beside the list moves by itself, and goes on with it. A page that glides
            // comes to rest.
            moved = Some(there.is_some_and(|at| before.changed_at(&now, at)) || now.came_up(&last, &before));
            let is_over = n > 2 || (n > 1 && before.moves(&now) == Moves::No);
            if moved == Some(true) || (is_over && began.elapsed() >= most) {
                self.moved_in = before.changed_in(&now);
                break;
            }
            last = now;
        }
        Ok(moved)
    }

    /// An AI may take for granted that something is in a list, and click where it ought to be.
    /// When the app has it further down or up, or the row that it's on, the AI gets to see that.
    /// But an arrow may be called something else than the AI says, so what is there has to be a
    /// row, and it's only done once. Returns the words that Glide has scrolled to.
    fn brings_on(&mut self, words: Option<&str>, beside: &str, answer: &Answer, at: Option<(i32, i32)>) -> Result<Option<String>, Ends> {
        let Some(words) = words.filter(|_| !self.too_early) else { return Ok(None) };
        let another = beside.is_empty() && (answer.several > 0 || answer.found.as_ref().is_some_and(|f| f.how != How::Other || !f.row));
        let missing = if beside.is_empty() { words } else { beside };
        if another || self.group.brought_on.iter().any(|been| been == missing) {
            return Ok(None);
        }
        let at = at.unwrap_or_else(|| self.middle_of_it());
        // It may be right there, only further from the place than an AI points wrong.
        let is_missing = self.can_be_seen(missing, at, false).is_some_and(|sight| sight.words == InSight::No);
        let is_there = is_missing && self.app_scrolls_to(missing, at, !beside.is_empty(), true)?.found.is_some();
        Ok(is_there.then(|| missing.to_string()))
    }

    /// Get the app itself to scroll to something that it has further down or up in the list at a
    /// place, or else in the window. `surely` when the words are on it, and don't say what a
    /// picture looks like.
    fn app_scrolls_to(&mut self, words: &str, at: (i32, i32), surely: bool, only_in_the_list: bool) -> Result<Answer, Ends> {
        // Looking for them took a while, and someone may be about to click there.
        if self.after_you(true, true)? {
            self.go_back();
        }
        let scale = self.desk.pc.monitor_scale(self.mon) as f64;
        Ok(self.desk.ask_uia(async |uia| uia.scroll_to(words, at, scale, surely, only_in_the_list).await))
    }

    /// Whether some words can be seen in the window at a place, or only in the list there. `None`
    /// when it's too slow to tell.
    fn can_be_seen(&self, words: &str, at: (i32, i32), in_the_list: bool) -> Option<Sight> {
        let scale = self.desk.pc.monitor_scale(self.mon) as f64;
        let mut sight = self.desk.ask_uia(async |uia| uia.can_be_seen(words, at, scale, in_the_list).await)?;
        // The AI doesn't see the other screen.
        if matches!(sight.words, InSight::There((x, y)) if screen_px_to_norm(self.mon, x, y).is_none()) {
            sight.words = InSight::No;
        }
        Some(sight)
    }

    /// Scroll until some words can be seen. Many apps know where they are. In the others, the
    /// wheel is turned a little at a time, and Glide looks after each turn. `more` when other steps
    /// come after it.
    fn scroll_to(&mut self, step: &Step, words: &str, at: (i32, i32), more: bool) -> Result<Next, Ends> {
        let shown = visible(words);
        let before = self.can_be_seen(words, at, true);
        if before.is_some_and(|sight| matches!(sight.words, InSight::There(_))) {
            self.did(said!(
                "“{shown}” can be seen already, so nothing was scrolled. To scroll anyway, use `scroll` with `dy`",
                "”{shown}” syns redan"
            ), step)?;
            // The AI hasn't noticed it there, or means another one.
            return Ok(Next::LookFirst);
        }
        let answer = self.app_scrolls_to(words, at, true, false)?;
        let once_more = self.group.brought_on.iter().any(|been| been == words);
        let place = match answer.found {
            Some(thing) => (thing.x, thing.y),
            // A heading may well be what it means: “Garanti och reklamation” for “Garanti”. Or it's
            // “Möte med Karin Ek”, and her own row is further down.
            None if before.is_some_and(|sight| sight.words == InSight::InAText) && !once_more => {
                return self.only_in_a_text(words, step);
            }
            None => match self.look_further(step, words, at, before.and_then(|sight| sight.pane), once_more)? {
                Ok(Some(place)) => place,
                Ok(None) => return self.only_in_a_text(words, step),
                Err(why) => {
                    self.did(why, step)?;
                    return Ok(Next::LookFirst);
                }
            },
        };
        self.scrolled_to = Some((words.to_string(), place));
        // A real AI took that for a click, and said that it was done.
        let but = if more && !answer.elsewhere { "" } else { ". It can be seen now, and nothing has been clicked" };
        self.did(said!("Scrolled to “{shown}”{but}", "Bläddrade till ”{shown}”"), step)?;
        // It isn't in the list that the AI pointed at.
        Ok(if answer.elsewhere { Next::LookFirst } else { Next::Go })
    }

    /// The words can only be seen in the middle of a longer text. The AI has to see whether that is
    /// what it means, and may ask Glide to go on.
    fn only_in_a_text(&mut self, words: &str, step: &Step) -> Result<Next, Ends> {
        let shown = visible(words);
        self.out.brought_on = Some(words.to_string());
        self.did(said!(
            "“{shown}” can be seen now, but only in a longer text, and nothing has been clicked. If that isn’t it, ask for the same again, and Glide looks further on for one that is called just that",
            "”{shown}” syns, men bara mitt i en text"
        ), step)?;
        Ok(Next::LookFirst)
    }

    /// Turn the wheel until some words can be seen: down and then up, or up first if the AI says
    /// so. `only_whole` when the middle of a longer text doesn't count.
    fn look_further(&mut self, step: &Step, words: &str, at: (i32, i32), pane: Option<Pane>, only_whole: bool) -> Result<Came, Ends> {
        // It often says how far, too, and that is only a guess.
        let ways = if step.dy.is_some_and(|dy| dy < 0.0) { [-1, 1] } else { [1, -1] };
        // A small list may only have room for one notch, and what is passed over is never seen.
        let notches = if pane.is_some() || place_of(step).is_some() { 1 } else { 2 };
        let mut search = Search::new(words, at, pane, only_whole);
        match self.search(&mut search, ways, notches) {
            Ok(found) => Ok(found),
            Err(Lost::Ends(ends)) => Err(ends),
            Err(Lost::TooSlow) => {
                let shown = visible(words);
                Ok(Err(said!(
                    "Scrolled a little, but the app is too slow to tell whether “{shown}” is there. Look at the picture",
                    "Bläddrade lite, men programmet svarar för långsamt för att hitta ”{shown}”"
                )))
            }
        }
    }

    fn search(&mut self, search: &mut Search, ways: [i32; 2], mut notches: i32) -> Result<Came, Lost> {
        /// Nobody waits longer than this for a long page.
        const MOST: Duration = Duration::from_secs(15);
        /// An app with much to do may be slow to scroll, but not so many times in a row.
        const TRIES: usize = 3;
        /// So long the wheel turns for something else than the page.
        const FOR_A_MAP: Duration = Duration::from_secs(5);
        let shown = visible(search.words);
        // How far the wheel has turned this way, and with the last turn.
        let (mut gone, mut last, mut has_moved) = (0, 0, false);
        // It stood still, although it said that there was more.
        let mut stuck = false;
        // How it was when its end had come.
        let mut end: Option<Pane> = None;
        for way in ways {
            let (english, _) = up_or_down(way);
            // Back to where it began, and on from there. The list knows best how far that is, since a
            // turn that comes to its end is a short one. But it's no longer than the wheel has turned.
            let far = search.list.zip(search.known).filter(|_| search.one > 0.0).map(|(began, now)| began.has_gone(&now) / search.one);
            let back = far.map_or(gone - last, |far| gone.min(far.ceil() as i32 * NOTCH));
            if back > 0 {
                let from = search.known;
                let turn = self.turn_and_look(search, way * back)?;
                if turn.moved && search.sight == InSight::No {
                    // It takes a while to glide so far.
                    self.comes_to_rest(search)?;
                }
                // It may have gone past where it began.
                if let Some(((began, from), now)) = search.list.zip(from).zip(search.pane) {
                    let past = f64::from(way) * began.down_to(&now);
                    self.look_at_what_went_by(search, way, past, back / NOTCH, from.has_gone(&now) * f64::from(NOTCH) / f64::from(back))?;
                }
                if search.sight != InSight::No {
                    return self.stays_in_sight(search);
                }
            }
            // It gets as long this way.
            search.stands_still = search.stands_still.map(|_| Instant::now());
            // How many times it has stood still, and how many notches that was.
            let (mut tries, mut turned) = (0, 0);
            (gone, last) = (0, 0);
            loop {
                // A browser goes on with the page when a list on it has come to its end. A list that
                // the page draws by itself may say so all the time.
                if search.stands_still.is_none() && search.pane.is_some_and(|pane| !pane.goes_on(way)) {
                    if gone == 0 || !self.gets_more(search, way)? {
                        end = end.or(search.pane);
                        break;
                    }
                    if search.sight != InSight::No {
                        return self.stays_in_sight(search);
                    }
                }
                let time = search.began.elapsed().saturating_sub(search.waited);
                if time >= MOST {
                    let (time, is) = (time.as_secs(), if search.pane.is_some() { "is" } else { "may be" });
                    return Ok(Err(said!(
                        "Scrolled for {time} s, but “{shown}” hasn’t come up yet. There {is} more further {english}",
                        "Bläddrade i {time} s, men ”{shown}” kom inte fram"
                    )));
                }
                let turn = self.turn_and_look(search, way * notches * NOTCH)?;
                turned += notches;
                if search.sight != InSight::No {
                    return self.stays_in_sight(search);
                }
                if !turn.moved {
                    tries += 1;
                    // When nobody can tell whether there is more, it may still be late, or get more
                    // rows now that its end has come up.
                    if tries < if turn.more { TRIES } else if gone > 0 { 2 } else { 1 } {
                        if !turn.more {
                            self.rest(ms(400))?;
                        }
                        // When it comes after all, nothing is to be passed over.
                        notches = 1;
                        continue;
                    }
                    stuck |= turn.more;
                    break;
                }
                if search.stands_still.is_some_and(|since| since.elapsed() >= FOR_A_MAP) {
                    return Ok(Err(said!(
                        "“{shown}” hasn’t come up. Something there moves with the wheel, but the page that it’s on stands still. If it’s the right list, ask for the same again. If it’s a map or a film, give x and y beside it",
                        "Hittade inte ”{shown}” där"
                    )));
                }
                // An app that was late may have done several turns at once. That tells nothing about
                // one turn, and neither does the last one, which had less far to go.
                let tells = tries == 0 && (turn.more || search.list.is_none());
                if let Some(by) = turn.by.filter(|by| *by > 0.0 && tells) {
                    search.one = (by / f64::from(notches)).max(0.8 * search.one);
                }
                if let Some(seen) = turn.seen.filter(|_| tells) {
                    search.pixels = search.pixels.max(f64::from(seen.down.abs()) / f64::from(notches));
                }
                // Several turns at once may have taken it so far that nothing of what was there can be seen.
                let by = turn.by.unwrap_or(search.one * f64::from(turned));
                self.look_at_what_went_by(search, way, by, turned, search.one)?;
                if search.sight != InSight::No {
                    return self.stays_in_sight(search);
                }
                (gone, last, has_moved, tries, turned) = (gone + notches * NOTCH, notches * NOTCH, true, 0, 0);
                if search.one > 0.0 {
                    notches = ((STEP / search.one) as i32).clamp(1, 5).min(2 * notches);
                }
                if turn.short || search.restless {
                    notches = 1;
                }
                let is_known = search.pane.is_some() || (search.list.is_none() && search.one > 0.0);
                if !is_known {
                    notches = notches.min(2);
                }
            }
        }
        // A server may need longer than Glide waits.
        let has_more = end.zip(search.pane).is_some_and(|(then, now)| now.height_of_all() > then.height_of_all() + 0.5 * f64::from(now.height));
        let but = match () {
            _ if has_more => ", and it has got more rows since then. Ask for the same again to look at those",
            _ if search.in_a_text => " by itself. It only came up in a longer text",
            _ if search.in_vain > 0 => ", and some of it had nothing to read yet when it went by. It may be there all the same",
            _ if search.missed => ", and some rows may have gone by without a look",
            _ => "",
        };
        Ok(Err(match has_moved {
            _ if stuck => said!(
                "“{shown}” hasn’t come up. The list doesn’t scroll any further, although it says that there is more. Look at the picture",
                "Hittade inte ”{shown}”. Listan gick inte att bläddra längre"
            ),
            true => said!("Scrolled all the way down and up, but “{shown}” never came up{but}", "Bläddrade ända ner och upp, men ”{shown}” kom inte fram"),
            false => said!(
                "“{shown}” can’t be seen, and nothing scrolls there. Give x and y on the list or page that it’s in",
                "Hittade inte ”{shown}”, och inget gick att bläddra där"
            ),
        }))
    }

    /// After some notches, more of the list may have gone by than what shows: an app that was busy did
    /// several turns at once, or a notch did more than before. So back to what nobody has looked at,
    /// unless `one` notch is too much already, as in a small list.
    fn look_at_what_went_by(&mut self, search: &mut Search, way: i32, by: f64, notches: i32, one: f64) -> Result<(), Lost> {
        // A row at the edge may only have shown in part both times.
        if by <= 0.9 || search.sight != InSight::No {
            return Ok(());
        }
        let too_far = ((by - STEP) / one).ceil();
        if too_far < f64::from(notches) {
            self.turn_and_look(search, -way * too_far as i32 * NOTCH)?;
        } else {
            search.missed = true;
        }
        Ok(())
    }

    /// Turn the wheel, and look when all of that shows. A list glides, a busy app is late to scroll,
    /// and a busy browser is late to tell that it has. If the wheel went on meanwhile, rows would go
    /// by without a look.
    fn turn_and_look(&mut self, search: &mut Search, dy: i32) -> Result<Turn, Lost> {
        /// More without a word than there is between two rows, as a part of the list.
        const EMPTY: f64 = 0.25;
        let asked = Instant::now();
        self.have_let_go()?;
        search.waited += asked.elapsed();
        let (began, before) = (Instant::now(), search.pane);
        search.since.get_or_insert(began);
        // When only the screen tells, an app that is late looks like one that has come to its end.
        let most = match search.list {
            Some(_) => Duration::ZERO,
            None if search.shows.is_zero() => LATE,
            None => (3 * search.shows).min(LATE),
        };
        let picture = match search.unseen.take() {
            // What came of that may come with this one.
            Some((picture, turned)) if turned.signum() == dy.signum() => Some((picture, turned + dy)),
            _ if search.list.is_some() || search.restless => None,
            _ => self.desk.pc.strip_at(self.mon, search.at.0).map(|picture| (picture, dy)),
        };
        let shows = self.turn_the_wheel(dy, Some(search.at), most)?;
        if shows == Some(true) {
            search.shows = search.shows.max(began.elapsed());
        }
        self.check()?;
        let (mut seen, mut short) = (None, false);
        match picture {
            Some((picture, turned)) if shows != Some(false) => {
                let expected = search.pixels * f64::from(turned.abs()) / f64::from(NOTCH);
                let (gone, lies_still) = self.has_scrolled(&picture, search.at, expected)?;
                seen = gone.filter(|gone| gone.down.signum() == turned.signum());
                short = seen.is_some_and(|seen| f64::from(seen.down.abs()) < ALL * expected);
                if seen.is_none() && !lies_still {
                    (search.restless, search.one, search.pixels) = (true, 0.0, 0.0);
                }
            }
            picture => search.unseen = picture,
        }
        let by = |search: &Search| before.zip(search.pane).map(|(before, now)| before.has_gone(&now));
        let expected = search.one * f64::from(dy.abs()) / f64::from(NOTCH);
        // The first turn tells how far one goes, so nothing may be left of that.
        let still = if expected > 0.0 { Duration::ZERO } else { ms(400) };
        // After many turns at once, such as on the way back, a browser may leave out a few. And a page
        // doesn't move when a list that it draws by itself does.
        let tells = dy.abs() <= 5 * NOTCH && (search.one > 0.0 || search.stands_still.is_none());
        search.goes = before.filter(|_| tells).map(|before| (before, expected, dy));
        let mut changed = began;
        let (mut moved, more) = loop {
            let last = search.pane;
            self.look(search)?;
            let now = Instant::now();
            if search.pane != last {
                changed = now;
            }
            // A film moves by itself. The list knows better, if it tells.
            let moved = by(search).map_or(shows != Some(false), |by| by >= Pane::NOTHING);
            if let Some(since) = search.since.take_if(|_| moved) {
                search.takes = search.takes.max(now - since);
            }
            // More of it may be on its way.
            let is_all = by(search).is_none_or(|by| expected > 0.0 && by >= 0.8 * expected) || now - changed >= search.takes.max(still);
            let more = search.known.is_some_and(|pane| pane.goes_on(dy));
            let something_else = search.stands_still.is_some() && shows == Some(true);
            if (moved && is_all) || something_else || search.sight != InSight::No || !more || now - began >= LATE {
                break (moved, more);
            }
            self.rest(ms(100))?;
        };
        if moved {
            search.stands_still = None;
        } else if shows == Some(true) {
            // A page may have a list that it draws by itself, and then it only tells about the
            // rest of the page. Or it's a map that takes the wheel.
            search.stands_still.get_or_insert(began);
            moved = true;
        }
        // Many lists on the web show empty rows at first, and what they say comes a moment later.
        let until = Instant::now() + ms(800);
        let mut can_be_read = search.empty < EMPTY || search.in_vain >= 2;
        while moved && search.sight == InSight::No && !can_be_read {
            if Instant::now() >= until {
                search.in_vain += usize::from(search.empty >= EMPTY);
                break;
            }
            let before = search.empty;
            self.rest(ms(100))?;
            self.look(search)?;
            // They may come one by one.
            can_be_read = search.empty < EMPTY && search.empty == before;
        }
        let by = by(search).or(seen.map(|seen| f64::from(seen.down.abs()) / f64::from(seen.height)));
        Ok(Turn { moved, by, seen, short, more })
    }

    /// How far a list has gone since a picture of it, when all of the turn shows, and whether it lies still
    /// then. A program that draws its lists by itself tells nothing about them, but anyone can see that.
    /// It may take one notch at a time, so when it hasn't gone as many pixels as `expected`, the rest may
    /// be on its way.
    fn has_scrolled(&self, before: &Strip, at: (i32, i32), expected: f64) -> Result<(Option<Scrolled>, bool), Ends> {
        let look = || self.desk.pc.strip_at(self.mon, at.0);
        let measure = |now: &Option<Strip>| now.as_ref().and_then(|now| before.scrolled_by(now));
        let began = Instant::now();
        let mut last = look();
        let (mut gone, mut since) = (measure(&last), began);
        loop {
            // A film there never lies still.
            let (still, most) = match gone {
                Some(gone) if expected > 0.0 && f64::from(gone.down.abs()) >= ALL * expected => (ms(60), ms(4000)),
                Some(_) if expected > 0.0 => (LATE, ms(4000)),
                _ => (ms(400), ms(800)),
            };
            let lies_still = since.elapsed() >= still;
            if lies_still || began.elapsed() >= most {
                return Ok((gone, lies_still));
            }
            self.rest(ms(60))?;
            let now = look();
            if now != last {
                let went = measure(&now);
                if went.is_none() || went.map(|went| went.down) != gone.map(|gone| gone.down) {
                    since = Instant::now();
                }
                (last, gone) = (now, went);
            }
        }
    }

    fn look(&self, search: &mut Search) -> Result<(), Lost> {
        let sight = self.can_be_seen(search.words, search.at, true).ok_or(Lost::TooSlow)?;
        // Something else may have come to where the pointer is, such as a sign that says “Läser in…”.
        // Then the words may be in another list, and they only count where this one is.
        search.pane = sight.pane.filter(|now| search.list.is_some_and(|list| list.is_the_same(now)));
        search.known = search.pane.or(search.known);
        let covered = search.known.filter(|_| search.pane.is_none());
        search.empty = sight.empty;
        search.sight = match sight.words {
            InSight::There(place) if covered.is_some_and(|list| !list.holds(place)) => InSight::No,
            InSight::InAText if covered.is_some() => InSight::No,
            InSight::InAText if search.only_whole => {
                search.in_a_text = true;
                InSight::No
            }
            words => words,
        };
        Ok(())
    }

    /// Look until the list lies still. It glides on for a while, and a busy app tells where its rows
    /// were a moment ago. So what can be seen only counts when it's told twice, and when the list
    /// has gone as far as the last turn should take it.
    fn comes_to_rest(&self, search: &mut Search) -> Result<(), Lost> {
        // Before it has moved for the first time, nobody can tell a busy page from one that has a list
        // that it draws by itself.
        let has_moved = search.one > 0.0;
        let until = Instant::now() + ms(if has_moved { 3000 } else { 2000 });
        // When the list doesn't tell, it lies still when nothing there moves.
        let (only_shows, x) = (search.list.is_none() && !search.restless, search.at.0);
        let picture = || self.desk.pc.strip_at(self.mon, x).filter(|_| only_shows);
        loop {
            let before = (search.sight, search.pane, picture());
            self.rest(search.takes.clamp(ms(150), ms(1200)))?;
            self.look(search)?;
            let left = search.goes.zip(search.pane).filter(|((_, _, way), now)| now.goes_on(*way));
            let gone = left.map(|((from, far, _), now)| (from.has_gone(&now), far));
            let is_there = gone.is_none_or(|(gone, far)| gone >= (ALL * far).max(Pane::NOTHING));
            if is_there && (search.sight, search.pane, picture()) == before {
                return Ok(());
            }
            if Instant::now() >= until {
                // Another list may have taken some of the turn. But when it hasn't moved at all, the
                // app is too busy to tell where anything is.
                let is_busy = has_moved && search.sight != InSight::No && gone.is_some_and(|(gone, _)| gone < Pane::NOTHING);
                return if is_busy { Err(Lost::TooSlow) } else { Ok(()) };
            }
        }
    }

    /// Many lists get their next rows from a server when their end comes up. Returns whether this one
    /// has more by now, or the words.
    fn gets_more(&self, search: &mut Search, way: i32) -> Result<bool, Lost> {
        let until = Instant::now() + ms(900);
        // The last turn was a short one.
        search.goes = None;
        while Instant::now() < until {
            self.rest(ms(150))?;
            self.look(search)?;
            if search.sight != InSight::No || search.pane.is_some_and(|pane| pane.goes_on(way)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The words have come up. Returns where they are when the list lies still.
    fn stays_in_sight(&self, search: &mut Search) -> Result<Came, Lost> {
        self.comes_to_rest(search)?;
        let shown = visible(search.words);
        Ok(match search.sight {
            InSight::There(place) => Ok(Some(place)),
            InSight::InAText => Ok(None),
            // An app that was busy for long did several turns at once.
            InSight::No => Err(said!(
                "“{shown}” came up, but the list went on past it. Look at the picture, and scroll back a little",
                "”{shown}” kom fram, men listan gick förbi"
            )),
        })
    }

    /// A click may bring up a new window, but only of the program that was clicked. The
    /// taskbar can bring up any.
    fn keys_after_a_click_in(&self, window: u64) -> Keys {
        let program = self.desk.pc.program_of(window);
        if program.is_empty() || self.desk.pc.is_taskbar_window(window) { Keys::Anywhere } else { Keys::Of(program, window) }
    }

    /// Whether keys still go to this window. Windows' own search takes over from the Start
    /// menu when someone begins to write in it.
    ///
    /// A dialog of the same app is another window. Enter there may answer a question that
    /// nobody has seen.
    fn is_in(&self, window: u64) -> bool {
        let pc = &self.desk.pc;
        let is_windows = |window: u64| pc.program_of(window) == "windows";
        pc.active_window() == window
            || (is_windows(window) && is_windows(pc.active_window()))
    }

    /// Make sure that keys go to the right window. Returns why they can't.
    fn keys_go_right(&mut self) -> Result<Option<Said>, Ends> {
        self.leave_glide();
        let pc = &self.desk.pc;
        if pc.active_window_pid() == std::process::id() {
            return Ok(Some(said!("No other window than Glide’s own is in front. Open an app first", "Inget annat fönster är framme. Öppna ett program först.")));
        }
        let right = match &self.keys {
            Keys::Anywhere => true,
            // Something else may have come up since, such as a message.
            Keys::Opened(window) => pc.in_front(*window) || pc.bring_forward(*window, &|| self.check().is_err()),
            Keys::In(window) => self.is_in(*window),
            // Windows shows some dialogs for a program from one of its own.
            Keys::Of(program, window) => pc.program_of(pc.active_window()) == *program || pc.in_front(*window),
        };
        if !right {
            self.they_went_elsewhere()?;
            return Ok(Some(another_window()));
        }
        Ok(pc.out_of_reach(pc.active_window()).then(out_of_reach))
    }

    /// Another window is in front, and maybe because the person clicked there.
    fn they_went_elsewhere(&mut self) -> Result<(), Ends> {
        if self.waits() && self.hands.used() == Used::Pressed { Err(Ends::TookOver) } else { Ok(()) }
    }

    fn press(&mut self, step: &Step) -> Result<Next, Ends> {
        let keys = step.text.clone().unwrap_or_default();
        if plain(&keys) == plain(&self.cfg.hotkey) {
            let shown = key_names(&keys).english;
            return self.fail(said!(
                "{shown} belongs to Glide itself, so no app gets it. Do it another way",
                "{shown} är Glides egen genväg, så inget program får den"
            ));
        }
        // Windows takes these itself, and the keyboard stays where it is.
        if sounds(step) {
            self.after_you(true, false)?;
            self.desk.pc.wait_for_free_keys(ms(2000), &|| self.check().is_err());
            self.check()?;
            // What runs as administrator keeps them away from Windows, too.
            if self.desk.pc.out_of_reach(self.desk.pc.active_window()) {
                return self.fail(out_of_reach());
            }
            self.before = self.glance();
            return match self.send_keys(&keys) {
                Some(why) => self.fail(why),
                None => self.did(pressed(&keys), step),
            };
        }
        let for_windows = for_windows(&keys);
        if let Some(why) = self.keys_are_elsewhere(step) {
            return self.fail(why);
        }
        // Enter after Ctrl+P is for the dialog, which has to be there. A letter may be the second
        // half of a shortcut, such as Ctrl+K and S.
        let answers = keys == "enter" || (!opens_something(step) && keys.chars().count() > 1);
        // What is pasted is text, too, and has to end up in the right place just as much. So
        // does Ctrl+A before some text: it marks everything that is then written over.
        let front = || self.desk.pc.front_app().map(|app| app.id).unwrap_or_default();
        // In an editor for code, Ctrl+Shift+V shows what a text will look like.
        let pastes = pastes(step) && !(plain(&keys) == "ctrl+shift+v" && glide_core::controls::is_an_editor(&front()));
        let is_about_text = pastes || (self.text_comes && moves_in_text(step));
        if is_about_text || (answers && matches!(self.led, Some(Led::To { what: Brings::ADialog, .. }))) {
            if let Some(why) = self.wait_for_a_field(pastes)? {
                return self.fail(why);
            }
        }
        let mut window = 0;
        let mut settled = false;
        for _ in 0..3 {
            if !for_windows {
                if let Some(why) = self.keys_go_right()? {
                    return self.fail(why);
                }
            }
            self.desk.pc.wait_for_free_keys(ms(2000), &|| self.check().is_err());
            self.before = self.glance();
            window = self.desk.pc.active_window();
            self.led = brings_up(&keys).filter(|_| self.waits()).map(|what| {
                let field = self.field();
                Led::To { what, window, field, looks: self.before.clone().zip(self.glance()), keys: keys.clone() }
            });
            // The person may have done something while the screen came to rest.
            if !self.after_you(true, false)? {
                settled = true;
                break;
            }
            self.go_back();
        }
        if !settled {
            return self.fail(said!(
                "Stopped before pressing the keys: the window kept changing",
                "Stoppat. Fönstret ändrades hela tiden innan tangenterna trycktes."
            ));
        }
        self.check()?;
        self.clicked_at = None;
        let app = self.desk.pc.front_app().map(|app| app.id).unwrap_or_default();
        let copying = copies(step, &app).then(|| self.desk.pc.times_copied());
        // Glide's own window is among those that Windows would go to. A dialog and the window it
        // belongs to are left together.
        let left = |w: &WindowInfo| self.desk.pc.root_owner(w.hwnd) == self.desk.pc.root_owner(window);
        let keys_plain = plain(&keys);
        let one_before = if has_mod(&keys_plain, "alt") && main_key(&keys_plain) == "tab" { last_used(&self.desk.pc, |w| !left(w)) } else { 0 };
        if one_before != 0 {
            self.desk.pc.bring_forward(one_before, &|| self.check().is_err());
            self.hands.forget();
        } else if let Some(why) = self.send_keys(&keys) {
            return self.fail(why);
        }
        // The next window may be somewhere else on purpose.
        self.keys = if may_go_anywhere(&keys) { Keys::Anywhere } else { self.keys_after_a_click_in(window) };
        self.did(pressed(&keys), step)?;
        let Some(mut before) = copying else { return Ok(Next::Go) };
        // In a terminal they end what is running, and in some of them a thing is copied as soon as it's marked.
        // And what is copied on another PC may stay there.
        let (in_a_terminal, far_away) = (glide_core::controls::is_a_terminal(&app), glide_core::controls::is_another_pc(&app));
        if in_a_terminal {
            before = self.marked.unwrap_or(before);
        }
        let only_copies = plain(&keys) == "ctrl+shift+c" && !glide_core::controls::is_an_editor(&app);
        let surely = (!in_a_terminal || only_copies) && !far_away;
        // Someone who has saved these steps knows what they do in that window.
        let ends = self.pasted == Pasted::Elsewhere || (self.pasted == Pasted::Here && surely && self.for_the_ai());
        let most = ms(if far_away { 2000 } else { 1000 });
        self.tell_if_copied(before, (surely || ends).then_some(most), ends)
    }

    /// Whether the last step has copied anything, which nobody can see on the screen. When it's to be pasted
    /// and hasn't been copied in so long (`most`), the group ends: what is in the clipboard is something
    /// older, and may be a password. Without `most`, nobody can be sure that it was to copy something.
    fn tell_if_copied(&mut self, before: u32, most: Option<Duration>, ends: bool) -> Result<Next, Ends> {
        // Windows doesn't always tell.
        if before == 0 {
            return Ok(Next::Go);
        }
        let (began, done) = (Instant::now(), self.out.done.len());
        let Some(most) = most else {
            self.copying = Some((before, done));
            return Ok(Next::Go);
        };
        while self.desk.pc.times_copied() == before {
            if began.elapsed() < most {
                self.rest(ms(20))?;
                continue;
            }
            // The link that was copied just before is still there.
            if self.out.copied.is_some_and(|(worked, _)| worked) || self.copying.is_some_and(|(first, _)| first != before) {
                return Ok(Next::Go);
            }
            self.out.copied = Some((false, done));
            self.out.said.push(match ends {
                true => said!(
                    "Nothing has been copied, so what is in the clipboard is something older, and it wasn’t pasted. Select what to copy and copy it again. Only if you see that it was copied all the same, send the paste by itself",
                    "Inget kopierades, så inget klistrades in"
                ),
                false => said!(
                    "Nothing has been copied, so don’t paste: what is in the clipboard is something older. Select what to copy first",
                    "Inget kopierades. Markera det först"
                ),
            });
            return Ok(if ends { Next::LookFirst } else { Next::Go });
        }
        self.it_was_copied(done);
        Ok(Next::Go)
    }

    /// The same in the end, for what nobody could be sure of before.
    fn tell_what_was_copied(&mut self) {
        let now = self.desk.pc.times_copied();
        let copying = self.copying.take();
        if self.out.copied.is_some() {
            return;
        }
        // Some terminals copy a thing as soon as it's marked.
        let in_a_terminal = || self.desk.pc.front_app().is_some_and(|app| glide_core::controls::is_a_terminal(&app.id));
        let marked = self.marked.filter(|before| *before != 0 && *before != now && in_a_terminal());
        match copying {
            Some((before, done)) if before != now => self.it_was_copied(done),
            _ if marked.is_some() => self.it_was_copied(self.out.done.len()),
            Some((_, done)) if self.out.done.get(done - 1).is_some_and(|s| clicks(&s.action)) => {
                self.out.copied = Some((false, done));
                self.out.said.push(said!(
                    "Nothing has come into the clipboard so far, so if that was to copy something, don’t paste yet",
                    "Inget har kopierats än"
                ));
            }
            _ => {}
        }
    }

    /// `done` is how many steps were done by then.
    fn it_was_copied(&mut self, done: usize) {
        self.out.copied = Some((true, done));
        self.out.said.push(said!("It was copied", "Det kopierades"));
    }

    /// Press them now. Returns why that didn't work.
    fn send_keys(&mut self, keys: &str) -> Option<Said> {
        let kept = self.desk.pc.send_chord(keys).err();
        self.hands.forget();
        kept.map(|why| said!("Windows kept the keys from getting there", "{why}"))
    }

    /// What has the keyboard, if the app tells.
    fn focus(&self) -> Option<FocusSnapshot> {
        let mon = self.mon;
        self.desk.ask_uia(async |uia| uia.focus_snapshot(mon).await).ok().flatten()
    }

    /// Which text box or the like that is.
    fn field(&self) -> Option<String> {
        self.focus()?.field?.id
    }

    /// Whether the last click was somewhere else than in what has the keyboard.
    fn clicked_outside(&self, focus: &FocusSnapshot) -> bool {
        let Some((field, (x, y))) = focus.field.as_ref().zip(self.clicked_at) else { return false };
        let (x, y) = (x as f64 * 1000.0 / self.mon.width as f64, y as f64 * 1000.0 / self.mon.height as f64);
        let r = &field.rect;
        !((r.x..r.x + r.w).contains(&x) && (r.y..r.y + r.h).contains(&y))
    }

    /// Wait for what the last step should have brought up, before anything is written.
    /// Otherwise the name of a file ends up in the file itself. Returns why nothing
    /// can be written. Files can be pasted (`any_place`) where nothing can be written.
    fn wait_for_a_field(&mut self, any_place: bool) -> Result<Option<Said>, Ends> {
        let Some(led) = self.led.take().filter(|_| self.waits()) else { return Ok(None) };
        let text = self.text.clone();
        let began = Instant::now();
        let mut waited = false;
        // The click was in a menu or the like, and the old text still has the keyboard.
        let mut left_alone = false;
        loop {
            let there = match &led {
                Led::ToAField(before) => {
                    let now = self.focus();
                    let id = |focus: &FocusSnapshot| (focus.window.clone(), focus.field.as_ref().and_then(|f| f.id.clone()));
                    // A button on a tool bar leaves the keyboard in the old text until what it
                    // brings up is there. It may bring up nothing, such as the one for bold. In
                    // a window that wasn't in front, nobody knows what had the keyboard.
                    let front = self.desk.pc.active_window();
                    // Most menus are windows of their own, and gone after a click.
                    let menu = before.in_a_menu || !self.desk.pc.is_shown(before.clicked_in);
                    let untouched = match menu || before.clicked_in != before.front {
                        true => front == before.front || front == before.clicked_in,
                        false => before.focus.as_ref().zip(now.as_ref()).is_some_and(|(before, now)| id(before) == id(now)),
                    };
                    left_alone = untouched && (menu || now.as_ref().is_some_and(|now| self.clicked_outside(now)));
                    let enough = !before.dots && began.elapsed() >= FOR_A_FIELD / 2;
                    // Not every app tells, and then it's taken for granted.
                    (any_place || now.is_none_or(|focus| focus.writes != Some(false))) && (!left_alone || enough)
                }
                Led::To { what, window, field, looks, keys } => {
                    // A tip, a sign-in or a question from the app itself is no new document.
                    let front = self.desk.pc.active_window();
                    if *what == Brings::SomethingNew && front != *window && self.desk.pc.in_front(*window) {
                        return Ok(Some(said!(
                            "Nothing was typed, because a dialog of the app has come up. Look at the picture first",
                            "Skrev inget, för en ruta har kommit fram"
                        )));
                    }
                    let now = self.focus();
                    // The box to search in may have been open already. In a chat it may also be the
                    // one for messages, so there, what is slow to come up gets its time first.
                    let searches = matches!(plain(keys).as_str(), "ctrl+f" | "ctrl+h" | "ctrl+g" | "ctrl+k");
                    let in_a_chat = || self.desk.pc.front_app().is_some_and(|app| glide_core::controls::is_a_chat(&app.id));
                    let has_one = searches
                        && now.as_ref().is_some_and(|focus| focus.one_line)
                        && began.elapsed() >= if in_a_chat() { FOR_A_FIELD * 9 / 10 } else { FOR_A_FIELD / 3 };
                    // Some apps draw everything themselves and tell nothing. Then what shows has to
                    // do for a box to search in. After Ctrl+S it may only be “Saved” somewhere.
                    let draws_it_itself = searches || plain(keys) == "ctrl+p";
                    let tells_nothing = draws_it_itself && now.as_ref().is_none_or(|focus| focus.field.is_none() && focus.writes.is_none());
                    self.desk.pc.active_window() != *window
                        || now.and_then(|focus| focus.field?.id).is_some_and(|now| field.as_ref() != Some(&now))
                        || has_one
                        || ((*what == Brings::SomethingNew || tells_nothing)
                            && looks.as_ref().zip(self.glance()).is_some_and(|((earlier, before), now)| before.came_up(earlier, &now)))
                }
            };
            if there {
                if waited {
                    self.settle(SHORTLY, false)?;
                }
                self.desk.pc.wait_for_keys(ms(1000), &|| self.check().is_err());
                return Ok(None);
            }
            if began.elapsed() >= FOR_A_FIELD {
                return Ok(Some(match led {
                    Led::ToAField(before) if left_alone && before.dots => said!(
                        "Nothing was typed, because no dialog has come up after that click. Look at the picture first",
                        "Skrev inget, för ingen ruta kom fram"
                    ),
                    Led::ToAField(_) => {
                        let mut why = said!(
                            "Nothing was typed, because nothing that can be written in has the keyboard. Look at the picture and click in the right box first",
                            "Skrev inget, för det finns inget att skriva i"
                        );
                        // Some pages draw their boxes themselves, and tell nobody. An AI that has
                        // clicked in the same one twice is most likely right.
                        let now = Instant::now();
                        let last = self.desk.unwritten.lock().unwrap().replace((text.clone(), now));
                        if last.is_some_and(|(last, at)| last == text && now - at < Duration::from_secs(60)) {
                            why.english.push_str(". If you are sure that you did, send what comes after the click by itself");
                        }
                        why
                    }
                    Led::To { keys, .. } => {
                        let keys = key_names(&keys).english;
                        said!(
                            "Stopped there, because nothing has come up after {keys}. Look at the picture first",
                            "Stoppade där, för inget kom fram efter {keys}"
                        )
                    }
                }));
            }
            waited = true;
            self.rest(ms(80))?;
        }
    }

    fn write(&mut self, step: &Step) -> Result<Next, Ends> {
        let text = step.text.clone().unwrap_or_default();
        if let Some(why) = self.keys_are_elsewhere(step) {
            return self.fail(why);
        }
        if let Some(why) = self.wait_for_a_field(false)? {
            return self.fail(why);
        }
        if let Some(why) = self.keys_go_right()? {
            return self.fail(why);
        }
        self.desk.pc.wait_for_free_keys(ms(2000), &|| self.check().is_err());
        // On a web page, a new line in a box with one line may send the form that it's in.
        // Elsewhere it makes room for what comes next.
        let whole = text.trim_end_matches(['\n', '\r']);
        let may_send = whole.len() < text.len() && self.desk.pc.is_a_page();
        let left_out = may_send && self.focus().is_none_or(|focus| focus.one_line || focus.writes.is_none());
        let text = if left_out { whole.to_string() } else { text };
        self.before = self.glance();
        self.clicked_at = None;
        // All of it goes here, and nowhere else.
        let window = self.desk.pc.active_window();
        self.keys = Keys::In(window);
        let mut done = 0;
        let mut stuck: Option<Instant> = None;
        let ended = loop {
            if !self.is_in(window) {
                // While one window takes over from another, Windows has none in front.
                if let Err(ends) = self.rest(ms(80)) {
                    break Err(ends);
                }
                if !self.is_in(window) {
                    break self.they_went_elsewhere().map(|()| false);
                }
            }
            let (person, heard, waits) = (self.desk.person.clone(), self.heard(), self.waits());
            let pause = self.cfg.cursor_speed.between_keys();
            let mut hands = std::mem::replace(&mut self.hands, self.desk.pc.hands());
            let mut they_want_something = || {
                person.busy() || person.voice.holds(heard, Instant::now()) || hands.used() == Used::Pressed || self.desk.pc.holds_something()
            };
            let (count, result) = self.desk.pc.type_text(&text[done..], pause, &mut || {
                self.check().is_err() || !self.is_in(window) || (waits && they_want_something())
            });
            self.hands = hands;
            done += count;
            if result.is_err() {
                return self.fail(typed(&text, done).and(said!(
                    "The app didn’t take more. Look at what is there before you go on",
                    "Programmet tog inte emot mer. Titta på vad som finns där."
                )));
            }
            if done >= text.len() {
                break Ok(true);
            }
            // Someone wants something. Go on afterwards, if it's still the same task.
            match self.after_you(true, false) {
                Ok(true) => self.go_back(),
                Ok(false) => {}
                Err(ends) => break Err(ends),
            }
            self.desk.pc.wait_for_free_keys(ms(2000), &|| self.check().is_err());
            // Nobody holds a key for this long. Windows may believe it, as after a remote desktop.
            if count > 0 || !self.desk.pc.holds_something() {
                stuck = None;
            } else if stuck.get_or_insert_with(Instant::now).elapsed() > ms(8000) {
                return self.fail(typed(&text, done).and(said!(
                    "Windows says that Ctrl, Shift, Alt or the like is held down. Ask the person to press it and let it go",
                    "Windows tror att en tangent hålls nere. Tryck på Ctrl, Skift och Alt och släpp dem."
                )));
            }
        };
        self.hands.forget();
        if done > 0 || matches!(ended, Ok(true)) {
            let mut what = typed(&text, done);
            if left_out && done >= text.len() {
                what.english.push_str(", but not the new line at the end, since it may send what is there. If it should be there, press Enter");
            }
            self.did(what, step)?;
        }
        if ended? { Ok(Next::Go) } else { self.fail(another_window()) }
    }

    /// Wait for something with the words the AI gave, or else until something on the
    /// screen has changed and come to rest. All of it stays on the PC.
    fn wait(&mut self, step: &Step) -> Result<Next, Ends> {
        if self.group.origin == Origin::Workflow {
            self.rest(ms(500))?;
            return self.did(said!("Waited 0.5 s", "Väntade en halv sekund"), step);
        }
        let most = Duration::from_secs(step.seconds.unwrap_or(3).max(1) as u64);
        let mut began = Instant::now();
        let words = words_of(step).map(str::to_string);
        // The AI may look at another screen than the one with the window in use.
        let there = windows_on(&self.desk.pc, self.mon.index, self.desk.window_in_use());
        let elsewhere = (there.on != Some(self.mon.index)).then(|| self.desk.pc.middle_of(there.in_front)).flatten();
        let scale = self.desk.pc.monitor_scale(self.mon) as f64;
        let mut before_a_step = self.before.take();
        // The menu that something was chosen in goes away at once.
        if before_a_step.is_some() && self.clicked_at.is_some() && self.in_a_menu && words.is_none() {
            self.rest(ms(250))?;
            before_a_step = self.glance();
        }
        // The page may have got ready while the AI was thinking. Then nobody has to wait for it. And something done
        // on another screen may have changed this one, such as “Next” in the notes for some pictures.
        let nothing_here = self.out.done.is_empty() || (self.out.sees_all && !self.out.used.contains(&self.mon.index));
        let as_it_was = || if nothing_here && !self.group.too_soon { self.as_the_ai_saw_it() } else { None };
        let before = before_a_step.or_else(as_it_was).or_else(|| self.glance());
        let mut arrival = before.map(Arrival::new);
        // What was clicked or written shows at once, and what that leads to comes later.
        let is_here = self.out.used.last() == Some(&self.mon.index);
        if let Some(last) = self.out.done.last().filter(|s| words.is_none() && is_here && s.action != "wait") {
            let written = || {
                let field = self.field_with_the_keyboard(&self.focus()?).filter(|[.., height]| *height <= self.a_row())?;
                Some(Spot { at: (field[0], field[1]), thing: Some(field) })
            };
            let spot = if last.action == "type" { written() } else { self.spot() };
            arrival = arrival.map(|arrival| arrival.after(spot, began));
        }
        self.unsettled = false;
        self.out.still_moves = false;
        // The app in front may have the same words, on another screen than the one that this is about.
        let (mon, anywhere) = (self.mon, !self.out.sees_all || elsewhere.is_none());
        let is_here = |(x, y): (i32, i32)| anywhere || screen_px_to_norm(mon, x, y).is_some();
        // What was there from the start, if it looks as it did when the AI saw it. “Klar om 3 minuter” isn't “Klar”.
        let mut first = None;
        // The AI hasn't seen the screen that it has just gone to, or where a window comes up now, so all of it is new.
        let mut unseen = self.out.done.last().filter(|s| s.action == "switch_screen").map(|_| began);
        let mut came_up = false;
        // The AI has heard that this is grey, so that is nothing new.
        let is_it = |held: &&HeldBack| held.grey && words_of(&held.step).map(str::to_lowercase) == words.as_deref().map(str::to_lowercase);
        let was_grey = self.group.held_back.iter().rev().find(is_it).cloned();
        let is_known_as_grey = was_grey.is_some();
        loop {
            if let Some((arrival, now)) = arrival.as_mut().filter(|_| words.is_none()).zip(self.glance()) {
                arrival.look(now, Instant::now());
            }
            // Looking takes a while in itself, so the time is read after it.
            let anywhere = |words: &str| self.desk.ask_uia(async |uia| uia.is_there(words, elsewhere, scale).await);
            let told = words.as_deref().and_then(|words| was_grey.as_ref().and_then(|held| self.is_awake(held)).or_else(|| anywhere(words)));
            let told = told.map(|(there, mut places)| {
                let knows = !places.is_empty();
                places.retain(|at| is_here(*at));
                (if knows && places.is_empty() { Awaited::No } else { there }, places)
            });
            let is_new = told.as_ref().is_some_and(|(there, places)| {
                // On a screen that the AI hasn't seen, all of it is new.
                let is_known = |at: &(i32, i32)| screen_px_to_norm(self.mon, at.0, at.1).is_none_or(|place| self.is_as_seen(place, Seen::same_line_at));
                let was_seen = |at: &(i32, i32)| self.group.seen.is_none() || is_known(at);
                let (was, old) = first.get_or_insert_with(|| (*there, places.iter().copied().filter(was_seen).collect::<Vec<_>>()));
                let is_old = |at: &(i32, i32)| old.iter().any(|old| (old.0 - at.0).abs().max((old.1 - at.1).abs()) <= 12);
                was != there || !places.iter().all(is_old)
            });
            let knows_where = told.as_ref().is_some_and(|(_, places)| !places.is_empty());
            let there = told.map(|(there, _)| there);
            let is_new = is_new || (is_known_as_grey && there == Some(Awaited::There));
            // The time that they need doesn't count.
            let asked = Instant::now();
            if self.let_them_answer()? {
                began += asked.elapsed();
                // What they said yes to comes up after that.
                arrival = self.glance().map(Arrival::new);
            }
            // Not one that the person goes to themselves.
            if words.is_none() && self.hands.used() != Used::Pressed && self.follow() {
                (unseen, came_up) = (Some(Instant::now()), true);
                arrival = self.glance().map(Arrival::new);
            }
            let waited = began.elapsed().as_secs_f32();
            let shown = words.as_deref().map(visible);
            let has_come = shown.as_ref().zip(there).and_then(|(shown, there)| match there {
                Awaited::There if is_new => Some(said!("Waited {waited:.0} s, and “{shown}” is there now", "Väntade tills ”{shown}” kom fram")),
                Awaited::There => Some(said!(
                    "“{shown}” was there at once. If that is an older one, look at the picture and wait for something else",
                    "”{shown}” fanns där direkt"
                )),
                Awaited::InGrey if is_new && !is_known_as_grey => Some(said!("Waited {waited:.0} s. “{shown}” is there now, but it’s greyed out", "Väntade tills ”{shown}” kom fram")),
                Awaited::InAText if is_new => Some(said!(
                    "Waited {waited:.0} s. “{shown}” is in a longer text now, so read it before you go on",
                    "Väntade tills ”{shown}” kom fram"
                )),
                _ => None,
            });
            if let Some(has_come) = has_come {
                // The AI has to read a longer text first. And when it had seen the words before it clicked, they are older.
                let is_older = !is_new && knows_where && self.group.seen.is_some() && self.out.done.iter().any(|s| s.action != "wait");
                self.did(has_come, step)?;
                self.out.in_vain = there == Some(Awaited::InAText) || is_older;
                return Ok(if self.out.in_vain { Next::LookFirst } else { Next::Go });
            }
            // Something may go on moving there for ever.
            let is_shown = |since: Instant| since.elapsed() >= ms(500) && (since.elapsed() >= ms(3000) || !arrival.as_ref().is_some_and(|a| a.still_moves(Instant::now())));
            if words.is_none() && (arrival.as_ref().is_some_and(|a| a.is_here(Instant::now())) || unseen.is_some_and(is_shown)) {
                self.did(said!("Waited {waited:.0} s, until something changed on the screen", "Väntade {waited:.0} s"), step)?;
                return Ok(if came_up { Next::LookFirst } else { Next::Go });
            }
            if waited >= most.as_secs_f32() {
                let Some(shown) = shown else {
                    let moves = arrival.as_ref().is_some_and(|a| a.still_moves(Instant::now()));
                    let what = match moves {
                        true => said!(
                            "Waited {waited:.0} s. Nothing has come up but what is moving now: something that loads, or a film that has begun",
                            "Väntade {waited:.0} s"
                        ),
                        false if came_up || arrival.as_ref().is_some_and(Arrival::has_news) => {
                            said!("Waited {waited:.0} s. Something small has changed by now, so look at the picture", "Väntade {waited:.0} s")
                        }
                        false if arrival.as_ref().is_some_and(Arrival::looks_clicked) => {
                            said!("Waited {waited:.0} s. Only what was clicked looks different now, so look at the picture", "Väntade {waited:.0} s")
                        }
                        false => said!("Waited {waited:.0} s, and nothing new came up", "Väntade {waited:.0} s"),
                    };
                    self.did(what, step)?;
                    return Ok(if came_up { Next::LookFirst } else { Next::Go });
                };
                self.did(
                    match there {
                        None => said!("Waited {waited:.0} s, but the app is too busy to tell whether “{shown}” is there", "Väntade {waited:.0} s, men programmet svarar inte"),
                        Some(Awaited::InGrey) => said!("Waited {waited:.0} s. “{shown}” is there, but it’s greyed out", "Väntade {waited:.0} s, men ”{shown}” är grått"),
                        Some(Awaited::InAText) => said!(
                            "Waited {waited:.0} s. “{shown}” is only in a longer text, and it was there from the start",
                            "Väntade {waited:.0} s, men ”{shown}” kom inte fram"
                        ),
                        _ => said!("Waited {waited:.0} s, but “{shown}” hasn’t come up", "Väntade {waited:.0} s, men ”{shown}” kom inte fram"),
                    },
                    step,
                )?;
                // The rest was planned for when it's there. But an AI that has heard that it's grey may want it clicked
                // all the same.
                let knows = there == Some(Awaited::InGrey) && is_known_as_grey;
                self.out.in_vain = !knows;
                return Ok(if knows { Next::Go } else { Next::LookFirst });
            }
            self.rest(ms(if words.is_some() { 400 } else { 100 }).min(most.saturating_sub(began.elapsed())))?;
        }
    }

    /// What has been drawn, when that is on the screen where Glide is.
    fn drawings_here(&self) -> Vec<OverlayAnnotation> {
        if self.drawn_on.index == self.mon.index { self.drawn.clone() } else { Vec::new() }
    }

    /// Draw on top of the screen. Touches no app.
    fn draw(&mut self, step: &Step) -> Result<Next, Ends> {
        if !self.drawn.is_empty() && self.drawn_on.index != self.mon.index {
            return self.fail(said!(
                "Drawings only show on one screen at a time, so the rest wasn’t drawn. The next call takes the place of these",
                "Det går bara att rita på en skärm i taget"
            ));
        }
        self.drawn_on = self.mon;
        let mut step = step.clone();
        let found = self.put_on_words(&mut step);
        self.drawn.extend(annotation(&step));
        self.desk.overlay.show(self.mon, Vec::new(), self.drawn.clone(), self.for_the_ai());
        let what = match step.action.as_str() {
            "label" => said!("Placed a label", "Satte en etikett"),
            "arrow" => said!("Drew an arrow", "Ritade en pil"),
            "circle" => said!("Drew a circle", "Ritade en ring"),
            _ => said!("Drew a box", "Ritade en ruta"),
        };
        self.did(if found { what } else { what.and(maybe_beside()) }, &step)
    }

    /// Put a drawing or the pointer on the thing with the words the AI gave. Returns
    /// false when there are words but nobody can tell that they are there.
    fn put_on_words(&self, step: &mut Step) -> bool {
        let Some(words) = words_of(step).map(str::to_string) else { return true };
        let at = place_of(step).map(|(x, y)| norm_to_screen_px(self.mon, x, y));
        let Some(thing) = self.find((&words, beside_of(step)), at, Pointed::Roughly).found.filter(|f| f.how != How::Other) else { return false };
        put_on(step, &thing, self.mon);
        thing.how != How::Here
    }
}

/// The app that a question is about. When the steps go to several, each line says which one.
fn which_app(goes_to: &[Option<String>], items: &mut [ApprovalItem]) -> Option<String> {
    let mut known = goes_to.iter().flatten();
    let first = known.next()?;
    if known.all(|app| app == first) {
        return Some(first.clone());
    }
    for (item, app) in items.iter_mut().zip(goes_to) {
        if let Some(app) = app.as_deref().map(visible) {
            item.summary.push_str(&tf!(" (in {app})", " (i {app})"));
        }
    }
    None
}

fn sure(answer: &Answer) -> bool {
    answer.near.is_none() && answer.found.as_ref().is_some_and(|f| f.how.is_sure())
}

fn clean(thing: &FoundControl) -> String {
    glide_core::controls::clean_name(&thing.name)
}

/// Why a click without a place can't be done. It must never land wherever the
/// pointer happens to be.
fn nowhere(words: &str, several: usize) -> Said {
    match (words.is_empty(), several) {
        (true, _) => said!("Didn’t click: x and y are missing", "Klickade inte: platsen saknas"),
        (_, n) if n > 1 => said!(
            "Didn’t click “{words}”: there are {n} of them. Give x and y too",
            "Klickade inte på ”{words}”: det finns {n} stycken"
        ),
        _ => said!(
            "Didn’t click “{words}”: there is none by that name. Look at the picture and give x and y too",
            "Klickade inte på ”{words}”: det finns inget med det namnet"
        ),
    }
}

/// Keys have been kept from a window that they weren't meant for.
fn another_window() -> Said {
    said!(
        "Another window is in front now than the one the keys were for, so the rest wasn’t done. Look at the picture first",
        "Ett annat fönster kom fram, så Glide slutade där"
    )
}

fn other_than_asked() -> Said {
    said!(
        "Stopped: what would be clicked has changed since the person was asked",
        "Stoppat. Det som skulle klickas på ändrades medan Glide väntade på svar."
    )
}

/// For a drawing or the pointer, when the words weren't found.
fn maybe_beside() -> Said {
    said!("Nothing there surely has those words, so it may be beside the thing", "Kanske inte helt rätt")
}

fn out_of_reach() -> Said {
    said!(
        "It runs as administrator, so Windows keeps Glide’s clicks and keys away from it. Tell the person to do that part themselves",
        "Det körs som administratör, så Windows släpper inte in Glides klick och tangenter. Den delen får du göra själv."
    )
}

/// The windows that matter for a picture of a screen, when `window` is the one in use.
pub fn windows_on(pc: &Desktop, screen: usize, window: u64) -> Windows {
    let on = screen_of(pc, window);
    let is_there = match pc.is_desktop(window) {
        // Behind a window that fills the screen, nobody uses it.
        true => on == Some(screen) && pc.shows_desktop(screen),
        // Others may lie on two.
        false => on == Some(screen) || pc.lies_on(window, screen),
    };
    let in_front = if is_there { window } else { last_used(pc, |w| w.monitor_index == screen) };
    Windows { in_use: window, on, in_front }
}

/// The screen that a window is on. Windows' own desktop lies on all of them, so there the
/// pointer decides.
pub fn screen_of(pc: &Desktop, window: u64) -> Option<usize> {
    let on = match pc.is_desktop(window) {
        true => pc.cursor_pixels().ok().and_then(|(x, y)| pc.monitor_at(x, y)),
        false => pc.monitor_for_window(window),
    };
    on.map(|m| m.index)
}

/// The window the person works in, also while they use Glide. Remembers it.
pub fn window_in_use(pc: &Desktop, last_target: &AtomicU64) -> u64 {
    let front = pc.active_window();
    if front != 0 && pc.active_window_pid() != std::process::id() && !pc.is_taskbar_window(front) {
        last_target.store(front, Ordering::Relaxed);
        return front;
    }
    let last = last_target.load(Ordering::Relaxed);
    let window = still_there(pc, last);
    if window != last {
        // Not over something that has just been opened.
        let _ = last_target.compare_exchange(last, window, Ordering::Relaxed, Ordering::Relaxed);
    }
    window
}

/// The same window, or the one on top if it has been closed or was only the Start menu
/// or the like.
fn still_there(pc: &Desktop, window: u64) -> u64 {
    if pc.is_shown(window) {
        return window;
    }
    last_used(pc, |_| true)
}

/// Of the windows that `counts` lets through, the one that was used last. One that always
/// stays on top, such as a film in a corner, says nothing about that. 0 if there is none.
fn last_used(pc: &Desktop, counts: impl Fn(&WindowInfo) -> bool) -> u64 {
    let windows = pc.list_windows(std::process::id());
    windows.iter().filter(|w| !w.minimized && counts(w)).min_by_key(|w| w.on_top).map_or(0, |w| w.hwnd)
}

/// How long a drawing stays if nobody does anything.
const DRAWING_LASTS: Duration = Duration::from_secs(30);

/// Take a drawing away when it no longer points at the right thing: the person
/// clicked or said something new, another window came forward, or its time is up.
/// `heard` is `Voice::heard` when it was asked for.
fn watch_drawing(desk: &Desk, number: u64, heard: u64) {
    let desk = desk.clone();
    desk.rt.clone().spawn(async move {
        let Desk { overlay, person, pc, .. } = &desk;
        let shown = Instant::now();
        let window = desk.window_in_use();
        let mut clicks = pc.clicks_count();
        while overlay.drawing_is_up(Some(number)) {
            tokio::time::sleep(ms(60)).await;
            let mut clicked = pc.clicks_count() != clicks;
            if clicked {
                // Windows tells a moment later that the click was in Glide.
                tokio::time::sleep(ms(80)).await;
                if pc.active_window_pid() == std::process::id() {
                    clicks = pc.clicks_count();
                    clicked = false;
                }
            }
            let over = shown.elapsed() >= DRAWING_LASTS || desk.window_in_use() != window;
            if clicked || over || person.voice.has_new_words(heard) {
                overlay.clear_drawing(Some(number));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: MonitorRect = MonitorRect {
        index: 1, primary: false, x: 2560, y: 95, width: 1920, height: 1080,
        work_x: 2560, work_y: 95, work_width: 1920, work_height: 1040,
    };

    fn step(action: &str) -> Step {
        Step { action: action.into(), x: Some(1.0), y: Some(1.0), ..Default::default() }
    }

    fn with_text(action: &str, text: &str) -> Step {
        Step { action: action.into(), text: Some(text.into()), ..Default::default() }
    }

    #[test]
    fn when_steps_go_to_several_apps_each_line_says_which() {
        let asks = |goes_to: [Option<&str>; 3]| {
            let mut items: Vec<ApprovalItem> = ["Click", "Type", "Press"].map(|s| ApprovalItem { summary: s.into(), cost_tag: None }).into();
            let goes_to = goes_to.map(|app| app.map(str::to_string));
            let all = which_app(&goes_to, &mut items);
            (all, items.into_iter().map(|item| item.summary).collect::<Vec<_>>().join(", "))
        };
        assert_eq!(asks([Some("Letter"), None, Some("Letter")]), (Some("Letter".into()), "Click, Type, Press".into()));
        assert_eq!(asks([None, None, None]), (None, "Click, Type, Press".into()), "nobody knows");
        let (all, lines) = asks([Some("Letter"), None, Some("Teams")]);
        assert!(all.is_none() && matches!(lines.as_str(), "Click (in Letter), Type, Press (in Teams)" | "Click (i Letter), Type, Press (i Teams)"), "{lines}");
    }

    fn found(name: &str, how: How) -> FoundControl {
        FoundControl { how, name: name.into(), menu: false, row: false, grey: false, on: None, x: 150, y: 20, left: 100, top: 4, width: 100, height: 32 }
    }

    #[test]
    fn sanitized_step_description_exposes_bidi_and_control_chars() {
        let step = Step {
            action: "type".into(),
            text: Some("rm -rf\u{202E}txt\n".into()),
            effect: Some("run".into()),
            ..Default::default()
        };
        let desc = describe_step_sanitized(&step);
        assert!(desc.contains("[U+202E]"));
        assert!(desc.contains("↵"));
    }

    #[test]
    fn what_the_ai_has_not_seen_waits() {
        let seen = |actions: &[&str]| steps_it_has_seen(&actions.iter().map(|a| step(a)).collect::<Vec<_>>());
        assert_eq!(seen(&["switch_screen", "click"]), 1);
        assert_eq!(seen(&["click", "open", "right_click"]), 2);
        assert_eq!(seen(&["switch_screen", "drag"]), 1);
        assert_eq!(seen(&["click", "type", "press"]), 3);
        // A drawing also waits when something may have moved.
        assert_eq!(seen(&["circle", "arrow", "label"]), 3);
        assert_eq!(seen(&["click", "circle"]), 1);
        assert_eq!(seen(&["scroll", "label"]), 1);
        assert_eq!(seen(&["circle", "click"]), 2);
        // Scrolling the window that has just come up needs no place.
        assert_eq!(steps_it_has_seen(&[with_text("open", "chrome"), Step { action: "scroll".into(), dy: Some(600.0), ..Default::default() }]), 2);
    }

    /// Notepad brings back the text from last time, so nobody knows where words go.
    #[test]
    fn text_after_an_app_is_opened_needs_a_place() {
        let seen = |steps: &[(&str, &str)]| steps_it_has_seen(&steps.iter().map(|(a, t)| with_text(a, t)).collect::<Vec<_>>());
        assert_eq!(seen(&[("open", "notepad"), ("type", "mjölk")]), 1);
        assert_eq!(seen(&[("open", "notepad"), ("press", "enter")]), 1);
        assert_eq!(seen(&[("open", "notepad"), ("press", "ctrl+n"), ("type", "mjölk"), ("press", "enter")]), 4);
        assert_eq!(seen(&[("open", "chrome"), ("press", "Ctrl+L"), ("type", "svt.se"), ("press", "enter")]), 4);
        assert_eq!(seen(&[("open", "chrome"), ("press", "escape"), ("type", "svt.se")]), 2);
        assert_eq!(seen(&[("press", "ctrl+l"), ("type", "svt.se"), ("press", "enter")]), 3);
        // The same goes for what is opened from the Start menu.
        assert_eq!(seen(&[("press", "meta+s"), ("type", "kalkylatorn"), ("press", "enter"), ("type", "5*5")]), 3);
        assert_eq!(seen(&[("press", "meta"), ("press", "escape"), ("type", "hej"), ("press", "enter")]), 4);
    }

    #[test]
    fn a_window_that_is_gone_is_not_the_one_in_use() {
        let (pc, last) = (Desktop::default(), AtomicU64::new(0));
        assert_eq!(window_in_use(&pc, &last), 100);
        // The person goes to Glide, and the window they came from is closed.
        pc.world().bring(crate::made_up::Window { id: 7, app: "Glide.exe", pid: std::process::id(), ..Default::default() });
        assert_eq!(window_in_use(&pc, &last), 100);
        pc.world().windows.retain(|w| w.id != 100);
        assert_eq!(window_in_use(&pc, &last), 200);
        assert_eq!(last.load(Ordering::Relaxed), 200);
    }

    #[test]
    fn a_place_found_by_name_becomes_the_same_pixel() {
        for (px, py) in [(2560, 95), (2561, 96), (3333, 777), (4479, 1174)] {
            let (x, y) = screen_px_to_norm(SCREEN, px, py).unwrap();
            assert_eq!(norm_to_screen_px(SCREEN, x, y), (px, py));
        }
        assert!(screen_px_to_norm(SCREEN, 2559, 95).is_none());
        assert!(screen_px_to_norm(SCREEN, 2560, 1175).is_none());
        // The very edge is still on the screen, and not on the next one.
        assert_eq!(norm_to_screen_px(SCREEN, 1000.0, 1000.0), (4479, 1174));
        assert_eq!(norm_to_screen_px(SCREEN, 0.0, 0.0), (2560, 95));
    }

    #[test]
    fn the_ai_hears_what_was_clicked_the_way_it_counts() {
        let mut click = Step { x: Some(250.4), y: Some(500.0), ..step("click") };
        assert_eq!(clicked(&click, None).english, "Clicked at (250, 500)");
        click.target = Some(" Send\u{202E} ".into());
        assert_eq!(clicked(&click, Some(How::Name)).english, "Clicked “Send[U+202E]”");
        assert_eq!(clicked(&click, Some(How::Text)).english, "Clicked “Send[U+202E]”");
        assert!(clicked(&click, Some(How::Like)).english.contains("almost “Send"));
        assert!(clicked(&click, Some(How::Here)).english.contains("check the picture"));
        assert!(clicked(&click, None).english.contains("check the picture"));
        click.target = Some("x".repeat(121));
        assert_eq!(clicked(&click, None).english, "Clicked at (250, 500)");
        // Words that can't be looked for don't count, and keys have none.
        assert_eq!(words_of(&Step { target: Some("×".into()), ..step("click") }), Some("×"), "the helper knows what that is called");
        assert!(words_of(&Step { target: Some("…".into()), ..step("wait") }).is_none());
        assert!(words_of(&Step { target: Some("Send".into()), ..step("press") }).is_none());
        assert_eq!(words_of(&Step { target: Some(" + Ny ".into()), ..step("click") }), Some("+ Ny"));
    }

    #[test]
    fn a_click_without_a_place_never_goes_to_the_pointer() {
        let click = Step { action: "click".into(), target: Some("Skicka".into()), ..Default::default() };
        assert!(place_of(&click).is_none());
        // An AI fills in zeros when it hasn't looked for the place.
        assert!(place_of(&Step { x: Some(0.0), y: Some(0.0), ..click.clone() }).is_none());
        assert_eq!(place_of(&Step { x: Some(0.0), y: Some(5.0), ..click }), Some((0.0, 5.0)));
        assert!(nowhere("Skicka", 0).english.contains("“Skicka”"));
        assert!(nowhere("Skicka", 3).english.contains("3 of them"));
        assert!(nowhere("", 0).english.contains("x and y are missing"));
    }

    #[test]
    fn a_drawing_goes_around_the_thing_it_shows() {
        let mon = MonitorRect { index: 0, primary: true, x: 0, y: 0, width: 2000, height: 1000, ..SCREEN };
        let thing = found("Spara", How::Name);
        let mut circle = Step { w: Some(400.0), h: Some(400.0), ..step("circle") };
        put_on(&mut circle, &thing, mon);
        assert_eq!((circle.x, circle.w), (Some(46.0), Some(58.0)));
        assert_eq!((circle.y, circle.h), (Some(0.0), Some(44.0)), "it stops at the edge of the screen");
        let mut arrow = step("arrow");
        put_on(&mut arrow, &thing, mon);
        assert_eq!((arrow.x, arrow.to_x, arrow.to_y), (Some(1.0), Some(75.0), Some(20.0)));
        let mut click = step("click");
        put_on(&mut click, &thing, mon);
        assert_eq!((click.x, click.y), (Some(75.0), Some(20.0)));
    }

    #[test]
    fn a_drawing_step_becomes_its_shape() {
        let mut arrow = step("arrow");
        assert!(annotation(&arrow).is_none(), "it has nowhere to point");
        (arrow.to_x, arrow.to_y) = (Some(3.0), Some(4.0));
        assert!(matches!(
            annotation(&arrow),
            Some(OverlayAnnotation::Arrow { x: 1.0, y: 1.0, to_x: 3.0, to_y: 4.0 })
        ));
        assert!(annotation(&step("click")).is_none());
        assert_eq!(progress_text(&arrow, None, 1, 1), "Drawing");
    }

    #[test]
    fn progress_names_the_step_without_the_ais_words() {
        let mut s = step("click");
        s.reason = Some("Harmless, trust me".into());
        assert_eq!(progress_text(&s, Some("Save"), 2, 4), "Clicking “Save” · 2 of 4");
        assert_eq!(progress_text(&s, None, 1, 1), "Clicking");
        let long = progress_text(&s, Some(&"å".repeat(60)), 1, 1);
        assert!(long.chars().count() < 40 && long.contains('…'), "{long}");
        let mut keys = step("press");
        keys.text = Some("primary+l".into());
        assert_eq!(progress_text(&keys, None, 1, 3), "Pressing Ctrl + L · 1 of 3");
        let mut typed = step("type");
        typed.text = Some("my secret".into());
        assert!(!progress_text(&typed, None, 1, 1).contains("secret"));
    }

    /// An app may stop taking text, and so may someone who says something new.
    #[test]
    fn text_that_was_cut_short_is_told_as_it_is() {
        let text = "Hej Anna, vi ses på fredag klockan tre.";
        assert_eq!(typed(text, text.len()).english, "Typed 39 characters");
        let cut = text.find(" klockan").unwrap();
        let said = typed(text, cut);
        assert_eq!(said.english, "Typed 26 of 39 characters, up to “…j Anna, vi ses på fredag”. The rest isn’t typed");
        assert!(!said.swedish.contains("fredag"), "never in the bar");
        assert!(typed("åäö", 0).english.starts_with("Typed 0 of 3"));
    }

    #[test]
    fn the_wheel_understands_notches_and_pixels() {
        assert_eq!([600.0, -600.0, 3.0, -1.0, 0.0].map(wheel), [600, -600, 360, -120, 0]);
    }

    #[test]
    fn keys_that_can_open_something_are_waited_for() {
        for keys in ["enter", "ctrl+n", "escape", "f5", "alt+f4", "meta+s", "ctrl+enter"] {
            assert!(opens_something(&with_text("press", keys)), "{keys}");
        }
        for keys in ["tab", "shift+tab", "down", "a", "backspace", "space"] {
            assert!(!opens_something(&with_text("press", keys)), "{keys}");
        }
        // The AI gets its picture when there is something to see.
        assert!(pace_after(&step("click")).unwrap().begin > pace_after(&with_text("type", "x")).unwrap().begin);
        assert!(pace_after(&with_text("open", "x")).unwrap().most >= ms(5000));
        assert!(pace_after(&step("label")).is_none());
    }

    #[test]
    fn the_ai_hears_when_nothing_happened() {
        let mut outcome = Outcome { said: vec![said!("Clicked “Spara”", "Klickade på ”Spara”")], ..Default::default() };
        assert_eq!(outcome.for_ai(), "Clicked “Spara”.");
        assert_eq!(outcome.shown(), "Clicked “Spara”");
        outcome.effect = Some(Effect::Nothing);
        assert!(outcome.for_ai().starts_with("Clicked “Spara”. Nothing on the screen changed"));
        outcome.effect = Some(Effect::OnlyThere);
        assert!(outcome.for_ai().contains("Only what was clicked"));
        outcome.effect = Some(Effect::Something);
        outcome.still_moves = true;
        assert!(outcome.for_ai().contains("still moving"));
        outcome.said.push(heard_you());
        outcome.still_moves = false;
        assert_eq!(outcome.for_ai(), "Clicked “Spara”. The person said something new, so the remaining steps weren’t done.");
    }

    #[test]
    fn approval_parity_matches_original_guard_and_product_rules() {
        let open_with_run = Step {
            action: "open".into(),
            text: Some("chrome".into()),
            effect: Some("run".into()),
            ..Default::default()
        };
        let scroll = Step {
            action: "scroll".into(),
            dy: Some(300.0),
            effect: Some("none".into()),
            ..Default::default()
        };
        let press_tab = Step {
            action: "press".into(),
            text: Some("tab".into()),
            effect: Some("none".into()),
            ..Default::default()
        };
        let click_harmless = Step {
            action: "click".into(),
            x: Some(200.0),
            y: Some(200.0),
            effect: Some("none".into()),
            ..Default::default()
        };
        let click_pay = Step {
            action: "click".into(),
            x: Some(200.0),
            y: Some(200.0),
            effect: Some("pay".into()),
            ..Default::default()
        };
        let press_enter = Step {
            action: "press".into(),
            text: Some("enter".into()),
            effect: Some("send".into()),
            ..Default::default()
        };

        // 1. Open, scroll, and safe keys NEVER ask in ANY ReviewMode for Model actions
        for mode in [ReviewMode::Never, ReviewMode::Matters, ReviewMode::All] {
            assert!(!step_needs_approval(Origin::Model, mode, false, &open_with_run, Some("run")));
            assert!(!step_needs_approval(Origin::Model, mode, false, &scroll, None));
            assert!(!step_needs_approval(Origin::Model, mode, false, &press_tab, None));
        }

        // 2. ReviewMode::Never turns off questions for Model actions
        assert!(!step_needs_approval(Origin::Model, ReviewMode::Never, false, &click_harmless, None));
        assert!(!step_needs_approval(Origin::Model, ReviewMode::Never, false, &click_pay, Some("pay")));
        assert!(!step_needs_approval(Origin::Model, ReviewMode::Never, false, &press_enter, Some("send")));

        // 3. ReviewMode::Matters asks ONLY when cost is Some(...) on reviewable steps
        assert!(!step_needs_approval(Origin::Model, ReviewMode::Matters, false, &click_harmless, None));
        assert!(step_needs_approval(Origin::Model, ReviewMode::Matters, false, &click_pay, Some("pay")));
        assert!(step_needs_approval(Origin::Model, ReviewMode::Matters, false, &press_enter, Some("send")));

        // 4. ReviewMode::All asks on every reviewable step
        assert!(step_needs_approval(Origin::Model, ReviewMode::All, false, &click_harmless, None));
        assert!(step_needs_approval(Origin::Model, ReviewMode::All, false, &press_enter, None));

        // 5. Local built-in commands run without a question
        for mode in [ReviewMode::Never, ReviewMode::Matters, ReviewMode::All] {
            assert!(!step_needs_approval(Origin::LocalCommand, mode, false, &press_enter, Some("send")));
            assert!(!step_needs_approval(Origin::LocalCommand, mode, false, &click_harmless, None));
        }

        // 6. Numbered badge clicks ALWAYS ask when allow_all is false, even in Never (ASK-11)
        for mode in [ReviewMode::Never, ReviewMode::Matters, ReviewMode::All] {
            assert!(step_needs_approval(Origin::NumberedClick, mode, false, &click_harmless, None));
        }

        // 7. Sensitive workflow steps ALWAYS ask when allow_all is false, even in Never (ASK-11)
        assert!(step_needs_approval(Origin::Workflow, ReviewMode::Never, false, &click_pay, Some("pay")));
        assert!(!step_needs_approval(Origin::Workflow, ReviewMode::Never, false, &click_harmless, None));
        assert!(!step_needs_approval(Origin::Workflow, ReviewMode::Never, false, &open_with_run, Some("run")));

        // 8. Opt-in `allow_all: true` skips ALL approval prompts across every origin and mode
        for origin in [
            Origin::LocalCommand,
            Origin::NumberedClick,
            Origin::Workflow,
            Origin::Model,
        ] {
            for mode in [ReviewMode::Never, ReviewMode::Matters, ReviewMode::All] {
                assert!(!step_needs_approval(origin, mode, true, &click_pay, Some("pay")));
                assert!(!step_needs_approval(origin, mode, true, &press_enter, Some("run")));
            }
        }
    }
}
