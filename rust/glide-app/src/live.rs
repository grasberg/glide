//! A conversation with Gemini Live, as Glide keeps track of it: whose turn it is,
//! what the AI has seen, what it has asked for and what was really done.

use crate::config::AppConfig;
use crate::desktop::Desktop;
use crate::google::{self, build_system_prompt, LiveClientInput, LiveServerEvent, Opening, Picture, Screens, WORKS_HERE};
use crate::steps::{beside_of, clicks, copied_again, has_a_place, may_paste, only_waits, sounds, turns_the_volume, windows_on, words_of, Desk, Effect, Held, HeldBack, Look, Outcome};
use glide_core::look::{Area, Seen};
use glide_core::system::MonitorRect;
use glide_core::validate::Step;
use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// A picture of a screen, as Google gets it and as Glide remembers it.
#[derive(Clone)]
pub struct Shown {
    pub seen: Arc<Seen>,
    pub jpeg: String,
}

impl Shown {
    const QUALITY: u8 = 60;

    /// Take one, when `window` is the one in use. Blocks for a few hundredths of a second.
    fn take(pc: &Desktop, mon: MonitorRect, window: u64) -> Option<Self> {
        let seen = Seen { windows: windows_on(pc, mon.index, window), ..pc.see_monitor(mon).ok()? };
        let jpeg = glide_core::zoom::jpeg_base64(&seen.picture, Self::QUALITY)?;
        Some(Self { seen: Arc::new(seen), jpeg })
    }

    /// An enlarged part of a screen, and which one.
    pub fn closer(pc: &Desktop, area: Area) -> Option<(usize, String)> {
        let mon = pc.enum_monitors().get(area.screen).copied()?;
        Some((area.screen, glide_core::zoom::jpeg_base64(&pc.look_closer(mon, area)?, 80)?))
    }
}

/// What the AI sees of the PC at one moment: the screen in use, or all of them.
#[derive(Clone)]
pub struct View {
    /// The one in use comes last, right before what is said about it.
    pub screens: Vec<Shown>,
    /// The screen with the window in use, or the one that someone has chosen.
    pub in_use: usize,
    /// All screens that there were, also when it only sees one of them.
    mons: Vec<MonitorRect>,
    /// The screens in it that Google hasn't got a picture of yet, as they look here.
    new: Vec<usize>,
}

impl View {
    /// Look at the screen in use, or at `all` of them, when `window` is the one in use. Blocks for a few
    /// hundredths of a second.
    pub fn take(pc: &Desktop, in_use: usize, all: bool, window: u64) -> Option<Self> {
        let mons = pc.enum_monitors();
        let last = mons.get(in_use).or_else(|| mons.first()).copied()?;
        let others: Vec<MonitorRect> = mons.iter().filter(|mon| all && mon.index != last.index).copied().collect();
        let screens: Vec<Shown> = std::thread::scope(|at_once| {
            let looks: Vec<_> = others.iter().map(|mon| at_once.spawn(|| Shown::take(pc, *mon, window))).collect();
            let last = Shown::take(pc, last, window);
            // Without the one in use, it's better to show nothing.
            last.map(|last| looks.into_iter().filter_map(|look| look.join().ok()?).chain([last]).collect())
        })?;
        let new = screens.iter().map(|shown| shown.seen.screen).collect();
        Some(Self { screens, in_use: last.index, mons, new })
    }

    pub fn on(&self, screen: usize) -> Option<&Shown> {
        self.screens.iter().find(|shown| shown.seen.screen == screen)
    }

    /// Whether this screen is in it, and is the same one now. With one less, they may have other numbers.
    pub fn still_shows(&self, screen: usize, now: &[MonitorRect]) -> bool {
        let place = |mons: &[MonitorRect]| mons.get(screen).map(|m| (m.x, m.y, m.width, m.height));
        self.on(screen).is_some() && place(&self.mons) == place(now)
    }

    /// Only this screen of it.
    pub fn only(mut self, screen: usize) -> Option<Self> {
        self.screens.retain(|shown| shown.seen.screen == screen);
        self.new.retain(|new| *new == screen);
        self.in_use = screen;
        (!self.screens.is_empty()).then_some(self)
    }

    /// Whether Google hasn't seen all of it.
    pub fn is_news(&self) -> bool {
        !self.new.is_empty()
    }

    /// What Google gets of it. An AI that `sees_all` has to know which screen is which.
    fn pictures(&self, sees_all: bool) -> Vec<Picture> {
        let (of, in_use) = (self.mons.len(), self.in_use + 1);
        // “What is this?” may come right after a picture of a film on the other screen.
        let last = self.new.last().filter(|_| !self.new.contains(&self.in_use));
        let says = |screen: usize| match () {
            _ if !sees_all => String::new(),
            _ if screen == self.in_use => format!("[Glide] Screen {in_use} of {of}{WORKS_HERE}:"),
            _ if last == Some(&screen) => format!("[Glide] Screen {} of {of}. The user still works on screen {in_use}, which looks as before:", screen + 1),
            _ => format!("[Glide] Screen {} of {of}:", screen + 1),
        };
        let new = self.screens.iter().filter(|shown| self.new.contains(&shown.seen.screen));
        new.map(|shown| Picture { screen: shown.seen.screen, says: says(shown.seen.screen), jpeg: shown.jpeg.clone() }).collect()
    }
}

/// Whose turn it is in a live conversation, and which sentence is being said.
#[derive(Default)]
pub struct LiveTurn {
    pub sentence: u64,
    /// This sentence has already led to something.
    pub acted: bool,
    /// The AI is talking or using the desktop.
    ai: bool,
    /// It has asked for steps and hasn't said anything since.
    steps: bool,
    /// Glide has scrolled or clicked for what the microphone still takes for the same sentence. Google may have put the first
    /// half of it into words by then, but Whisper always reads it from the beginning.
    pub did_early: bool,
}

impl LiveTurn {
    /// Only the start of a sentence is read here: 6 seconds of 16 kHz sound.
    pub const START_BYTES: usize = 6 * 32_000;

    pub fn next_sentence(&mut self) {
        self.sentence += 1;
        self.acted = false;
    }

    /// The AI works on what was said. What Glide heard of it is out of date.
    fn ai_begins(&mut self) {
        if !self.ai {
            self.ai = true;
            self.next_sentence();
        }
    }

    pub fn ai_asks_for_steps(&mut self) {
        self.ai_begins();
        self.steps = true;
    }

    pub fn ai_talks(&mut self) {
        self.ai_begins();
        self.steps = false;
    }

    /// Google also says this right after it asks for steps, and then goes on
    /// when they are done.
    pub fn ai_pauses(&mut self) {
        if !std::mem::take(&mut self.steps) {
            self.ai = false;
        }
    }

    pub fn person_begins(&mut self) {
        self.ai = false;
        self.steps = false;
    }

    /// The AI says something, and it may not have been heard to the end yet.
    pub fn ai_is_heard(&self) -> bool {
        self.ai && !self.steps
    }

    pub fn may_listen(&self) -> bool {
        !self.ai && !self.acted
    }

    pub fn may_open(&self, sentence: u64) -> bool {
        self.may_listen() && sentence == self.sentence
    }
}

/// What a live AI has said, as text. Only the latest answer is shown.
#[derive(Default)]
pub struct LiveText {
    /// The answer on the screen is finished.
    over: bool,
    /// When Google said so.
    ended: Option<Instant>,
    /// Something has been added to it since then. That may have been the beginning of the
    /// next answer, and then there is more to come.
    late: bool,
    last: Option<Instant>,
}

impl LiveText {
    /// The AI has ended its turn.
    pub fn ends(&mut self, now: Instant) {
        (self.over, self.ended, self.late) = (true, Some(now), false);
    }

    /// Something else has come between, so the next words begin a new answer.
    pub fn is_over(&mut self) {
        (self.over, self.late) = (true, false);
    }

    /// Whether a piece of text belongs to a new answer. Google may send the last
    /// words of one just after saying that it is over.
    pub fn starts_anew(&mut self, now: Instant) -> bool {
        let pause = Duration::from_millis(if self.late { 1500 } else { 700 });
        let quiet = self.last.replace(now).is_none_or(|at| now - at > pause);
        let long_over = !self.late && self.ended.is_some_and(|at| now - at > Duration::from_millis(350));
        let anew = self.over && (quiet || long_over);
        if anew {
            (self.over, self.ended) = (false, None);
        }
        self.late = self.over;
        anew
    }
}

/// The last steps a live AI got done. Live models often ask for the same ones
/// once more just after hearing that they are done. By then something else may be
/// where they clicked, and the same words would be written twice.
#[derive(Default)]
pub struct LastSteps {
    last: Option<Last>,
    in_vain: Option<InVain>,
}

/// A harmless click that led to nothing at all.
struct InVain {
    step: Step,
    /// How many times in a row.
    tries: u32,
    /// `Voice::times` then.
    times: u64,
}

struct Last {
    steps: Vec<Step>,
    at: Instant,
    /// `Voice::times` then. The person may well mean the same thing once more.
    times: u64,
    /// The window that came up, when something was opened.
    window: Option<u64>,
    /// Something else has been asked for in writing since then.
    earlier: bool,
    /// They changed what is on the screen.
    changed: bool,
    /// What was clicked is a switch or the like, and this says whether that turned it on.
    on: Option<bool>,
    /// The same one had just been clicked before that.
    again: bool,
    /// It was shown in grey when it was clicked.
    on_grey: bool,
    /// Something was to be copied, and wasn't.
    nothing_copied: bool,
    /// What the AI had asked for after them, and wasn't done.
    then: Option<Step>,
    /// When the AI asked for them again and was told that they are done.
    told: Cell<Option<Instant>>,
}

impl LastSteps {
    const SOON: Duration = Duration::from_secs(4);
    /// Something that takes long to start is asked for again later.
    const OPENED: Duration = Duration::from_secs(15);
    /// Before this, the AI can't have read an answer and asked for something because of it.
    const TO_READ: Duration = Duration::from_millis(400);

    /// One more try may help. After that, an AI that sees nothing happen could go on for ever.
    const TRIES: u32 = 2;

    fn is_harmless(step: &Step) -> bool {
        clicks(&step.action) && step.effect.as_deref().is_none_or(|effect| effect == "none")
    }

    /// Whether an AI that asks for this means the same as before.
    fn is_same(new: &Step, old: &Step) -> bool {
        let near = |new: Option<f64>, old: Option<f64>| match (new, old) {
            (Some(a), Some(b)) => (a - b).abs() <= 20.0,
            // The AI doesn't always say where the thing it names is. A place that it
            // didn't give before is news.
            (new, _) => new.is_none(),
        };
        // It may leave that out the second time. But if it didn't tell before, the click may
        // have gone wrong.
        let another_row = |new: &Step, old: &Step| !beside_of(new).is_empty() && beside_of(new) != beside_of(old);
        // For keys and what it opens, the screen is only a guess, and another one when it has seen what came of it.
        let another_screen = has_a_place(new) && new.screen.zip(old.screen).is_some_and(|(new, old)| new != old);
        new.action == old.action
            && !another_screen
            && new.text == old.text
            && words_of(new) == words_of(old)
            && !another_row(new, old)
            && near(new.x, old.x)
            && near(new.y, old.y)
            && near(new.to_x, old.to_x)
            && near(new.to_y, old.to_y)
            && new.to_target == old.to_target
    }

    /// Remember what really was done.
    pub fn done(&mut self, steps: &[Step], effect: Option<Effect>, times: u64, now: Instant) {
        // Going on scrolling or pressing Tab is fine, and so is another try with a
        // harmless click that led to nothing at all. The key that pauses the music starts it, too.
        let matters = |s: &Step| clicks(&s.action) || sounds(s) || matches!(s.action.as_str(), "type" | "drag" | "open");
        let missed = effect == Some(Effect::Nothing) && steps.len() == 1 && Self::is_harmless(&steps[0]);
        let is_it = |last: &Last| last.times == times && matches!((only_waits(&last.steps).1, only_waits(steps).1), ([before], [now]) if Self::is_same(now, before));
        let in_vain = |last: &Last| last.nothing_copied && last.times == times && last.steps.len() == steps.len() && steps.iter().zip(&last.steps).all(|(a, b)| Self::is_same(a, b));
        let again = self.last.as_ref().is_some_and(|last| is_it(last) || in_vain(last));
        self.last = (steps.iter().any(matters) && !missed).then(|| Last {
            steps: steps.to_vec(),
            at: now,
            times,
            window: None,
            earlier: false,
            changed: effect == Some(Effect::Something),
            on: None,
            again,
            on_grey: false,
            nothing_copied: false,
            then: None,
            told: Cell::new(None),
        });
    }

    /// Count the clicks that lead to nothing. Here every place is one on the screen, also when
    /// the AI pointed in an enlarged part of it.
    pub fn count(&mut self, done: &[Step], effect: Option<Effect>, times: u64) {
        match done {
            [click] if effect == Some(Effect::Nothing) && Self::is_harmless(click) => {
                let before = self.in_vain.take().filter(|vain| vain.times == times && Self::is_same(click, &vain.step));
                self.in_vain = Some(InVain { step: click.clone(), tries: 1 + before.map_or(0, |vain| vain.tries), times });
            }
            // Waiting changes nothing about that.
            _ if effect == Some(Effect::Something) || done.iter().any(|s| s.action != "wait") => self.in_vain = None,
            _ => {}
        }
    }

    /// What the AI hears instead of clicking there once more.
    pub fn is_in_vain(&self, steps: &[Step], times: u64) -> Option<String> {
        let [click] = steps else { return None };
        let vain = self.in_vain.as_ref().filter(|vain| vain.tries >= Self::TRIES && times <= vain.times && Self::is_same(click, &vain.step))?;
        Some(format!("Not done: you have clicked that {} times, and nothing on the screen changed. Don’t click it again. Try another way, or tell the user that nothing happens.", vain.tries))
    }

    /// Someone writes a new request, and may well want the same thing done once more for that.
    pub fn is_for_an_earlier_request(&mut self) {
        self.in_vain = None;
        if let Some(last) = &mut self.last {
            last.earlier = true;
        }
    }

    pub fn opened(&mut self, window: Option<u64>) {
        if let Some(last) = &mut self.last {
            last.window = window;
        }
    }

    /// `Outcome::on`.
    pub fn switched(&mut self, on: Option<bool>) {
        if let Some(last) = &mut self.last {
            last.on = on;
        }
    }

    /// `Outcome::copied`.
    pub fn copied(&mut self, worked: bool) {
        if let Some(last) = &mut self.last {
            last.nothing_copied = !worked;
        }
    }

    /// `Outcome::on_grey`. Many forms only look at a box when it's left, and then wake the button. So the click may
    /// only have left it, and the next one is the first that does anything.
    pub fn was_on_grey(&mut self) {
        if let Some(last) = self.last.as_mut().filter(|last| only_waits(&last.steps).1.len() == 1) {
            last.on_grey = true;
        }
    }

    /// The step that the AI had asked for after them, when it wasn't done.
    pub fn ended_before(&mut self, then: Option<Step>) {
        if let Some(last) = &mut self.last {
            last.then = then;
        }
    }

    /// The person may have gone to another window since something was opened. Then the AI may ask
    /// for it again before it goes on, and the same window comes forward. An AI that is told to
    /// send only the rest would write in theirs.
    pub fn may_come_back(&mut self, desk: &Desk) {
        let only_opened = |last: &Last| last.steps.iter().all(|s| s.action == "open");
        let left = self.last.take_if(|last| only_opened(last) && last.window.is_some_and(|window| !desk.pc.in_front(window)));
        if let Some((name, window)) = left.and_then(|last| Some((last.steps.last()?.text.clone()?, last.window?))) {
            desk.person.opened(&name, window);
        }
    }

    /// They still count as just done, also when someone has said something since then.
    fn still_count(&mut self, times: u64, now: Instant) {
        if let Some(last) = self.last.as_mut().filter(|last| !last.earlier) {
            (last.at, last.times) = (now, times);
        }
    }

    /// What the AI hears instead of getting the same steps again. `came` is when it asked for
    /// them, and `times` is `Voice::heard` then.
    pub fn refuse(&self, steps: &[Step], times: u64, came: Instant, now: Instant) -> Option<String> {
        // Steps that were asked for while the last ones were done may have an older number.
        let last = self.last.as_ref().filter(|last| times <= last.times)?;
        let begins_with = |did: &&[Step]| !did.is_empty() && steps.len() >= did.len() && steps.iter().zip(*did).all(|(a, b)| Self::is_same(a, b));
        // When it waited for a button before it clicked, it may leave that out now.
        let did = [&last.steps[..], only_waits(&last.steps).1].into_iter().find(begins_with)?;
        let only_opened = did.iter().all(|s| s.action == "open");
        if now - last.at >= if only_opened { Self::OPENED } else { Self::SOON } {
            return None;
        }
        let n = did.len();
        if last.nothing_copied {
            // It has to be marked and copied again, and only then pasted. But nothing else is done twice, such as
            // going to the next page.
            let is_read = came > last.at + Self::TO_READ;
            return (!is_read || last.again || !copied_again(did)).then(|| format!("Nothing was done: the first {n} of these steps were already done a moment ago, but nothing was copied. Send only what selects it and copies it, or select it in another way, and paste it after that."));
        }
        // A call has room for 16 percent, and someone may want more than that.
        let only_volume = did.iter().all(turns_the_volume);
        if steps.len() == n {
            // A guide has “Nästa” in the same place on every page. An AI that has been told and
            // still wants it means the next one.
            let may_be_next = last.changed && last.on.is_none() && steps.len() == 1 && Self::is_harmless(&steps[0]);
            // And it may have been turned the wrong way. But only once, or it would be turned for ever.
            let on = last.on.filter(|_| steps.len() == 1 && !last.again);
            let was_grey = last.on_grey && !last.again;
            let told = last.told.get();
            if (may_be_next || only_volume || on.is_some() || was_grey) && told.is_some_and(|told| came > told + Self::TO_READ) {
                return None;
            }
            last.told.set(told.or(Some(now)));
            // Nobody has looked since then, and what it's called may be “Mute”.
            let turned = on.map(|on| {
                let (now, not) = if on { ("on", "off") } else { ("off", "on") };
                format!("That click turned “{}” {now}. If it should be {not}, send it again. Otherwise go on, or say that it is done.", words_of(&steps[0]).unwrap_or_default())
            });
            let what_now = match &turned {
                _ if only_volume => "If the user wants more than that, send it again. Otherwise go on, or say that it is done.",
                Some(turned) => turned,
                _ if was_grey => "It was shown in grey when you clicked, so that may only have left the box before it. If the newest picture shows that nothing came of it, send it once more. Otherwise go on, or say that it is done.",
                _ if may_be_next => "If the newest picture shows that it is needed there too, such as Next on the next page, send it again. Otherwise go on, or say that it is done. To do the same thing several times, send all of it in one call.",
                _ => "Look at the newest picture and go on, or say that it is done. To do the same thing several times, send all of it in one call.",
            };
            return Some(format!("Already done a moment ago, so it was not done again. {what_now}"));
        }
        // Several clicks on the same thing are meant. Typing it all again isn't, and
        // neither is one more tab with the same page. Nor is a tick in a box, when what it asked for
        // after that is all that is left.
        let is_the_rest = |(then, new): (&Step, &Step)| then.action == new.action && then.text == new.text && words_of(then) == words_of(new);
        let goes_on_the_same = last.then.as_ref().zip(steps.get(n)).is_some_and(is_the_rest);
        let again = !only_volume && (n > 1 || goes_on_the_same || matches!(did[0].action.as_str(), "type" | "open"));
        again.then(|| format!("Nothing was done, because the first {n} of these steps were already done a moment ago. Look at the newest picture and send only the rest."))
    }
}

/// What went wrong with some steps. What the AI had asked for before it could know that was planned for when it had
/// gone well.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrong {
    /// The person said no, or they couldn't be done at all.
    Refused,
    /// What wasn't opened has no window, so what is written for it would end up in another one.
    NotOpened,
    /// What wasn't copied can't be pasted, but something older can.
    NotCopied,
    /// A click was held back. With the screen that the AI named for it.
    NotClicked(Option<i32>),
    /// What was waited for never came, or has to be read first.
    InVain,
}

/// “Papperskorg” for “Papperskorg icon”. An AI may well say one of them first, and then the other.
fn without_its_kind(words: &str) -> String {
    const KINDS: [&str; 8] = ["icon", "ikon", "ikonen", "button", "knapp", "knappen", "symbol", "symbolen"];
    let words = words.to_lowercase();
    let its: Vec<&str> = words.split_whitespace().filter(|word| !KINDS.contains(word)).collect();
    if its.is_empty() { words } else { its.join(" ") }
}

/// A click that Glide didn't do at once, and what the AI got to look at instead.
pub struct Doubt {
    pub step: Step,
    /// The numbers that the AI gave for it, which may have been about another enlarged picture.
    pub sent: (f64, f64),
    /// The enlarged part of the screen. Without one, it only had to look again.
    pub area: Option<Area>,
    pub at: Instant,
    /// The AI has heard that its place wasn't in the enlarged picture.
    pub told: bool,
}

impl Doubt {
    const LASTS: Duration = Duration::from_secs(60);

    /// An AI that sees all screens says which one it means, and this step is on another one.
    pub fn is_elsewhere(&self, step: &Step) -> bool {
        step.screen.zip(self.step.screen).is_some_and(|(new, old)| new != old)
    }

    /// How the place in these steps is meant, when they begin with that click again. A
    /// place in the enlarged picture is turned into one on the screen. `Err` is what the
    /// AI hears when nobody can tell, and then nothing is done.
    pub fn read(&mut self, steps: &mut [Step], now: Instant) -> Result<Look, String> {
        let is_for_it = |step: &Step| clicks(&step.action) && step.screen.is_some() && step.screen == self.step.screen;
        let first_elsewhere = steps.first().is_some_and(|step| self.is_elsewhere(step));
        if self.area.is_some() && now - self.at <= Self::LASTS && first_elsewhere && steps.iter().any(is_for_it) {
            return Err(format!(
                "Nothing was done: that click has to come first, or nobody knows which picture its place is in. {}.",
                Self::explanation(self.step.screen)
            ));
        }
        let Some(new) = steps.first_mut().filter(|new| clicks(&new.action)) else { return Ok(Look::Far) };
        let Some((x, y)) = new.x.zip(new.y).filter(|_| now - self.at <= Self::LASTS) else { return Ok(Look::Far) };
        let plain = |s: &Step| words_of(s).map(without_its_kind);
        let same_words = plain(new) == plain(&self.step) || plain(new).is_none() || plain(&self.step).is_none();
        if first_elsewhere {
            return Ok(Look::Far);
        }
        let Some(area) = &self.area else { return Ok(if same_words { Look::Again } else { Look::Far }) };
        let place = area.on_screen(x, y);
        let near = |(a, b): (f64, f64), (x, y): (f64, f64), most: f64| (a - x).abs() <= most && (b - y).abs() <= most;
        let before = self.step.x.zip(self.step.y).unwrap_or(self.sent);
        if !same_words {
            // It can read them better now, or it has gone back to the whole screen. But when it points at the same place in this
            // picture as before that, it's the same thing with another name. The middle may be that of the whole screen, too.
            let is_sure = !near((x, y), (500.0, 500.0), 60.0) || near((x, y), self.sent, 8.0);
            return Ok(Look::Either(place.0, place.1, is_sure && near(place, before, 18.0)));
        }
        // The same numbers as before mean another place in this picture, unless that is just where it pointed.
        if near((x, y), self.sent, 8.0) && !near(place, before, 18.0) {
            if !std::mem::replace(&mut self.told, true) {
                return Err(format!(
                    "Not clicked yet: x and y are the same as before. {}. If you still mean the place where you pointed before that picture, send the same once more.",
                    Self::explanation(new.screen)
                ));
            }
            if !near(self.sent, before, 1.0) {
                (new.x, new.y) = (Some(before.0), Some(before.1));
            }
            return Ok(Look::Closely);
        }
        (new.x, new.y) = (Some(place.0), Some(place.1));
        Ok(Look::Enlarged(x, y))
    }

    /// What the AI is told about the enlarged picture. `screen` is the one that it named for the click.
    pub fn explanation(screen: Option<i32>) -> String {
        let (which, with) = match screen {
            Some(n) => (format!("screen {n}"), format!("`screen` {n} and with ")),
            None => ("the screen".into(), String::new()),
        };
        format!(
            "The last picture is an enlarged part of {which}. Find the thing in it and send the same click again, with {with}x and y in THAT picture's own 0..1000 grid: \
             (0,0) is its top-left corner and (500,500) its middle. If the thing isn't in it, send one `wait` step with `seconds` 1, and you get the whole screen again"
        )
    }
}

/// What was said and done lately, so that a new connection can go on from there.
/// Only kept in memory, and only for as long as the conversation.
#[derive(Default, Clone)]
pub struct Memory {
    lines: VecDeque<(&'static str, String)>,
    /// The last thing the person asked for, also when a long task has pushed it out of
    /// the lines.
    request: Option<String>,
    /// And what that was before it.
    before: Option<String>,
}

impl Memory {
    const LINES: usize = 14;
    const LONGEST: usize = 400;
    const PERSON: &str = "The user";

    fn add(&mut self, who: &'static str, words: &str) {
        // A piece of what the AI says may end with the space before the next one.
        let words = words.trim_start();
        if words.is_empty() {
            return;
        }
        if self.lines.len() == Self::LINES {
            self.lines.pop_front();
        }
        self.lines.push_back((who, words.chars().take(Self::LONGEST).collect()));
    }

    pub fn person(&mut self, words: &str) {
        let words = words.trim();
        if !words.is_empty() {
            self.add(Self::PERSON, words);
            self.before = std::mem::replace(&mut self.request, self.lines.back().map(|(_, words)| words.clone()));
        }
    }

    /// The last thing the person said was only a part of it. All of it comes now.
    pub fn person_goes_on(&mut self) {
        if let Some(at) = self.lines.iter().rposition(|(who, _)| *who == Self::PERSON) {
            self.lines.remove(at);
        }
        self.request = self.before.take();
    }

    /// The AI's words come in pieces.
    pub fn ai(&mut self, piece: &str, anew: bool) {
        match self.lines.back_mut() {
            Some(("You", words)) if !anew => {
                let left = Self::LONGEST.saturating_sub(words.chars().count());
                if left > 0 {
                    words.extend(piece.chars().take(left));
                }
            }
            _ => self.add("You", piece),
        }
    }

    pub fn did(&mut self, what: &str) {
        self.add("Done on the desktop", what);
    }

    /// Something that needed no AI. It's nothing for the AI to go on with.
    pub fn glide_did(&mut self, words: &str) {
        self.add("The user asked Glide itself for this", words);
    }

    /// The last thing that the AI said was a question.
    fn ai_asked(&self) -> bool {
        self.lines.back().is_some_and(|(who, words)| *who == "You" && words.contains('?'))
    }

    pub fn last_request(&self) -> Option<&str> {
        self.request.as_deref()
    }

    fn text(&self) -> Option<String> {
        let pushed_out = self.request.as_ref().filter(|_| self.lines.iter().all(|(who, _)| *who != Self::PERSON));
        let first = pushed_out.map(|request| format!("The user: {request}\n…"));
        let lines = self.lines.iter().map(|(who, words)| format!("{who}: {}", words.trim_end()));
        let all: Vec<String> = first.into_iter().chain(lines).collect();
        (!all.is_empty()).then(|| all.join("\n"))
    }
}

/// Steps the AI has asked for, and what it knew then.
pub struct Call {
    pub id: String,
    pub steps: Vec<Step>,
    pub came: Instant,
    /// `Voice::heard` then.
    pub heard: u64,
    /// What it had seen, and since when.
    pub seen: Option<(Instant, View)>,
}

/// The steps that are being done now.
pub struct Doing {
    pub id: String,
    pub asked: Vec<Step>,
    pub came: Instant,
    /// The same as in their `Group`.
    pub heard: Arc<AtomicU64>,
    /// Set to end them.
    pub over: Arc<AtomicBool>,
    /// Google wants no answer any more, so what was done is told with the next thing.
    pub taken_back: bool,
    /// The person has chosen a screen in Settings since they began, and it counts more than where they end.
    pub they_chose_a_screen: bool,
    /// See `Live::to_open`. They may have asked for something else since then.
    pub to_open: Option<(String, u64)>,
}

/// A conversation with Gemini Live. It ends when this is dropped, and so do the
/// steps that are being done for it.
pub struct Live {
    tx: mpsc::UnboundedSender<LiveClientInput>,
    /// It began with written words, so the microphone is off, nothing is said
    /// aloud and the screen is only shown when it's needed.
    pub typed: bool,
    /// The AI sees all screens, and says which one each place is on.
    pub sees_all: bool,
    /// What someone wrote, until the AI is done with it.
    pub request: Option<String>,
    /// How many times the AI has asked for steps since the person said something.
    pub rounds: usize,
    /// Something has been done for the request in writing.
    pub begun: bool,
    pub used: Instant,
    /// Google was ready once, so a connection that breaks is worth mending.
    pub was_ready: bool,
    /// What the AI has seen lately and since when, the newest at the end.
    pictures: VecDeque<(Instant, View)>,
    /// The next picture of these screens is news, however it looks. The last one was only an enlarged
    /// part of the screen, or came while some steps were being done, and the AI sees that too late.
    must_look: Vec<usize>,
    /// How much Google has got since the last picture of each screen, counted as sound.
    since: BTreeMap<usize, usize>,
    /// What the microphone has heard lately. A new connection gets it if the old one
    /// breaks in the middle of a sentence.
    sound: VecDeque<(Instant, Vec<u8>)>,
    /// When anything was sent. Google hangs up on someone who is silent for long.
    pub sent: Instant,
    pub text: LiveText,
    pub last: LastSteps,
    pub doing: Option<Doing>,
    pub waiting: VecDeque<Call>,
    pub doubt: Option<Doubt>,
    /// See `Outcome::held`, and when that was. It still counts when the AI has looked at the whole screen again.
    held: Option<(Held, Instant)>,
    /// What Glide has scrolled to instead of a click, since the person said something or
    /// something was clicked.
    pub brought_on: Vec<String>,
    /// What the person has asked to have opened, by the name they gave it, and `Voice::times` then.
    /// Only until something has been opened, or the AI stands by what it wants.
    pub to_open: Option<(String, u64)>,
    /// Such names that the AI has got to know may be another app's, and what it wanted to open instead.
    /// Once is enough for each of those.
    pub told_of: Vec<(String, String)>,
    /// When the AI was told what came of the last steps, and what went wrong with them.
    pub told: Option<(Instant, Vec<Wrong>)>,
    /// What it has heard wasn't clicked, and the step just as it gave it. The place in that may have been
    /// one in an enlarged picture.
    pub held_back: Vec<(HeldBack, Step)>,
    /// The person has said stop, and nothing since then.
    stopped: Option<Stopped>,
    /// They wrote it while the AI was talking. Google can't know that, and goes on until the turn is over
    /// or it gets something else.
    pub silenced: bool,
    pub memory: Memory,
    /// What has been done that the AI hasn't heard of, such as for a call that was taken
    /// back. It's told with the next thing.
    owed: Vec<String>,
    /// What they asked for after what Glide has done already, until the AI asks for some steps.
    pub rest: Option<String>,
    /// All that they asked for was to scroll, and Glide did it before the AI asked for it: which way, `Voice::heard`
    /// for that call and when it got the answer.
    counted_off: Option<(bool, u64, Instant)>,
    /// Something has been written before, so the AI may still be at that.
    wrote: bool,
    changed: bool,
    /// How many written words are on their way, and when Google got the last ones.
    on_their_way: usize,
    arrived: Option<Instant>,
    /// Incremented on each stop so stale `Arrived` events from before a stop are ignored.
    stop_gen: u64,
    /// When the last words or answer that it has got left the PC, and it was the AI's turn. A
    /// picture that left after them comes too late for that turn, also when it takes long to send.
    got: Option<Instant>,
    /// The same for those that are on their way.
    left: VecDeque<Instant>,
    /// The AI has said or asked for something since the last words or answer.
    replied: bool,
    /// When it last did, and its turn isn't over.
    heard: Option<Instant>,
    in_its_turn: bool,
    /// All of its answer has come.
    said_all: bool,
    /// The last sign of life while something is to come from it. Nothing is when this
    /// is `None`.
    waits_since: Option<Instant>,
    /// When the person said something aloud that it hasn't answered.
    unanswered: Option<Instant>,
    /// A sound cut it off, and no words have come of it.
    cut_off: bool,
    /// It ended its turn without a word about the last thing.
    silent_since: Option<Instant>,
    nudged: bool,
}

/// The person has said stop.
#[derive(Clone, Copy)]
struct Stopped {
    /// `Voice::worded` then, or `Voice::times` when they wrote it. All they said up to then is over.
    times: u64,
    wrote: Option<Instant>,
    /// How many times the AI has gone on with it all the same, and when it heard of it last.
    again: u32,
    told: Instant,
}

impl Live {
    /// How long a written conversation waits for a follow-up.
    const TYPED_REST: Duration = Duration::from_secs(60);
    /// An AI that ends its turn without a word usually says something a moment later.
    const SILENT: Duration = Duration::from_secs(5);
    /// And one that has got something to do, but never says anything at all.
    const NOTHING: Duration = Duration::from_secs(25);
    /// The same, when a cough may have cut off what it was about to say.
    const NOTHING_AFTER_A_SOUND: Duration = Duration::from_secs(8);
    /// Nobody waits longer than this for an answer to something said aloud. It may have
    /// been for someone else.
    const SAID: Duration = Duration::from_secs(15);
    /// Google hangs up after two minutes of silence.
    const KEEP_ALIVE: Duration = Duration::from_secs(60);
    /// So long after some words have arrived, what comes from the AI is about something older.
    /// It has never answered faster than in half a second.
    const TO_READ: Duration = Duration::from_millis(250);

    /// Whether an AI would get to know something else, or speak in another way, with other
    /// settings.
    pub fn begins_differently(one: &AppConfig, other: &AppConfig) -> bool {
        let how = |cfg: &AppConfig| (build_system_prompt(cfg, &Screens::default()), cfg.gemini_live_voice.clone(), cfg.ready_key().ok(), cfg.shows_all_screens());
        how(one) != how(other)
    }

    /// Begin a conversation, or go on with one after the connection broke. `opening`
    /// says how, and gets its voice and prompt here.
    pub fn begin(
        cfg: &AppConfig,
        key: &str,
        typed: bool,
        memory: Memory,
        opening: Opening,
    ) -> (Self, mpsc::UnboundedReceiver<LiveServerEvent>) {
        let prompt = build_system_prompt(cfg, &opening.screens);
        let history = memory.text();
        let sees_all = opening.screens.all_are_seen();
        let (tx, rx_in) = mpsc::unbounded_channel();
        let (tx_out, events) = mpsc::unbounded_channel();
        google::start(key, Opening { voice: cfg.gemini_live_voice.clone(), prompt, history, ..opening }, rx_in, tx_out);
        let now = Instant::now();
        let live = Self {
            tx,
            typed,
            sees_all,
            request: None,
            rounds: 0,
            begun: false,
            used: now,
            was_ready: false,
            pictures: VecDeque::new(),
            must_look: Vec::new(),
            since: BTreeMap::new(),
            sound: VecDeque::new(),
            sent: now,
            text: LiveText::default(),
            last: LastSteps::default(),
            doing: None,
            waiting: VecDeque::new(),
            doubt: None,
            held: None,
            brought_on: Vec::new(),
            to_open: None,
            told_of: Vec::new(),
            told: None,
            held_back: Vec::new(),
            stopped: None,
            silenced: false,
            memory,
            owed: Vec::new(),
            rest: None,
            counted_off: None,
            wrote: false,
            changed: false,
            on_their_way: 0,
            arrived: None,
            stop_gen: 0,
            got: None,
            left: VecDeque::new(),
            replied: true,
            heard: None,
            in_its_turn: false,
            said_all: false,
            waits_since: None,
            unanswered: None,
            cut_off: false,
            silent_since: None,
            nudged: false,
        };
        (live, events)
    }

    fn send(&mut self, input: LiveClientInput) {
        self.sent = Instant::now();
        let _ = self.tx.send(input);
    }

    pub fn hear(&mut self, pcm: Vec<u8>) {
        if self.sound.len() == google::EARLY_SOUND {
            self.sound.pop_front();
        }
        self.sound.push_back((Instant::now(), pcm.clone()));
        self.since.values_mut().for_each(|since| *since += pcm.len());
        self.send(LiveClientInput::AudioPcm16k(pcm));
    }

    /// Hear once more what someone has said since then, but to the old connection.
    pub fn hear_again(&mut self, old: &Live, since: Instant) {
        // A voice is only noticed a moment after it began.
        let since = since.checked_sub(Duration::from_millis(400)).unwrap_or(since);
        for (_, pcm) in old.sound.iter().filter(|(at, _)| *at >= since) {
            self.hear(pcm.clone());
        }
    }

    /// Show what is new, and nothing has to come of that. `note` is what Glide has to say about it.
    pub fn show(&mut self, view: View, note: Option<String>) {
        let mut pictures = view.pictures(self.sees_all);
        if let Some((picture, note)) = pictures.last_mut().zip(note) {
            picture.says = format!("[Glide] {note} {}", picture.says.trim_start_matches("[Glide] ")).trim_end().to_string();
        }
        self.send(LiveClientInput::Pictures(pictures));
        let new = view.new.clone();
        self.sees(view);
        if self.doing.is_some() {
            for screen in new {
                if !self.must_look.contains(&screen) {
                    self.must_look.push(screen);
                }
            }
        }
    }

    /// The AI gets what is new in this. In its next turn, that is what it points in.
    fn sees(&mut self, view: View) {
        /// As much as a picture and the words around it, 2,300 tokens where a second of sound is 32.
        const A_PICTURE: usize = 2_300_000;
        self.must_look.retain(|screen| !view.new.contains(screen));
        self.since.values_mut().for_each(|since| *since += A_PICTURE * view.new.len());
        self.since.extend(view.new.iter().map(|screen| (*screen, 0)));
        self.remember(view);
    }

    /// Nobody knows which of the pictures Google has got, so the next ones are all new to it.
    pub fn forget_pictures(&mut self) {
        self.pictures.clear();
    }

    /// The place that the AI has been told about, if it still knows.
    pub fn held(&self, now: Instant) -> Option<Held> {
        self.held.as_ref().filter(|(_, at)| now.duration_since(*at) <= Doubt::LASTS).map(|(held, _)| held.clone())
    }

    /// What was done has changed what is where.
    pub fn hold(&mut self, outcome: &Outcome) {
        if !outcome.done.is_empty() {
            self.held = None;
        }
        if let Some(held) = &outcome.held {
            self.held = Some((held.clone(), Instant::now()));
        }
    }

    /// The enlarged picture that a call may be about. It isn't if the AI had got all of the
    /// screen again when it planned that.
    pub fn doubt_about(&mut self, call: &Call) -> Option<&mut Doubt> {
        if self.doubt.as_ref().is_some_and(|doubt| call.seen.as_ref().is_some_and(|(at, _)| *at > doubt.at)) {
            self.doubt = None;
        }
        self.doubt.as_mut()
    }

    fn remember(&mut self, view: View) {
        /// Someone may talk while the AI writes a letter.
        const KEPT: usize = 6;
        if self.pictures.len() == KEPT {
            self.pictures.pop_front();
        }
        self.pictures.push_back((Instant::now(), view));
    }

    /// What there is in this look that Google hasn't seen. On the screens in `touched`, a single
    /// pixel is enough. Where there is nothing new, the last picture is as good as this one, also
    /// about which window is in use.
    pub fn news(&mut self, mut view: View, touched: &[usize]) -> View {
        /// Google drops the oldest part of a long conversation. After five minutes of sound, or as much
        /// of anything else, it may not have the picture any more.
        const DROPPED: usize = 5 * 60 * 32_000;
        let Some((_, last)) = self.pictures.back() else { return view };
        let mut other_windows = false;
        let mut new = Vec::new();
        for shown in &mut view.screens {
            let screen = shown.seen.screen;
            let same = |last: &&Shown| if touched.contains(&screen) { last.seen.is_identical(&shown.seen) } else { last.seen.same(&shown.seen) };
            // It has to know where the person works now, and gets to see that once more.
            let moved = screen == view.in_use && last.in_use != view.in_use;
            let dropped = self.since.get(&screen).is_some_and(|since| *since > DROPPED);
            let Some(last) = last.on(screen).filter(|_| !moved && !dropped && !self.must_look.contains(&screen)).filter(same) else {
                new.push(screen);
                continue;
            };
            let windows = shown.seen.windows;
            // What the AI points in is still the picture that it got.
            *shown = last.clone();
            if shown.seen.windows != windows {
                other_windows = true;
                Arc::make_mut(&mut shown.seen).windows = windows;
            }
        }
        view.new = new;
        if self.sees_all && view.mons == last.mons {
            // Nobody has looked at the others now, so the AI still has them as they were.
            let others: Vec<Shown> = last.screens.iter().filter(|shown| view.on(shown.seen.screen).is_none()).cloned().collect();
            view.screens.splice(..0, others);
        }
        if other_windows && !view.is_news() {
            // What the AI is writing now was planned for the windows before.
            self.remember(view.clone());
        }
        view
    }

    /// The screen that it looks at, or the one in use if it sees them all.
    pub fn looks_at(&self) -> Option<usize> {
        self.pictures.back().map(|(_, view)| view.in_use)
    }

    /// Whether another screen than this one looks different than when Google got it last.
    pub fn changed_beside(&self, view: &View, used: Option<usize>) -> bool {
        let Some((_, last)) = self.pictures.back() else { return false };
        let differs = |now: &Shown| last.on(now.seen.screen).is_some_and(|last| !last.seen.same(&now.seen));
        view.screens.iter().any(|now| Some(now.seen.screen) != used && differs(now))
    }

    /// Show this screen again, also when it looks the same. What the AI is writing now was still
    /// planned from the old pictures.
    pub fn must_look_at(&mut self, screen: usize) {
        if !self.must_look.contains(&screen) {
            self.must_look.push(screen);
        }
    }

    /// Whether the AI may need a new picture for what someone has been saying since `began`.
    /// It only looks at the screen when it gets something to do, and Google takes as much for a
    /// picture as for half a minute of sound. So one goes when they begin, and then now and then.
    pub fn may_need_a_picture(&self, began: Instant) -> bool {
        const NOW_AND_THEN: Duration = Duration::from_secs(4);
        self.pictures.back().is_none_or(|(at, _)| *at < began || at.elapsed() >= NOW_AND_THEN)
    }

    /// The picture that something asked for at `now` was planned from. `spoke` is when the
    /// person last stopped talking, and Google notices that a moment later. A long text takes a
    /// while to write, and what has come up since the AI got its turn isn't in what it asks for.
    /// But a window that Glide opened while they still talked (`early`) is what they asked for,
    /// if the AI can have seen it. Comes with when it was sent.
    pub fn saw(&self, now: Instant, spoke: Option<Instant>, early: Option<u64>) -> Option<(Instant, View)> {
        const TO_THINK: Duration = Duration::from_millis(450);
        // The microphone needs 0.4 seconds to tell that they have stopped (`Talking::PAUSE`), and
        // the AI begins 0.45 after the last word.
        const TO_NOTICE: Duration = Duration::from_millis(50);
        let spoke = spoke.map(|at| at + TO_NOTICE);
        let before = |latest: Instant| self.pictures.iter().rev().find(|(at, _)| *at <= latest);
        let newest = now.checked_sub(TO_THINK).unwrap_or(now);
        let latest = self.got.max(spoke).map_or(newest, |turn| newest.min(turn));
        // It may have been in front on another screen before that, but nobody used it.
        let shows_it = |seen: &&(Instant, View)| early.is_some_and(|window| seen.1.on(seen.1.in_use).is_some_and(|shown| shown.seen.windows.in_front == window));
        // Once it has seen that window, a newer picture is news to it as any other.
        let planned = before(latest);
        let opened = before(newest).filter(shows_it).filter(|_| planned.filter(shows_it).is_none());
        opened.or(planned).or(self.pictures.front()).cloned()
    }

    /// What the AI hears when it asks for something after a stop.
    pub const SAID_STOP: &str = "The user said stop, so that is over. Do nothing more until they ask for something new, and don’t ask whether to go on.";

    /// The person has said stop with these words, or written them just now (`wrote`). All that they
    /// said until `times` is over, whatever the AI goes on with. But they can say what they want instead,
    /// and something that waits may be for that. Otherwise it gets a no (`is_told_of_the_stop`).
    pub fn stops(&mut self, words: &str, times: u64, wrote: Option<Instant>) {
        self.silenced = wrote.is_some() && self.in_its_turn;
        self.end_steps();
        self.person_spoke();
        self.memory.person(words);
        (self.request, self.begun) = (None, false);
        (self.doubt, self.held, self.told) = (None, None, None);
        self.rest = None;
        self.owed.clear();
        self.held_back.clear();
        self.waits_no_more();
        self.stop_gen += 1;
        let gen = self.stop_gen;
        self.send(LiveClientInput::Forget { sound: wrote.is_some(), gen });
        (self.on_their_way, self.arrived) = (0, None);
        self.left.clear();
        // What it asked for before it could know doesn't count as going on all the same.
        self.stopped = Some(Stopped { times, wrote, again: 0, told: Instant::now() });
    }

    /// They want something new, so the AI may go on. Returns whether they had said stop.
    pub fn is_asked_for_more(&mut self) -> bool {
        self.stopped.take().is_some()
    }

    /// Whether words that come now were said before they wrote “stopp”. `times` is `Voice::has_words_for`.
    pub fn is_from_before_the_stop(&self, times: u64, now: Instant) -> bool {
        /// Google needs a second, or two on a slow line.
        const MAY_TAKE: Duration = Duration::from_secs(3);
        self.stopped.is_some_and(|stopped| times <= stopped.times && stopped.wrote.is_some_and(|at| now - at < MAY_TAKE))
    }

    /// Nobody has asked for anything since they said stop.
    pub fn is_stopped(&self) -> bool {
        self.stopped.is_some()
    }

    /// Whether a call is about what they have said stop to. `heard` is `Voice::heard` when it came.
    pub fn was_stopped_before(&self, heard: u64) -> bool {
        self.stopped.is_some_and(|stopped| heard <= stopped.times)
    }

    /// Tell the AI that, instead of doing what it asked for at `came`. Returns whether that is any use:
    /// one that goes on all the same would do so for ever.
    pub fn is_told_of_the_stop(&mut self, id: String, came: Instant) -> bool {
        const MOST: u32 = 3;
        self.answer(id, format!("Nothing was done. {}", Self::SAID_STOP));
        self.waits_no_more();
        let Some(stopped) = &mut self.stopped else { return true };
        // Several that come together are only once. Only advance `told` when counting a new attempt.
        if came > stopped.told + LastSteps::TO_READ {
            stopped.again += 1;
            stopped.told = came;
        }
        stopped.again < MOST
    }

    /// A new connection knows of it, too.
    pub fn was_stopped_in(&mut self, old: &Live) {
        self.stopped = old.stopped;
    }

    /// The person said or wrote something new.
    pub fn person_spoke(&mut self) {
        self.rounds = 0;
        self.brought_on.clear();
        self.to_open = None;
        (self.nudged, self.cut_off) = (false, false);
        self.used = Instant::now();
    }

    /// The words that led to the steps that are being done come after them. The rounds before
    /// those steps were for something else.
    pub fn begins_with_these_steps(&mut self) {
        self.rounds = (usize::from(self.doing.is_some()) + self.waiting.len()).min(self.rounds);
        self.nudged = false;
    }

    /// The microphone is off, and what was asked for aloud goes on as if it had been written.
    /// Returns whether the AI is at something.
    pub fn goes_on_in_writing(&mut self) -> bool {
        // When they write something, the AI may still be at what they said.
        (self.typed, self.wrote, self.used) = (true, true, Instant::now());
        self.sound_ends();
        // As long as nothing is done because of it, the last thing they said may be for someone
        // else in the room.
        let at_a_task = self.rounds > 0 && (!self.replied || self.in_its_turn);
        if self.request.is_none() && !self.is_stopped() && (at_a_task || !self.is_idle()) {
            self.request = self.memory.last_request().map(str::to_string);
        }
        self.request.is_some()
    }

    pub fn sound_ends(&mut self) {
        self.send(LiveClientInput::SoundEnds);
    }

    /// They said it aloud, and the AI hasn't asked for anything because of it yet.
    pub fn waits_for_an_answer(&mut self) {
        self.unanswered = Some(Instant::now());
    }

    /// What the person wrote, with what is new on the screens.
    pub fn write(&mut self, words: &str, view: Option<View>) {
        // When someone talks, there is always something that the AI may still be at.
        self.changed = std::mem::replace(&mut self.wrote, true) || !self.typed;
        let pictures = self.gets(view);
        self.say(words, pictures);
    }

    /// The pictures for Google of what is new, which the AI has seen from now on.
    fn gets(&mut self, view: Option<View>) -> Vec<Picture> {
        let Some(view) = view.filter(View::is_news) else { return Vec::new() };
        let pictures = view.pictures(self.sees_all);
        self.sees(view);
        pictures
    }

    /// Tell the AI this with the next thing. The picture shows it what is older.
    pub fn owe(&mut self, what: String) {
        const MOST: usize = 4;
        if self.owed.len() == MOST {
            self.owed.remove(0);
        }
        self.owed.push(what);
    }

    /// Something was done, so another sound may cut it off once more.
    pub fn got_on(&mut self) {
        (self.nudged, self.begun) = (false, true);
    }

    /// Glide itself is about to ask the AI to go on, and it may well want to do the last steps
    /// once more then. So they still count as just done, if they were for the same request.
    /// `times` is `Voice::times`.
    pub fn is_asked_to_go_on(&mut self, times: u64) {
        if self.request.is_some() || self.rounds > 0 {
            self.last.still_count(times, Instant::now());
        }
    }

    pub fn takes_over_debts(&mut self, old: &mut Live) {
        self.owed = std::mem::take(&mut old.owed);
    }

    /// Words from Glide itself, which change nothing about what the person wants.
    pub fn tell(&mut self, words: &str) {
        self.say(words, Vec::new());
    }

    fn say(&mut self, words: &str, pictures: Vec<Picture>) {
        let words = match std::mem::take(&mut self.owed).join(" ") {
            done if done.is_empty() => words.to_string(),
            done => format!("({done})\n{words}"),
        };
        (self.on_their_way, self.arrived) = (self.on_their_way + 1, None);
        self.left.push_back(Instant::now());
        self.waits();
        self.send(LiveClientInput::Text { words, pictures });
    }

    /// From now on, something is to come from the AI.
    fn waits(&mut self) {
        (self.replied, self.silent_since, self.waits_since, self.said_all) = (false, None, None, false);
    }

    /// Google has got words or an answer, with the picture that came with them.
    pub fn has_arrived(&mut self, words: usize, now: Instant, gen: u64) {
        if gen < self.stop_gen {
            return;
        }
        self.on_their_way = self.on_their_way.saturating_sub(words);
        if words > 0 {
            // Whatever it has said up to now was about something before them.
            (self.arrived, self.replied, self.silenced) = (Some(now), false, false);
        }
        self.got = self.left.pop_front().or(Some(now));
        if !self.replied {
            // A turn that ended before this was about something older.
            (self.waits_since, self.silent_since) = (Some(now), None);
        }
    }

    /// Tell the AI what came of a call.
    pub fn answer(&mut self, id: String, result: String) {
        self.answer_and_show(id, result, None, None);
    }

    /// The same, with what is new on the screens and an enlarged part of one of them.
    pub fn answer_and_show(&mut self, id: String, result: String, view: Option<View>, part: Option<(usize, String)>) {
        let whole = self.gets(view);
        // Places are never counted in the enlarged part here.
        if let Some((screen, _)) = &part {
            self.must_look_at(*screen);
        }
        let says = |screen: usize| if self.sees_all { format!("[Glide] An enlarged part of screen {}:", screen + 1) } else { String::new() };
        let part = part.map(|(screen, jpeg)| Picture { screen, says: says(screen), jpeg });
        self.left.push_back(Instant::now());
        self.waits();
        let result = match std::mem::take(&mut self.owed).join(" ") {
            done if done.is_empty() => result,
            done => format!("{done} {result}"),
        };
        self.send(LiveClientInput::ToolResponse { id, result, whole, part });
        self.used = Instant::now();
    }

    /// Whether the AI can have read the last words from the person, and what comes from it now
    /// may be about them.
    fn has_read(&self, now: Instant) -> bool {
        self.on_their_way == 0 && self.arrived.is_none_or(|at| now >= at + Self::TO_READ)
    }

    /// Whether a call was made before Google can have read what the person just wrote.
    pub fn is_for_old_words(&self, came: Instant) -> bool {
        self.changed && !self.has_read(came)
    }

    /// An AI that is told to send the same click again may well send the very same numbers. It has got all
    /// of the screen since then, but they are still for the enlarged picture that it read them in.
    pub fn meant_before(&self, steps: &mut [Step]) -> Look {
        let Some(new) = steps.first_mut().filter(|new| clicks(&new.action)) else { return Look::Far };
        let same = |new: Option<f64>, old: Option<f64>| new.zip(old).is_some_and(|(new, old)| (new - old).abs() <= 1.0);
        let plain = |s: &Step| words_of(s).map(without_its_kind);
        let is_it = |asked: &Step| asked.screen == new.screen && plain(asked) == plain(new) && same(new.x, asked.x) && same(new.y, asked.y);
        let Some((held, _)) = self.held_back.iter().rev().find(|(_, asked)| is_it(asked)) else { return Look::Far };
        (new.x, new.y) = (held.step.x, held.step.y);
        held.look
    }

    /// Whether a call was made before the AI can have read what came of the last steps.
    pub fn came_too_soon(&self, came: Instant) -> bool {
        self.told.as_ref().is_some_and(|(told, _)| came < *told + LastSteps::TO_READ)
    }

    /// Why a call that came too soon isn't for what there is now.
    pub fn is_for_what_went_wrong(&self, call: &Call) -> Option<&'static str> {
        let (_, wrong) = self.told.as_ref().filter(|_| self.came_too_soon(call.came))?;
        // A click that wasn't done on one screen says nothing about another. And for one that is to be clicked in an
        // enlarged picture, the AI hears about that.
        let is_elsewhere = |screen: Option<i32>| call.steps.first().and_then(|s| s.screen).zip(screen).is_some_and(|(new, old)| new != old);
        let is_enlarged = self.doubt.as_ref().is_some_and(|doubt| doubt.area.is_some());
        let hears_that = is_enlarged && call.steps.iter().find(|s| s.action != "wait").is_some_and(|s| clicks(&s.action));
        wrong.iter().find_map(|wrong| match wrong {
            Wrong::Refused => Some("the steps before it weren’t done"),
            Wrong::NotOpened => Some("the app wasn’t opened"),
            Wrong::NotCopied if call.steps.iter().any(may_paste) => Some("nothing was copied"),
            Wrong::NotClicked(screen) if !is_elsewhere(*screen) && !hears_that => Some("the click before it wasn’t done"),
            Wrong::InVain => Some("the wait before it didn’t end with what you waited for"),
            _ => None,
        })
    }

    /// The AI says something or asks for steps.
    pub fn replies(&mut self) {
        let now = Instant::now();
        (self.replied, self.silent_since, self.waits_since) = (self.has_read(now), None, Some(now));
        (self.unanswered, self.cut_off) = (None, false);
        (self.heard, self.in_its_turn, self.said_all) = (Some(now), true, false);
    }

    /// Some of what it says has come in writing. The last words may come after all of the sound.
    pub fn writes(&mut self) {
        let all = self.said_all;
        self.replies();
        if all {
            self.has_said_all();
        }
    }

    /// It has said all of its answer. Its turn is only over when that would have been heard to
    /// the end, so nobody waits for that.
    pub fn has_said_all(&mut self) {
        if self.replied {
            (self.waits_since, self.in_its_turn, self.said_all) = (None, false, true);
        }
    }

    /// Its answer was cut off, so there may be another one on its way.
    pub fn was_interrupted(&mut self) {
        self.waits();
        (self.cut_off, self.in_its_turn) = (true, false);
        // Words that are on their way count from when they arrive.
        self.waits_since = (self.on_their_way == 0).then(Instant::now);
    }

    /// The AI has ended its turn. Returns whether it's done with the request.
    pub fn turn_over(&mut self, now: Instant) -> bool {
        (self.in_its_turn, self.said_all) = (false, false);
        if !self.has_read(now) {
            // That was about something before the last words.
            self.replied = false;
            return false;
        }
        let done = self.replied && self.is_idle();
        if done {
            self.waits_no_more();
        } else {
            self.silent_since = Some(now);
        }
        done
    }

    /// Nothing more is to come from the AI, as far as anyone knows.
    pub fn waits_no_more(&mut self) {
        (self.replied, self.silent_since, self.waits_since) = (true, None, None);
        (self.unanswered, self.cut_off, self.in_its_turn) = (None, false, false);
    }

    /// What the AI is at, to give it back to the person.
    pub fn take_request(&mut self) -> Option<String> {
        let said = self.memory.last_request().filter(|_| self.rounds > 0).map(str::to_string);
        self.request.take().or(said)
    }

    /// Whether the AI ended its turn a while ago and nothing more has come.
    pub fn fell_silent(&self, now: Instant) -> bool {
        self.is_idle() && self.silent_since.is_some_and(|at| now - at > Self::SILENT)
    }

    /// Whether something was to come from Google, and nothing has for a long time. `sound` is
    /// `Voice::only_a_sound`.
    pub fn hears_nothing(&self, now: Instant, sound: Option<Instant>) -> bool {
        let at_work = self.request.is_some() || self.rounds > 0;
        let for_too_long = |since: Instant| match sound.filter(|ended| *ended > since) {
            Some(ended) => now > (ended + Self::NOTHING_AFTER_A_SOUND).min(since + Self::NOTHING),
            None => now - since > Self::NOTHING,
        };
        at_work && self.is_idle() && self.waits_since.is_some_and(for_too_long)
    }

    fn is_idle(&self) -> bool {
        self.doing.is_none() && self.waiting.is_empty()
    }

    /// Get the AI to go on when nothing comes. Returns whether that was worth a try, and
    /// it is only once for each thing that is asked for, as long as nothing is done. `dropped`
    /// when not even the end of its turn has come, and `times` is `Voice::times`.
    pub fn nudge(&mut self, dropped: bool, times: u64) -> bool {
        let words = match self.rounds {
            _ if self.nudged => return false,
            // Google had begun to answer, so what was said before the sound was for Glide.
            _ if self.cut_off && (self.rounds > 0 || self.unanswered.is_some()) => "That was only a sound. Go on with what you were doing.",
            // What was said aloud may have been for someone else. And an AI that ends its turn
            // without a word after some steps has nothing to add.
            _ if self.request.is_none() && (self.typed || self.rounds == 0 || !dropped) => return false,
            // Someone may have said something since the steps, and then the rounds begin anew.
            0 if !self.begun => "Nothing has happened yet. Do what I asked, or say why you can’t.",
            _ => "Go on with what I asked, or say what came of it.",
        };
        (self.nudged, self.changed) = (true, false);
        self.is_asked_to_go_on(times);
        self.tell(words);
        true
    }

    /// What the AI asked for had been scrolled already.
    pub fn is_scrolled_already(&mut self, down: bool, heard: u64) {
        self.counted_off = Some((down, heard, Instant::now()));
    }

    /// What the AI hears when it wants the same scroll once more right after that. If it still does then, it gets it.
    pub fn scrolls_once_more(&mut self, steps: &[Step], heard: u64) -> Option<String> {
        const SOON: Duration = Duration::from_secs(4);
        let (down, before, at) = self.counted_off.take()?;
        let [step] = steps else { return None };
        let same = step.action == "scroll" && crate::steps::words_of(step).is_none() && (step.dy.unwrap_or(600.0) > 0.0) == down;
        let way = if down { "down" } else { "up" };
        (same && heard <= before && at.elapsed() < SOON).then(|| {
            format!("Nothing was done: it has been scrolled {way} once already, and that is all that the user asked for. Say in a few words that it’s done.")
        })
    }

    /// The AI has ended its turn and only talked, although Glide has done no more than the first part of what they said.
    /// Get it to do the rest, once. Not if it has asked them something.
    pub fn asks_for_the_rest(&mut self) -> bool {
        let Some(rest) = self.rest.take().filter(|_| !self.memory.ai_asked()) else { return false };
        self.tell(&format!("“{rest}” isn’t done yet: Glide has only done what I said before that. Do it now, or say why you can’t."));
        true
    }

    /// The AI has heard something that it hasn't answered. After a stop, nobody waits for that.
    pub fn owes_an_answer(&self) -> bool {
        !self.is_stopped() && (!self.replied || self.unanswered.is_some_and(|at| at.elapsed() < Self::SAID))
    }

    /// The AI had said or asked for something so lately then that it may go on by itself.
    pub fn is_between_turns(&self, then: Instant) -> bool {
        self.heard.is_some_and(|at| then.saturating_duration_since(at) < Duration::from_millis(2500))
    }

    /// The AI has got to know what came of some steps, and may ask for more in a turn of its own.
    pub fn may_go_on(&self) -> bool {
        self.rounds > 0 && self.used.elapsed() < Duration::from_secs(3)
    }

    /// The AI is in the middle of saying something.
    pub fn is_talking(&self) -> bool {
        self.in_its_turn && self.heard.is_some_and(|at| at.elapsed() < Duration::from_secs(5))
    }

    /// Nothing is going on, so nobody notices a new connection.
    pub fn is_quiet(&self, now: Instant) -> bool {
        let just_spoke = self.heard.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(2));
        self.is_idle() && self.request.is_none() && !self.owes_an_answer() && !just_spoke && !self.may_go_on()
    }

    pub fn rests_too_long(&self) -> bool {
        self.typed && self.request.is_none() && self.used.elapsed() > Self::TYPED_REST
    }

    /// A conversation in writing that only rests may end instead.
    pub fn needs_a_sign_of_life(&self) -> bool {
        let rests = self.typed && self.request.is_none() && self.is_idle();
        !rests && self.sent.elapsed() > Self::KEEP_ALIVE
    }

    fn end_steps(&self) {
        if let Some(doing) = &self.doing {
            doing.over.store(true, Ordering::SeqCst);
        }
    }

    /// The person wants something else now. End the steps that are being done, and tell the AI
    /// that those that wait won't be.
    pub fn throw_away_steps(&mut self) {
        self.throw_away_steps_if(|_| true);
    }

    /// The same, but of those that wait only the ones that are older than what the person wants.
    pub fn throw_away_steps_if(&mut self, is_old: impl Fn(&Call) -> bool) {
        self.end_steps();
        let (old, new): (VecDeque<Call>, VecDeque<Call>) = std::mem::take(&mut self.waiting).into_iter().partition(is_old);
        for call in old {
            self.answer(call.id, "Not done: the user has said something new since. Go on from that.".into());
        }
        self.rounds = self.rounds.max(new.len());
        self.waiting = new;
    }

    /// Google has taken these calls back.
    ///
    /// Its documentation says that `gemini-live-1` never does that with a tool like Glide's. If
    /// it does while a question is up, someone may have answered that, and then the words decide.
    pub fn take_back(&mut self, ids: &[String], asking: bool) {
        self.waiting.retain(|call| !ids.contains(&call.id));
        if let Some(doing) = self.doing.as_mut().filter(|d| ids.contains(&d.id)) {
            if !asking {
                doing.over.store(true, Ordering::SeqCst);
            }
            doing.taken_back = true;
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Some(doing) = &self.doing {
            doing.over.store(true, Ordering::SeqCst);
        }
        let _ = self.tx.send(LiveClientInput::Stop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The words after an answer cut off the turn that the answer began. Google says so, and then
    /// that it has got them. The AI needs more than five seconds to write a letter.
    #[test]
    fn an_ai_that_writes_for_long_after_some_steps_is_let_be() {
        let (mut live, _sent) = a_conversation();
        live.rounds = 1;
        live.answer("a".into(), "Pressed Ctrl + N.".into());
        live.was_interrupted();
        let now = Instant::now();
        assert!(!live.turn_over(now));
        live.has_arrived(0, now, 0);
        assert!(!live.fell_silent(now + Duration::from_secs(8)), "it would be told to go on, and begin all over again");
        assert!(live.hears_nothing(now + Duration::from_secs(26), None), "but not for ever");
    }

    /// Google drops the oldest part of a conversation at 40,000 tokens. After half an hour of
    /// sound it no longer has the picture.
    #[test]
    fn a_picture_that_google_has_dropped_is_shown_again() {
        let (mut live, _sent) = a_conversation();
        live.typed = false;
        let view = a_look(&[9]);
        live.show(view.clone(), None);
        assert!(!live.news(view.clone(), &[]).is_news());
        for _ in 0..30 * 60 * 50 {
            live.hear(vec![0; 640]);
        }
        assert!(live.news(view.clone(), &[]).is_news(), "the AI has no picture at all");
        live.show(view.clone(), None);
        assert!(!live.news(view, &[]).is_news());
    }

    /// Only what has changed costs anything. But Google drops the oldest part of a long task, and then
    /// the AI wouldn't know what is on the screen where nothing happens.
    #[test]
    fn a_screen_where_nothing_happens_is_shown_now_and_then() {
        let (mut live, _sent) = a_conversation();
        live.sees_all = true;
        let mut shown = Vec::new();
        for shade in 0..14 {
            let news = live.news(a_look(&[10 * shade, 200]), &[0]);
            shown.push(news.new.clone());
            live.answer_and_show("a".into(), "Clicked.".into(), Some(news), None);
        }
        assert_eq!(shown[0], [0, 1]);
        let again: Vec<usize> = (1..14).filter(|n| shown[*n].contains(&1)).collect();
        assert!(shown.iter().all(|new| new.contains(&0)) && again.len() == 2 && again[0] > 3, "{shown:?}");
    }

    /// A little generator of numbers, so that a round can be played again.
    struct Dice(u64);

    impl Dice {
        fn throw(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    /// What a made-up Google knows: the last picture of each screen that it can have looked at, and where they work.
    #[derive(Default)]
    struct Knows {
        pictures: BTreeMap<usize, String>,
        /// Pictures that came during the steps, which it looks at too late.
        late: Vec<usize>,
        in_use: Option<usize>,
        /// The last picture was only an enlarged part of this screen.
        part: Option<usize>,
    }

    /// Whatever happens, the AI has a picture of every screen as it is when its turn begins, and knows where they work. And what
    /// Glide thinks that it has seen is just that.
    #[test]
    fn the_ai_knows_how_every_screen_looks_whatever_happens() {
        use glide_core::imgcodec::DecodedRgb;
        for round in 1..=400u64 {
            let mut dice = Dice(round * 7919);
            let (mut live, mut sent) = a_conversation();
            live.sees_all = true;
            let count = 2 + dice.throw(2);
            let mut shades: Vec<u8> = (0..count).map(|n| 20 * n as u8).collect();
            let (mut in_use, mut knows, mut doing) = (0, Knows::default(), false);
            let mut done = Vec::new();
            for turn in 0..60 {
                let look = |shades: &[u8], in_use: usize| -> View {
                    let shown = |(screen, shade): (usize, &u8)| Shown {
                        seen: Arc::new(Seen { screen, windows: Default::default(), picture: DecodedRgb { width: 20, height: 20, rgb: vec![*shade; 1200] } }),
                        jpeg: format!("{screen}:{shade}"),
                    };
                    let mut screens: Vec<Shown> = shades.iter().enumerate().map(shown).collect();
                    let last = screens.remove(in_use);
                    screens.push(last);
                    View { in_use, mons: vec![crate::made_up::SCREENS[0]; screens.len()], new: (0..screens.len()).collect(), screens }
                };
                let act = dice.throw(10);
                done.push(act);
                let mut turn_begins = false;
                match act {
                    0 | 1 => shades[dice.throw(count)] = dice.throw(12) as u8 * 20,
                    2 => in_use = dice.throw(count),
                    3 => live.hear(vec![0; 32_000 * 60]),
                    4 if !doing => {
                        live.doing = Some(Doing { id: "a".into(), asked: vec![], came: Instant::now(), heard: Default::default(), over: Default::default(), taken_back: false, they_chose_a_screen: false, to_open: None });
                        doing = true;
                    }
                    // The same as `on_look`, for news or to show it anyway.
                    5 | 6 => {
                        if act == 6 {
                            live.must_look_at(in_use);
                        }
                        if act == 6 || !doing {
                            let news = live.news(look(&shades, in_use), &[]);
                            if news.is_news() {
                                live.show(news, None);
                            }
                        }
                    }
                    7 if doing => {
                        // The same as `on_done`, now and then with an enlarged part.
                        live.doing = None;
                        doing = false;
                        let touched = [dice.throw(count)];
                        let part = (dice.throw(3) == 0).then(|| (dice.throw(count), "part".to_string()));
                        let news = live.news(look(&shades, in_use), &touched);
                        live.answer_and_show("a".into(), "Done.".into(), Some(news), part);
                        turn_begins = true;
                    }
                    // A sign of life, when nobody has said anything for a minute.
                    9 => {
                        live.must_look_at(in_use);
                        let news = live.news(look(&shades, in_use).only(in_use).unwrap(), &[]);
                        assert_eq!(news.new, [in_use]);
                        live.show(news, None);
                    }
                    8 if !doing => {
                        let news = live.news(look(&shades, in_use), &[]);
                        live.write("vad är det här?", Some(news));
                        turn_begins = true;
                    }
                    _ => {}
                }
                while let Ok(input) = sent.try_recv() {
                    let (pictures, part) = match input {
                        LiveClientInput::Pictures(pictures) | LiveClientInput::Text { pictures, .. } => (pictures, None),
                        LiveClientInput::ToolResponse { whole, part, .. } => (whole, part),
                        _ => continue,
                    };
                    for picture in pictures {
                        assert!(picture.says.contains(&format!("Screen {} of {count}", picture.screen + 1)));
                        if picture.says.contains("works now") {
                            knows.in_use = Some(picture.screen);
                        }
                        if doing { knows.late.push(picture.screen) } else { knows.late.retain(|late| *late != picture.screen) }
                        knows.part.take_if(|part| *part == picture.screen);
                        knows.pictures.insert(picture.screen, picture.jpeg);
                    }
                    knows.part = part.map(|part| part.screen).or(knows.part);
                }
                if turn_begins {
                    let now: Vec<String> = shades.iter().enumerate().map(|(screen, shade)| format!("{screen}:{shade}")).collect();
                    let has: Vec<String> = knows.pictures.values().cloned().collect();
                    assert_eq!((has, knows.in_use), (now, Some(in_use)), "round {round}, turn {turn}: {done:?}");
                    assert!(knows.late.is_empty(), "round {round}, turn {turn}: it never looked at {:?} {done:?}", knows.late);
                    let (_, seen) = live.saw(Instant::now() + Duration::from_secs(2), None, None).unwrap();
                    let saw: BTreeMap<usize, String> = seen.screens.iter().map(|shown| (shown.seen.screen, shown.jpeg.clone())).collect();
                    assert_eq!((saw, seen.in_use), (knows.pictures.clone(), in_use), "round {round}, turn {turn}: {done:?}");
                }
            }
        }
    }

    /// They go to the other screen, where nothing has changed. The AI has to know that all the same.
    #[test]
    fn the_ai_gets_to_know_which_screen_they_work_on() {
        let (mut live, mut sent) = a_conversation();
        live.sees_all = true;
        let mut says = |live: &mut Live, in_use: usize| {
            let news = live.news(View { in_use, ..a_look(&[9, 200]) }, &[]);
            live.write("vad är det här?", Some(news));
            let Some(LiveClientInput::Text { pictures, .. }) = sent.try_recv().ok() else { panic!() };
            pictures.into_iter().map(|picture| picture.says).collect::<Vec<_>>()
        };
        assert_eq!(says(&mut live, 1), ["[Glide] Screen 1 of 2:", "[Glide] Screen 2 of 2, where the user works now:"]);
        assert!(says(&mut live, 1).is_empty());
        assert_eq!(says(&mut live, 0), ["[Glide] Screen 1 of 2, where the user works now:"]);
        assert!(says(&mut live, 0).is_empty());
        // Something is new only on the other one, and what they ask is still about this one.
        live.must_look_at(1);
        assert_eq!(says(&mut live, 0), ["[Glide] Screen 2 of 2. The user still works on screen 1, which looks as before:"]);
        // What it has seen is all of it, also what wasn't sent again.
        let (_, seen) = live.saw(Instant::now() + Duration::from_secs(1), None, None).unwrap();
        assert_eq!((seen.in_use, seen.screens.len()), (0, 2));
        // With one screen at a time, there is nothing to tell apart.
        live.sees_all = false;
        assert_eq!(says(&mut live, 1), [""]);
    }

    /// A picture from during the steps isn't seen before they are done, and then something may
    /// have changed since the AI last had its turn.
    #[test]
    fn a_picture_from_during_the_steps_isnt_taken_for_seen() {
        let (mut live, _sent) = a_conversation();
        let doing = Doing {
            id: "a".into(), asked: vec![step("press")], came: Instant::now(), heard: Default::default(), over: Default::default(), taken_back: false, they_chose_a_screen: false, to_open: None,
        };
        live.doing = Some(doing);
        let view = a_look(&[9]);
        live.show(view.clone(), None);
        live.doing = None;
        let news = live.news(view.clone(), &[]);
        assert!(news.is_news());
        live.answer_and_show("a".into(), "Pressed F5.".into(), Some(news), None);
        assert!(!live.news(view, &[0]).is_news());
    }

    /// Someone wrote and got an answer, and goes on with something else.
    #[test]
    fn a_conversation_that_only_rests_needs_no_sign_of_life() {
        let (mut live, _sent) = a_conversation();
        live.request = None;
        let long_ago = Instant::now().checked_sub(Duration::from_secs(61)).unwrap();
        live.sent = long_ago;
        assert!(!live.needs_a_sign_of_life());
        live.request = Some("wait for the report".into());
        assert!(live.needs_a_sign_of_life());
        (live.request, live.typed) = (None, false);
        assert!(live.needs_a_sign_of_life(), "someone who listens has nothing else that says that Glide is there");
    }

    /// Someone turns off the microphone, maybe because somebody else has come into the room.
    #[test]
    fn only_what_is_being_done_goes_on_without_the_microphone() {
        let (mut live, mut sent) = a_conversation();
        live.memory.person("Fyll i formuläret");
        (live.typed, live.request, live.rounds) = (false, None, 1);
        live.answer("a".into(), "Clicked “Namn”.".into());
        assert!(live.goes_on_in_writing() && live.typed);
        assert_eq!(live.request.as_deref(), Some("Fyll i formuläret"));
        assert!(matches!(std::iter::from_fn(|| sent.try_recv().ok()).last(), Some(LiveClientInput::SoundEnds)));
        // This time the AI is done, and the last thing was for somebody else.
        (live.typed, live.request) = (false, None);
        live.waits_no_more();
        live.person_spoke();
        live.memory.person("Hej Johan, kom in!");
        live.waits_for_an_answer();
        assert!(!live.goes_on_in_writing() && live.request.is_none());
    }

    /// A look at so many screens, each in one shade. The first one is in use.
    fn a_look(shades: &[u8]) -> View {
        use glide_core::imgcodec::DecodedRgb;
        let shown = |(screen, shade): (usize, &u8)| {
            let picture = DecodedRgb { width: 20, height: 20, rgb: vec![*shade; 1200] };
            Shown { seen: Arc::new(Seen { screen, windows: Default::default(), picture }), jpeg: "x".into() }
        };
        let screens: Vec<Shown> = shades.iter().enumerate().map(shown).collect();
        let mon = |index: usize| MonitorRect { index, x: 1920 * index as i32, ..crate::made_up::SCREENS[1] };
        View { in_use: 0, mons: (0..screens.len()).map(mon).collect(), new: (0..screens.len()).collect(), screens }
    }

    fn step(action: &str) -> Step {
        Step { action: action.into(), x: Some(1.0), y: Some(1.0), ..Default::default() }
    }

    fn a_conversation() -> (Live, mpsc::UnboundedReceiver<LiveClientInput>) {
        let (tx, sent) = mpsc::unbounded_channel();
        let now = Instant::now();
        let live = Live {
            tx,
            typed: true,
            sees_all: false,
            request: Some("skriv ett mejl".into()),
            rounds: 0,
            begun: false,
            used: now,
            was_ready: true,
            pictures: VecDeque::new(),
            must_look: Vec::new(),
            since: BTreeMap::new(),
            sound: VecDeque::new(),
            sent: now,
            text: LiveText::default(),
            last: LastSteps::default(),
            doing: None,
            waiting: VecDeque::new(),
            doubt: None,
            held: None,
            brought_on: Vec::new(),
            to_open: None,
            told_of: Vec::new(),
            told: None,
            held_back: Vec::new(),
            stopped: None,
            silenced: false,
            memory: Memory::default(),
            owed: Vec::new(),
            rest: None,
            counted_off: None,
            wrote: false,
            changed: false,
            on_their_way: 0,
            arrived: None,
            stop_gen: 0,
            got: None,
            left: VecDeque::new(),
            replied: true,
            heard: None,
            in_its_turn: false,
            said_all: false,
            waits_since: None,
            unanswered: None,
            cut_off: false,
            silent_since: None,
            nudged: false,
        };
        (live, sent)
    }

    /// An AI that sees nothing happen could go on for ever.
    #[test]
    fn a_click_that_leads_to_nothing_is_tried_only_twice() {
        let click = |target: &str, y: f64| Step { target: Some(target.into()), x: Some(300.0), y: Some(y), ..step("click") };
        let next = || [click("Nästa", 100.0)];
        let nothing = Some(Effect::Nothing);
        let mut last = LastSteps::default();
        last.count(&next(), nothing, 1);
        assert!(last.is_in_vain(&next(), 1).is_none());
        last.count(&[step("wait")], nothing, 1);
        last.count(&[click("Nästa", 104.0)], nothing, 1);
        assert!(last.is_in_vain(&next(), 1).is_some_and(|why| why.contains("2 times")));
        assert!(last.is_in_vain(&[click("Klar", 100.0)], 1).is_none() && last.is_in_vain(&[click("Nästa", 400.0)], 1).is_none());
        // What comes after it makes it something else, and so does a word from the person.
        assert!(last.is_in_vain(&[click("Nästa", 100.0), step("type")], 1).is_none());
        assert!(last.is_in_vain(&next(), 2).is_none());
        last.count(&next(), nothing, 2);
        assert!(last.is_in_vain(&next(), 2).is_none(), "the first one since they said something");
        // Something else may be there now.
        for (step, effect) in [(step("scroll"), Some(Effect::Something)), (step("press"), None), (click("Klar", 100.0), nothing)] {
            (0..2).for_each(|_| last.count(&next(), nothing, 2));
            assert!(last.is_in_vain(&next(), 2).is_some());
            last.count(&[step], effect, 2);
            assert!(last.is_in_vain(&next(), 2).is_none());
        }
        (0..2).for_each(|_| last.count(&next(), nothing, 2));
        last.is_for_an_earlier_request();
        assert!(last.is_in_vain(&next(), 2).is_none());
        // One that sends something is never done twice, whatever comes of it.
        let sends = Step { effect: Some("send".into()), ..click("Skicka", 100.0) };
        last.count(std::slice::from_ref(&sends), nothing, 2);
        assert!(last.in_vain.is_none());
    }

    #[test]
    fn a_live_ai_gets_the_same_steps_only_once() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let click = |target: &str, y: f64| Step { target: Some(target.into()), x: Some(300.0), y: Some(y), ..step("click") };
        let refuses = |last: &LastSteps, steps: &[Step], ms: u64| last.refuse(steps, 1, at(ms), at(ms)).is_some();
        let mut last = LastSteps::default();
        assert!(!refuses(&last, &[click("Nästa", 100.0)], 0));
        let keys = |keys: &str| Step { text: Some(keys.into()), ..step("press") };
        last.done(&[keys("tab")], None, 1, at(0));
        assert!(!refuses(&last, &[keys("tab")], 900), "to go on to the next box");
        for name in ["playpause", "MediaPlayPause", "Play/Pause"] {
            last.done(&[keys(name)], None, 1, at(0));
            assert!(refuses(&last, &[keys(name)], 900), "the music would start again: {name}");
        }
        // “Höj volymen med 30 procent” takes more than one call, and an AI that has read that the
        // first one is done may want just as much once more.
        let louder = |n: usize| vec![keys("volumeup"); n];
        last.done(&louder(8), Some(Effect::Something), 1, at(0));
        assert!(last.refuse(&louder(8), 1, at(900), at(900)).is_some_and(|why| !why.contains("one call")));
        assert!(!refuses(&last, &louder(8), 1500));
        last.done(&louder(5), None, 1, at(0));
        assert!(!refuses(&last, &louder(6), 900), "that is six more");
        last.done(&[click("Nästa", 100.0)], None, 1, at(0));
        assert!(refuses(&last, &[Step { x: None, y: None, ..click("Nästa", 0.0) }], 900));
        assert!(refuses(&last, &[click("Nästa", 104.0)], 900));
        assert!(!refuses(&last, &[click("Nästa", 104.0)], 4100), "long enough ago");
        assert!(!refuses(&last, &[click("Spara", 100.0)], 900));
        // The same words in another row.
        assert!(!refuses(&last, &[click("Nästa", 160.0)], 900));
        // Rows may be close to each other, and then what stands beside it tells.
        let beside = |name: &str, y: f64| Step { beside: Some(name.into()), ..click("Redigera", y) };
        last.done(&[beside("Karin Ek", 100.0)], None, 1, at(0));
        assert!(refuses(&last, &[beside("Karin Ek", 100.0)], 900));
        // It clicked in the wrong row, and now it says which one it means.
        last.done(&[click("Redigera", 100.0)], None, 1, at(0));
        assert!(!refuses(&last, &[beside("Karin Ek", 100.0)], 900));
        last.done(&[beside("Karin Ek", 100.0)], None, 1, at(0));
        assert!(refuses(&last, &[click("Redigera", 100.0)], 900), "it only left that out");
        assert!(!refuses(&last, &[beside("Omar Haddad", 116.0)], 900));
        last.done(&[click("Nästa", 100.0)], None, 1, at(0));
        // Several at once are meant.
        assert!(!refuses(&last, &[click("Nästa", 100.0), click("Nästa", 100.0)], 900));
        // The person has said something new. The words that led to the click, which
        // come right after it, don't count as that.
        assert!(last.refuse(&[click("Nästa", 100.0)], 2, at(900), at(900)).is_none());

        // A click without a place wasn't done. The same one with a place is new.
        let without = Step { x: None, y: None, ..click("Skicka", 0.0) };
        last.done(&[without], None, 1, at(0));
        assert!(!refuses(&last, &[click("Skicka", 500.0)], 500));
        last.done(&[], None, 1, at(0));
        assert!(!refuses(&last, &[click("Skicka", 500.0)], 500));
        // One that led to nothing may be tried again.
        last.done(&[click("Nästa", 100.0)], Some(Effect::Nothing), 1, at(0));
        assert!(!refuses(&last, &[click("Nästa", 100.0)], 500));

        let write = |text: &str| Step { text: Some(text.into()), ..step("type") };
        last.done(&[click("Nästa", 100.0), write("hej")], None, 1, at(1000));
        assert!(!refuses(&last, &[click("Nästa", 100.0)], 1100), "something came after it");
        assert!(refuses(&last, &[click("Nästa", 100.0), write("hej")], 1100));
        assert!(!refuses(&last, &[click("Nästa", 100.0), write("då")], 1100));
        // The app didn't take the last part, and the AI starts again from the beginning.
        let all = [click("Nästa", 100.0), write("hej"), step("press"), write("resten")];
        assert!(last.refuse(&all, 1, at(1100), at(1100)).is_some_and(|why| why.contains("first 2")));
        last.done(&[step("scroll")], None, 1, at(2000));
        assert!(!refuses(&last, &[step("scroll")], 2100), "going on scrolling is fine");

        // One with an effect of its own is never sent twice.
        let sends = Step { effect: Some("send".into()), ..click("Skicka", 100.0) };
        last.done(std::slice::from_ref(&sends), Some(Effect::Nothing), 1, at(0));
        assert!(refuses(&last, std::slice::from_ref(&sends), 500));

        // A guide may have “Nästa” in the same place on every page. But only an AI that has
        // read the answer can mean the next page, and it never sends anything twice.
        let next = [click("Nästa", 100.0)];
        last.done(&next, Some(Effect::Something), 1, at(0));
        assert!(refuses(&last, &next, 900) && refuses(&last, &next, 1000));
        assert!(last.refuse(&next, 1, at(950), at(2000)).is_some(), "it has waited since before that");
        assert!(!refuses(&last, &next, 1500));
        last.done(std::slice::from_ref(&sends), Some(Effect::Something), 1, at(0));
        assert!(refuses(&last, std::slice::from_ref(&sends), 900) && refuses(&last, &[sends], 2000));
        last.done(&next, Some(Effect::Nothing), 1, at(0));
        assert!(!refuses(&last, &next, 500), "that one missed");
        let both = [click("Nästa", 100.0), click("Nästa", 100.0)];
        last.done(&both, Some(Effect::Something), 1, at(0));
        assert!(refuses(&last, &both, 900) && refuses(&last, &both, 2000), "nobody can tell how many pages that would be");
        // The AI sends all of it again, since the click had to wait for a new look.
        let page = Step { action: "open".into(), text: Some("svt.se".into()), ..Default::default() };
        last.done(std::slice::from_ref(&page), None, 1, at(0));
        assert!(last.refuse(&[page, click("Sport", 100.0)], 1, at(3000), at(3000)).is_some_and(|why| why.contains("first 1")));
        assert!(!refuses(&last, &[click("Sport", 100.0)], 3000));

        // What takes long to start isn't started twice.
        let open = Step { action: "open".into(), text: Some("steam".into()), ..Default::default() };
        last.done(std::slice::from_ref(&open), None, 1, at(0));
        assert!(refuses(&last, std::slice::from_ref(&open), 12_000));
        assert!(!refuses(&last, &[open], 16_000));
    }

    /// “Stäng av Bluetooth.” It was off already, and the AI didn't see that.
    #[test]
    fn a_switch_that_was_turned_the_wrong_way_may_be_turned_back() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let turn = [Step { target: Some("Bluetooth".into()), ..step("click") }];
        let mut last = LastSteps::default();
        last.done(&turn, Some(Effect::OnlyThere), 1, at(0));
        last.switched(Some(true));
        let refused = |last: &LastSteps, ms: u64| last.refuse(&turn, 1, at(ms), at(ms));
        assert!(refused(&last, 600).is_some_and(|why| why.contains("That click turned “Bluetooth” on. If it should be off, send it again")));
        assert!(refused(&last, 800).is_some(), "it can't have read that yet");
        assert!(refused(&last, 1500).is_none());
        // Once is enough. An AI that asks for the same thing over and over would go on for ever.
        last.done(&turn, Some(Effect::OnlyThere), 1, at(1600));
        last.switched(Some(false));
        assert!(refused(&last, 2200).is_some_and(|why| !why.contains("send it again")) && refused(&last, 3400).is_some());
        // The person has said something since then.
        last.done(&turn, Some(Effect::OnlyThere), 2, at(3500));
        last.switched(Some(true));
        assert!(last.refuse(&turn, 2, at(4000), at(4000)).is_some_and(|why| why.contains("send it again")));
        // “Mörkt läge” changes all of the screen, and isn't like the next page in a guide.
        for (at_first, on) in [(4500, true), (6100, false)] {
            last.done(&turn, Some(Effect::Something), 3, at(at_first));
            last.switched(Some(on));
            assert!(last.refuse(&turn, 3, at(at_first + 600), at(at_first + 600)).is_some());
            assert_eq!(last.refuse(&turn, 3, at(at_first + 1500), at(at_first + 1500)).is_some(), !on, "once is enough");
        }
        // Without knowing that, it would be turned on and off.
        last.done(&turn, Some(Effect::OnlyThere), 1, at(0));
        assert!(refused(&last, 600).is_some_and(|why| !why.contains("turned")) && refused(&last, 1500).is_some());
    }

    /// Nothing was marked, so nothing was copied. An AI that is told to send only the rest would paste
    /// something older.
    #[test]
    fn what_led_to_no_copy_may_be_done_again() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let press = |keys: &str| Step { text: Some(keys.into()), ..step("press") };
        let (mark, copy) = (step("double_click"), press("ctrl+c"));
        let refused = |steps: &[Step]| {
            let mut last = LastSteps::default();
            last.done(steps, None, 1, at(0));
            last.copied(false);
            last.refuse(&[steps, &[press("alt+tab"), press("ctrl+v")]].concat(), 1, at(900), at(900))
        };
        assert!(refused(&[mark.clone(), copy.clone()]).is_none());
        // An AI that does the very same thing over and over gets nowhere.
        let mut last = LastSteps::default();
        for (ms, may) in [(0, true), (1000, false)] {
            last.done(&[mark.clone(), copy.clone()], None, 1, at(ms));
            last.copied(false);
            assert_eq!(last.refuse(&[mark.clone(), copy.clone()], 1, at(ms + 900), at(ms + 900)).is_none(), may);
        }
        // Text is never written twice.
        let why = refused(&[Step { text: Some("Hej".into()), ..step("type") }, mark, copy]).unwrap();
        assert!(why.contains("nothing was copied") && !why.contains("send only the rest"), "{why}");
    }

    #[test]
    fn only_the_latest_live_answer_is_shown() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut text = LiveText { over: true, ..Default::default() };
        assert!(text.starts_anew(at(0)), "a new conversation");
        assert!(!text.starts_anew(at(100)));
        assert!(!text.starts_anew(at(3000)), "a pause in the middle of an answer");
        text.over = true;
        assert!(!text.starts_anew(at(3200)), "the last words come late");
        assert!(text.starts_anew(at(5000)));
        assert!(!text.starts_anew(at(5050)));
        // “One moment.” is over, and the real answer begins half a second later. There is a
        // pause in the middle of it.
        text.ends(at(5100));
        assert!(!text.starts_anew(at(5200)), "the last words come late");
        text.ends(at(5200));
        assert!(text.starts_anew(at(5700)));
        assert!(!text.starts_anew(at(6600)));
        // The real answer begins so soon that it looks like the last words of the one before.
        // None of it is lost, whatever pauses there are in it.
        text.ends(at(7000));
        assert!(!text.starts_anew(at(7300)) && !text.starts_anew(at(8200)) && !text.starts_anew(at(9100)));
        assert!(text.starts_anew(at(11_000)), "and this is another one");
        // So is what comes after some steps.
        text.ends(at(11_100));
        assert!(!text.starts_anew(at(11_300)));
        text.is_over();
        assert!(text.starts_anew(at(12_200)));
    }

    #[test]
    fn nothing_opens_while_a_live_ai_has_the_turn() {
        let mut turn = LiveTurn::default();
        let said = turn.sentence;
        assert!(turn.may_open(said));
        turn.acted = true;
        assert!(!turn.may_open(said), "one for each sentence");
        turn.next_sentence();
        assert!(!turn.may_open(said), "that sentence is over");
        assert!(turn.may_open(turn.sentence));
        let said = turn.sentence;
        // The order Google sends: steps, over, voice, over.
        turn.ai_asks_for_steps();
        turn.ai_pauses();
        assert!(!turn.may_listen(), "it goes on when the steps are done");
        turn.ai_talks();
        assert!(!turn.may_listen());
        turn.ai_pauses();
        assert!(turn.may_listen());
        assert!(!turn.may_open(said), "the AI took care of it");
        // Someone who talks over it has the turn at once.
        turn.ai_asks_for_steps();
        turn.person_begins();
        assert!(turn.may_listen());
    }

    /// Google says that a turn is over also when it has only just begun.
    #[test]
    fn a_written_request_is_over_when_the_ai_has_answered_it() {
        let now = Instant::now();
        // Long enough ago for the AI to have read them.
        let read = now - Duration::from_secs(1);
        let call = |id: &str| Call { id: id.into(), steps: vec![], came: now, heard: 0, seen: None };

        // Something was added while the AI answered, and that turn was cut off.
        let (mut live, _sent) = a_conversation();
        live.write("skriv ett mejl", None);
        live.has_arrived(1, read, 0);
        live.replies();
        live.write("till Johan", None);
        live.was_interrupted();
        assert!(!live.turn_over(now));
        live.has_arrived(1, read, 0);
        live.replies();
        assert!(live.turn_over(now));

        // The AI was finishing the answer before, and nobody cut it off.
        live.write("och skicka det", None);
        live.replies();
        assert!(!live.turn_over(now), "the words hadn't arrived");
        live.write("nu", None);
        live.has_arrived(2, now, 0);
        live.replies();
        assert!(!live.turn_over(now) && !live.fell_silent(now + Duration::from_secs(6)), "nor had it read them");
        live.arrived = Some(read);
        live.replies();
        assert!(live.turn_over(now));

        // The last of an older answer comes just after them, and then nothing.
        live.write("och en sak till", None);
        live.has_arrived(1, now, 0);
        live.replies();
        live.arrived = Some(read);
        assert!(!live.turn_over(now), "it hasn't said anything about them");

        // The AI says something while its steps are being done.
        let (mut live, _sent) = a_conversation();
        live.write("skriv ett mejl", None);
        live.has_arrived(1, read, 0);
        live.replies();
        live.waiting.push_back(call("a"));
        assert!(!live.turn_over(now));
        live.waiting.clear();
        live.answer("a".into(), "Clicked".into());
        assert!(!live.turn_over(now), "it hasn't said anything about that yet");
        live.replies();
        assert!(live.turn_over(now));

        // Nothing at all came of it. Then it's asked once more, and only once.
        let (mut live, mut sent) = a_conversation();
        live.write("skriv ett mejl", None);
        live.has_arrived(1, read, 0);
        assert!(!live.turn_over(now) && !live.fell_silent(now + Duration::from_secs(4)));
        assert!(live.fell_silent(now + Duration::from_secs(6)));
        assert!(live.nudge(false, 1) && !live.nudge(false, 1));
        assert_eq!(std::iter::from_fn(|| sent.try_recv().ok()).count(), 2);

        // Google takes the words and never says anything.
        let (mut live, _sent) = a_conversation();
        live.write("skriv ett mejl", None);
        assert!(!live.hears_nothing(now + Duration::from_secs(60), None), "they haven't arrived yet");
        live.has_arrived(1, now, 0);
        live.arrived = Some(read);
        assert!(!live.hears_nothing(now + Duration::from_secs(20), None) && live.hears_nothing(now + Duration::from_secs(26), None));
        live.replies();
        assert!(live.turn_over(now) && !live.hears_nothing(now + Duration::from_secs(60), None));
    }

    /// Google goes silent at different moments, and somebody waits.
    #[test]
    fn nobody_waits_for_ever_for_google() {
        let now = Instant::now();
        let soon = now + Duration::from_secs(20);
        let late = now + Duration::from_secs(30);
        let stops = |live: &Live| !live.hears_nothing(soon, None) && live.hears_nothing(late, None);
        let asked = || {
            let (mut live, sent) = a_conversation();
            live.write("when is it due", None);
            live.has_arrived(1, now, 0);
            // Long enough ago for the AI to have read it.
            live.arrived = Some(now - Duration::from_secs(1));
            (live, sent)
        };
        let (mut live, _sent) = asked();
        assert!(stops(&live), "it never says anything");
        live.has_said_all();
        assert!(stops(&live), "that was about something older");
        let (mut live, _sent) = asked();
        live.replies();
        assert!(stops(&live), "the answer stops after a word");
        live.has_said_all();
        assert!(!live.hears_nothing(late, None), "it takes a while to hear");
        let (mut live, _sent) = asked();
        live.replies();
        live.was_interrupted();
        assert!(stops(&live), "it was cut off, and nothing more comes");

        // Aloud, in the middle of a task.
        let (mut live, mut sent) = a_conversation();
        (live.typed, live.request, live.rounds) = (false, None, 2);
        live.answer("a".into(), "Clicked".into());
        live.has_arrived(0, now, 0);
        assert!(!live.nudge(false, 1), "it has nothing to add");
        assert!(stops(&live) && live.nudge(true, 1) && !live.nudge(true, 1));
        assert!(matches!(sent.try_recv(), Ok(LiveClientInput::ToolResponse { .. })));
        assert!(matches!(sent.try_recv(), Ok(LiveClientInput::Text { words, .. }) if words.contains("Go on with what I asked")));
        // A cough that is over after Google got that. One from before it has cut off nothing.
        let (mut live, _sent) = a_conversation();
        (live.typed, live.request, live.rounds) = (false, None, 2);
        live.answer("a".into(), "Clicked".into());
        live.has_arrived(0, now, 0);
        let soon_after = |ended: Instant, secs: u64| live.hears_nothing(ended + Duration::from_secs(secs), Some(ended));
        let ends = now + Duration::from_secs(1);
        assert!(!soon_after(ends, 7) && soon_after(ends, 9));
        assert!(!soon_after(now - Duration::from_secs(1), 20));
        // What someone says may be for somebody else.
        let (mut live, _sent) = a_conversation();
        (live.typed, live.request) = (false, None);
        live.waits_for_an_answer();
        assert!(!live.hears_nothing(late, None) && !live.nudge(true, 1));
    }

    /// A door slams while the AI thinks about its next step.
    #[test]
    fn a_task_that_a_sound_cut_off_goes_on() {
        let (mut live, mut sent) = a_conversation();
        (live.typed, live.request, live.rounds) = (false, None, 2);
        live.was_interrupted();
        assert!(live.nudge(false, 1) && !live.nudge(false, 1));
        assert!(matches!(sent.try_recv(), Ok(LiveClientInput::Text { words, .. }) if words.contains("only a sound")));
        // With words, the AI knows what to do.
        let (mut live, _sent) = a_conversation();
        (live.typed, live.request, live.rounds) = (false, None, 2);
        live.was_interrupted();
        live.person_spoke();
        assert!(!live.nudge(false, 1));
        // The same steps are refused also when Glide itself has asked the AI to go on.
        let (mut live, _sent) = a_conversation();
        let now = Instant::now();
        let long_ago = now.checked_sub(Duration::from_secs(20)).unwrap();
        live.last.done(&[step("click")], None, 1, long_ago);
        assert!(live.last.refuse(&[step("click")], 1, now, now).is_none());
        // Someone in the room has said something meanwhile.
        assert!(live.nudge(false, 3) && live.last.refuse(&[step("click")], 3, now, now).is_some());
        // But not when they have written “en gång till” since then.
        let (mut live, _sent) = a_conversation();
        live.last.done(&[step("click")], None, 1, now);
        live.last.is_for_an_earlier_request();
        assert!(live.nudge(false, 2) && live.last.refuse(&[step("click")], 2, now, now).is_none());
    }

    #[test]
    fn a_connection_is_only_renewed_when_nobody_notices() {
        let now = Instant::now();
        let later = now + Duration::from_secs(3);
        let (mut live, _sent) = a_conversation();
        assert!(!live.is_quiet(later), "there is a request");
        live.request = None;
        assert!(live.is_quiet(later));
        live.waits_for_an_answer();
        assert!(!live.is_quiet(later) && live.owes_an_answer());
        live.replies();
        assert!(!live.is_quiet(Instant::now()), "it's in the middle of a sentence");
        assert!(live.is_quiet(Instant::now() + Duration::from_secs(3)));
        // The AI has just heard what came of some steps, and may ask for more.
        (live.rounds, live.used) = (1, Instant::now());
        assert!(!live.is_quiet(Instant::now() + Duration::from_secs(3)));
        // What was said to the old connection comes along.
        live.hear(vec![1]);
        let (mut new, mut sent) = a_conversation();
        new.hear_again(&live, now);
        assert!(matches!(sent.try_recv(), Ok(LiveClientInput::AudioPcm16k(pcm)) if pcm == [1]));
        assert!(sent.try_recv().is_err());
    }

    #[test]
    fn steps_for_words_that_have_been_changed_are_not_done() {
        let (mut live, _sent) = a_conversation();
        let now = Instant::now();
        let at = |ms: u64| now + Duration::from_millis(ms);
        live.write("skriv till Anna", None);
        assert!(!live.is_for_old_words(at(0)), "there was nothing before it");
        // What was looked for before that may well be looked for again.
        live.brought_on.push("Nästa".into());
        live.person_spoke();
        assert!(live.brought_on.is_empty());
        live.has_arrived(1, at(0), 0);
        live.write("nej, till Johan", None);
        // There may be a picture with them, however long that takes to send.
        assert!(live.is_for_old_words(at(5000)));
        live.has_arrived(0, at(5000), 0);
        assert!(live.is_for_old_words(at(5000)), "that was an answer to a call");
        live.has_arrived(1, at(6000), 0);
        assert!(live.is_for_old_words(at(6200)));
        assert!(!live.is_for_old_words(at(6300)));
        // Someone talks to Glide, and then writes that it shouldn't after all.
        let (mut live, _sent) = a_conversation();
        live.typed = false;
        live.write("nej, skicka det inte", None);
        assert!(live.is_for_old_words(at(0)));
    }

    #[test]
    fn stale_arrived_after_stop_is_ignored() {
        let (mut live, _sent) = a_conversation();
        let now = Instant::now();
        live.replies();
        live.stops("stopp", 1, Some(now));
        assert!(live.silenced);
        live.write("ny fråga", None);
        assert_eq!(live.on_their_way, 1);
        live.has_arrived(1, now, 0);
        assert!(live.silenced, "stale pre-stop Arrived must not un-silence");
        assert_eq!(live.on_their_way, 1);
        assert_eq!(live.left.len(), 1);
        live.has_arrived(1, now, 1);
        assert!(!live.silenced);
        assert_eq!(live.on_their_way, 0);
    }

    #[test]
    fn what_was_done_for_a_call_that_is_taken_back_is_told_later() {
        let (mut live, mut sent) = a_conversation();
        let over = Arc::new(AtomicBool::new(false));
        live.doing = Some(Doing {
            id: "a".into(),
            asked: vec![],
            came: Instant::now(),
            heard: Arc::default(),
            over: over.clone(),
            taken_back: false,
            they_chose_a_screen: false, to_open: None,
        });
        live.waiting.push_back(Call { id: "b".into(), steps: vec![], came: Instant::now(), heard: 0, seen: None });
        live.take_back(&["b".into(), "x".into()], false);
        assert!(live.waiting.is_empty() && !over.load(Ordering::SeqCst));
        live.take_back(&["a".into()], false);
        assert!(over.load(Ordering::SeqCst) && live.doing.as_ref().is_some_and(|d| d.taken_back));
        live.owe("Opened Word.".into());
        live.write("nej, vänta", None);
        let LiveClientInput::Text { words, .. } = sent.try_recv().unwrap() else { panic!() };
        assert_eq!(words, "(Opened Word.)\nnej, vänta");
        assert!(live.owed.is_empty());
        // Steps end with the conversation they belong to.
        over.store(false, Ordering::SeqCst);
        drop(live);
        assert!(over.load(Ordering::SeqCst));
    }

    /// Google notices a moment after the last word that someone has stopped, and a picture takes
    /// a moment to take.
    #[test]
    fn a_picture_from_just_after_the_last_word_is_what_the_ai_had() {
        let now = Instant::now();
        let ago = |ms: u64| now - Duration::from_millis(ms);
        let (mut live, _sent) = a_conversation();
        let shown = |in_use: usize| View { in_use, ..a_look(&[9]) };
        live.pictures = [(ago(9000), shown(0)), (ago(1700), shown(1)), (ago(1200), shown(2))].into();
        let saw = |spoke: u64| live.saw(now, Some(ago(spoke)), None).map(|(_, seen)| seen.in_use);
        assert_eq!(saw(1740), Some(1), "just after the microphone told");
        assert_eq!(saw(1240), Some(2));
        assert_eq!(saw(2000), Some(0), "that was too late");
    }

    #[test]
    fn a_click_after_a_closer_look_is_a_place_in_that_picture() {
        let now = Instant::now();
        let click = |target: &str, x: f64, y: f64| Step { target: Some(target.into()), x: Some(x), y: Some(y), ..step("click") };
        let doubt = |area: bool| Doubt {
            step: click("gear icon", 800.0, 200.0),
            sent: (800.0, 200.0),
            area: area.then(|| Area::around(0, 800.0, 200.0)),
            at: now,
            told: false,
        };
        let read = |doubt: &mut Doubt, step: Step, later: u64| {
            let mut steps = [step];
            let look = doubt.read(&mut steps, now + Duration::from_secs(later));
            (look, steps[0].x.unwrap(), steps[0].y.unwrap())
        };
        let mut closer = doubt(true);
        assert_eq!(read(&mut closer, click("Gear icon", 400.0, 500.0), 3), (Ok(Look::Enlarged(400.0, 500.0)), 770.0, 200.0));
        assert_eq!(read(&mut closer, Step { target: None, ..click("", 500.0, 500.0) }, 3), (Ok(Look::Enlarged(500.0, 500.0)), 800.0, 200.0));
        assert_eq!(read(&mut closer, Step { action: "right_click".into(), ..click("gear icon", 400.0, 500.0) }, 3).0, Ok(Look::Enlarged(400.0, 500.0)));
        // It can read the words now, or it has gone back to the whole screen.
        assert_eq!(read(&mut closer, click("Kugghjul", 400.0, 500.0), 3), (Ok(Look::Either(770.0, 200.0, false)), 400.0, 500.0));
        assert_eq!(read(&mut closer, click("Kugghjul", 505.0, 495.0), 3).0, Ok(Look::Either(801.5, 198.5, false)), "or the middle of the screen");
        let mut in_a_corner = Doubt { step: click("gear icon", 18.0, 85.0), sent: (18.0, 85.0), area: Some(Area::around(0, 18.0, 85.0)), ..doubt(true) };
        assert!(matches!(read(&mut in_a_corner, click("solikon", 67.0, 281.0), 3).0, Ok(Look::Either(_, _, true))));
        // Whether it says that it's an icon makes no difference.
        assert_eq!(read(&mut closer, click("Gear", 400.0, 500.0), 3).0, Ok(Look::Enlarged(400.0, 500.0)));
        assert_eq!(read(&mut closer, click("gear button", 400.0, 500.0), 3).0, Ok(Look::Enlarged(400.0, 500.0)));
        // It didn't look in the enlarged picture. It hears so once, and may still be right.
        let (why, ..) = read(&mut closer, click("gear icon", 803.0, 198.0), 3);
        assert!(why.is_err_and(|why| why.contains("same as before")));
        assert_eq!(read(&mut closer, click("gear icon", 803.0, 198.0), 6), (Ok(Look::Closely), 803.0, 198.0));
        assert_eq!(read(&mut closer, click("gear icon", 400.0, 500.0), 90).0, Ok(Look::Far), "that was long ago");
        // It pointed at (770, 200) in the picture before this one, with these numbers. In this one they are another place.
        let mut another = Doubt { step: click("gear icon", 770.0, 200.0), sent: (400.0, 500.0), area: Some(Area::around(0, 790.0, 260.0)), ..doubt(true) };
        assert!(read(&mut another, click("gear icon", 400.0, 500.0), 3).0.is_err_and(|why| why.contains("same as before")));
        assert_eq!(read(&mut another, click("gear icon", 400.0, 500.0), 6), (Ok(Look::Closely), 770.0, 200.0));
        // Unless it has got the same picture again.
        let mut the_same = Doubt { step: click("gear icon", 770.0, 200.0), sent: (400.0, 500.0), ..doubt(true) };
        assert_eq!(read(&mut the_same, click("gear icon", 400.0, 500.0), 3), (Ok(Look::Enlarged(400.0, 500.0)), 770.0, 200.0));
        assert_eq!(read(&mut closer, step("scroll"), 3).0, Ok(Look::Far));
        // Without an enlarged picture, the place is on the screen like any other.
        assert_eq!(read(&mut doubt(false), click("gear icon", 400.0, 500.0), 3), (Ok(Look::Again), 400.0, 500.0));
        assert_eq!(read(&mut doubt(false), click("Spara", 400.0, 500.0), 3).0, Ok(Look::Far));
        // The same words on another screen are something else, with an enlarged picture or without.
        for area in [true, false] {
            let mut on_the_first = Doubt { step: Step { screen: Some(1), ..click("gear icon", 800.0, 200.0) }, ..doubt(area) };
            assert_eq!(read(&mut on_the_first, Step { screen: Some(2), ..click("gear icon", 400.0, 500.0) }, 3), (Ok(Look::Far), 400.0, 500.0));
        }
    }

    #[test]
    fn a_new_connection_knows_what_was_said() {
        let mut memory = Memory::default();
        assert!(memory.text().is_none());
        memory.person("Öppna Word");
        memory.did("Opened “Word”.");
        memory.ai("Klart, ", true);
        memory.ai("Word är öppet.", false);
        memory.ai("Något mer?", true);
        assert_eq!(
            memory.text().unwrap(),
            "The user: Öppna Word\nDone on the desktop: Opened “Word”.\nYou: Klart, Word är öppet.\nYou: Något mer?"
        );
        assert_eq!(memory.last_request(), Some("Öppna Word"));
        // Google may send the words of one sentence in pieces.
        memory.person("Öppna den senaste");
        memory.person_goes_on();
        assert_eq!(memory.last_request(), Some("Öppna Word"));
        memory.person("Öppna den senaste fakturan");
        assert!(memory.text().unwrap().ends_with("You: Något mer?\nThe user: Öppna den senaste fakturan"));
        memory.person_goes_on();
        memory.person("Öppna Word");
        for n in 0..40 {
            memory.did(&"x".repeat(1000 + n));
        }
        // What it's all about is never forgotten.
        assert!(memory.text().unwrap().starts_with("The user: Öppna Word\n…\nDone on the desktop: xx"));
        assert_eq!(memory.last_request(), Some("Öppna Word"));
        assert!(memory.text().unwrap().chars().count() < 14 * 430);
    }
}
